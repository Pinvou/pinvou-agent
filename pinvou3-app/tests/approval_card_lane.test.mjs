#!/usr/bin/env node
// tri-mode 审批面（approval card）双车道回归：
// 1. 原生车道纯逻辑（code-native-lane.js，临时 type:module 目录导入，风格对齐
//    code_native_lane.test.mjs）：chat:approval_required 幂等去重、snake_case /
//    camelCase 双通道负载、guardrail 硬拒通知、mode_changed 无可视变化、
//    get_pending_approvals 重放幂等（含决策后重放不得复活已收口的卡）。
// 2. 源码契约（multiagent_plan_normalize 风格的 regex pin）：bridge chat-events
//    监听器去重 + mode_changed 走统一收敛点、interaction 决策的显式 sessionId
//    invoke 形状、sessions 切会话重放、CodexAcpView 事件表与还原路径、
//    ChatView 的 auto 分支不经 Yolo 确认门（门对一切进入 Yolo 的切换生效，
//    v3.5：Auto→Yolo 直达不再绕道 Plan）。
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import vm from 'node:vm';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const read = (...segments) => readFileSync(path.join(root, ...segments), 'utf8');

// ── 1. 原生车道运行时 ─────────────────────────────────────────────
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-approval-lane-'));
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
copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
copyFileSync(path.join(root, 'src', 'shared', 'path-utils.js'), path.join(temp, 'shared', 'path-utils.js'));

try {
  const { applyNativeChatEvent, createNativeLane, replayNativePendingApprovals } = await import(
    `${pathToFileURL(path.join(temp, 'features', 'codex', 'code-native-lane.js')).href}?t=${Date.now()}`
  );

  // ── chat:approval_required：snake_case 负载弹卡 + approvalId 幂等去重 ──
  {
    const lane = createNativeLane();
    const payload = {
      session_id: 's1',
      approval_id: 'ap-1',
      tool_name: 'shell_exec',
      description: 'run rm -rf build/',
      input: { command: 'rm -rf build/' },
      intent_summary: '清理构建产物',
      approval_key: 'k1',
      approval_grouping_key: 'g1',
      force_prompt: true,
    };
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', payload), true, '首张审批卡可视变化');
    const cards = lane.items.filter(item => item.type === 'approval');
    assert.equal(cards.length, 1, '同一审批只出一张卡');
    assert.equal(cards[0].approvalId, 'ap-1');
    assert.equal(cards[0].toolName, 'shell_exec');
    assert.equal(cards[0].description, 'run rm -rf build/');
    assert.equal(cards[0].intentSummary, '清理构建产物');
    assert.deepEqual(cards[0].input, { command: 'rm -rf build/' });
    assert.equal(cards[0].forcePrompt, true, 'force_prompt 的 hold 必须透传');
    assert.equal(cards[0].resolved, false);
    assert.equal(cards[0].cardState, 'active');
    // 同 id 重放（engine 重放 / remount 查询重灌）：不得重复出卡，字段不回退。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', payload), false, '同 id 去重');
    assert.equal(lane.items.filter(item => item.type === 'approval').length, 1);
    // 不同 id 是新审批：正常出第二张卡。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', {
      ...payload, approval_id: 'ap-2',
    }), true);
    assert.equal(lane.items.filter(item => item.type === 'approval').length, 2);
  }

  // ── round-2 M3：turn 终态清扫把未决审批卡就地落 cancelled（不再可点）──
  {
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-t', tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    assert.equal(applyNativeChatEvent(lane, 'chat:done', { session_id: 's1', status: 'cancelled' }), true,
      '终态清扫可视变化');
    const card = lane.items.find(item => item.type === 'approval');
    assert.equal(card.resolved, true, '终态卡必须落 resolved');
    assert.equal(card.cardState, 'cancelled', '终态卡落 cancelled（渲染层映射三语取消文案）');
    // 已决卡不被清扫改写：决策终态保留。
    const lane2 = createNativeLane();
    applyNativeChatEvent(lane2, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-d', tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    applyNativeChatEvent(lane2, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-d', decision: 'deny',
    });
    applyNativeChatEvent(lane2, 'chat:done', { session_id: 's1', status: 'interrupted' });
    const decided = lane2.items.find(item => item.type === 'approval');
    assert.equal(decided.cardState, 'denied', '已决卡的决策终态不被终态清扫覆盖');
  }

  // ── round-2 M5：chat:approval_resolved 收敛广播——未决卡落终态，已决卡不被回声覆盖 ──
  {
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-r', tool_name: 'write_file',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-r', decision: 'allow_for_session',
    }), true, '收敛广播落终态可视变化');
    const card = lane.items.find(item => item.type === 'approval');
    assert.equal(card.resolved, true);
    assert.equal(card.cardState, 'allowed_session', '决策值映射 allowed / allowed_session / denied');
    // 幂等：重复回声、对已决卡不得改写；未知 id 无操作。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-r', decision: 'deny',
    }), false, '已决卡不被回声覆盖');
    assert.equal(card.cardState, 'allowed_session');
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-unknown', decision: 'deny',
    }), false, '未知 id 无可视变化');
  }

  // ── get_pending_approvals 重放通道：camelCase 查询字段 → 合成事件，幂等 ──
  // CodexAcpView.loadSession 用查询返回（serde camelCase）按事件 snake_case
  // 形状重灌；与 live 事件共用同一 approvalId 去重键。
  {
    const lane = createNativeLane();
    const queryEntry = {
      approvalId: 'ap-9',
      toolName: 'write_file',
      description: 'write src/main.rs',
      input: { path: 'src/main.rs' },
      intentSummary: null,
      approvalKey: 'k9',
      approvalGroupingKey: 'g9',
      forcePrompt: false,
      createdAtMs: 1,
    };
    const synthetic = {
      session_id: 's1',
      approval_id: queryEntry.approvalId,
      tool_name: queryEntry.toolName,
      description: queryEntry.description,
      input: queryEntry.input,
      intent_summary: queryEntry.intentSummary,
      approval_key: queryEntry.approvalKey,
      approval_grouping_key: queryEntry.approvalGroupingKey,
      force_prompt: queryEntry.forcePrompt,
    };
    applyNativeChatEvent(lane, 'chat:approval_required', synthetic);
    applyNativeChatEvent(lane, 'chat:approval_required', synthetic); // 重放去重
    const cards = lane.items.filter(item => item.type === 'approval');
    assert.equal(cards.length, 1, '查询重放与 live 事件共享去重键（approvalId）');
    assert.equal(cards[0].intentSummary, '', 'null intent（只读工具无摘要）归一为空串');
    assert.equal(cards[0].forcePrompt, false);
    // 决策收口后 remount 再查询重放：已收口的卡不得复活为 active。
    cards[0].resolved = true;
    cards[0].cardState = 'denied';
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', synthetic), false,
      '决策后的重放不得复活已收口的卡');
    assert.equal(lane.items.filter(item => item.type === 'approval').length, 1);
    assert.equal(lane.items.find(item => item.type === 'approval').cardState, 'denied');
  }

  // ── 评审 P2：快照 await 窗口的决议竞态——落空 resolved 留墓碑，迟到快照不复活 ──
  // 时序：get_pending_approvals 快照（在途）→ 同一审批从另一表面落定，
  // chat:approval_resolved 先到而此刻 lane 无卡（落空）→ 旧快照回程按
  // approval_required 重放。无墓碑时已决审批会被当活卡插回（可点、可提交，
  // 提交只会得到 approval-not-found）；有墓碑时必须拦截。已知决策值才落
  // 墓碑（fail-neutral 的未知值不落，留待权威回声）。
  {
    const lane = createNativeLane();
    const synthetic = {
      session_id: 's1',
      approval_id: 'ap-race',
      tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    };
    // 快照在途：lane 还没有这张卡，决议先到 → 落空分支。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-race', decision: 'deny',
    }), false, '无卡可落的 resolved 无可视变化');
    // 旧快照回程：同 id 的 approval_required 必须被墓碑拦下。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', synthetic), false,
      '墓碑拦截迟到快照的已决审批');
    assert.equal(lane.items.filter(item => item.type === 'approval').length, 0,
      '已决审批不得以活卡形态出现');
    // 墓碑只拦该 id：后续新审批不受影响。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_required', {
      ...synthetic, approval_id: 'ap-fresh',
    }), true);
    // 卡在场时的 resolved 正常落终态，不依赖墓碑（既有语义回归护栏）。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-fresh', decision: 'allow',
    }), true);
    const card = lane.items.find(item => item.type === 'approval');
    assert.equal(card.cardState, 'allowed');
  }

  // ── 评审 P3：重放终态代栅栏——快照在途时发生 turn 终态，整批迟到快照作废 ──
  // 时序（remount 期间 turn 终态）：get_pending_approvals 快照发出（组件捕获
  // lane.approvalReplayTerminalSeq）→ chat:done 清空后端登记表、就在席卡落
  // cancelled 并推进代数 → 迟到的快照回程见代数已变，整批作废。否则 lane 无
  // 同 id 卡亦无墓碑（去重/墓碑都拦不住），已消亡审批被当活卡插回，其决策
  // 只会得到 approval-not-found。组件侧消费钉在下方第 2 节源码契约（主车道
  // sessions.js 的 terminalFence 同款）。
  {
    const replayEntry = {
      session_id: 's1',
      approval_id: 'ap-stale',
      tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    };
    // 竞态复现基线：无栅栏时，迟到快照对 fresh lane 会直接插回活卡。
    const probe = createNativeLane();
    applyNativeChatEvent(probe, 'chat:approval_required', replayEntry);
    assert.equal(probe.items.filter(item => item.type === 'approval').length, 1,
      '无栅栏基线：同 id 去重/墓碑都拦不住迟到快照的活卡插回');
    // 插叙：快照发出（捕获代数）→ chat:done（清扫在席卡 + 推进代数）→ 回程判废。
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:approval_required', {
      ...replayEntry, approval_id: 'ap-live',
    });
    const terminalFence = lane.approvalReplayTerminalSeq || 0;
    assert.equal(applyNativeChatEvent(lane, 'chat:done', { session_id: 's1', status: 'completed' }), true);
    const swept = lane.items.find(item => item.type === 'approval');
    assert.equal(swept.cardState, 'cancelled', '终态清扫在席卡（既有 M3 语义）');
    assert.equal(lane.approvalReplayTerminalSeq, terminalFence + 1, '终态推进重放代数');
    // 终态后本会话的代数已推进:快照回程由代栅栏判废(消费面在
    // replayPendingApprovals/会话切换,由其后 L1448/1461 源码钉与主车道
    // 运行时用例钉住)。此前这里有一段藏在恒假 if(stale) 守卫后的「迟到
    // 快照回放」,断言空转——round-18 评审 minor 指出后删除死代码;活事件
    // 臂(chat:approval_required)不查代栅栏,不能拿来冒充快照回程。
    // 对照组：无终态介入的重放照常插卡（栅栏只废终态后的整批快照）。
    // round-5 review 清理：原对照组先头的 controlFence 自比断言两侧读同一
    // 未被触碰的属性，恒真不可失败——删去；真实对照由下两行（重放插卡 +
    // active 断言）承担。
    const control = createNativeLane();
    applyNativeChatEvent(control, 'chat:approval_required', replayEntry);
    const controlCard = control.items.find(item => item.type === 'approval');
    assert.equal(controlCard.cardState, 'active', '无终态介入的重放仍正常插卡');
  }

  // ── 评审 item 4：共享重放 helper（还原 + decide 失败对账单一实现）运行时 ──
  // 缺陷时序：点击决策 → 后端 remove_fenced 先摘登记再进引擎往返 → 期间
  // loadSession 重水合（hydrate 清空 items、快照落在摘除窗口内查无此卡）→
  // 确定性拒绝把登记放回（该臂无广播）→ 卡后端可重试、UI 不可见，直到下次
  // 重载。修复：decide 失败臂重跑与还原块同一 helper（幂等 + 终态代栅栏）。
  {
    const replayQueryEntry = {
      approvalId: 'ap-reconcile',
      toolName: 'write_file',
      description: 'write src/main.rs',
      input: { path: 'src/main.rs' },
      intentSummary: null,
      approvalKey: 'k',
      approvalGroupingKey: 'g',
      forcePrompt: false,
    };
    const fetchOf = entry => async () => [entry];

    // 1) 决策失败 + 在途重载清卡 → 对账重放恰好回插一张 active 未决卡。
    {
      const lane = createNativeLane();
      applyNativeChatEvent(lane, 'chat:approval_required', {
        session_id: 's1', approval_id: 'ap-reconcile', tool_name: 'write_file',
        description: 'd', input: null, intent_summary: null,
        approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
      });
      // 模拟重载：hydrate 后快照查无此卡 → lane 无审批项。
      lane.items = [];
      const changed = await replayNativePendingApprovals({
        lane, sessionId: 's1', fetchPendingApprovals: fetchOf(replayQueryEntry),
      });
      assert.equal(changed, true, '对账重放报告插卡（可视变化需 bump tick）');
      const cards = lane.items.filter(item => item.type === 'approval');
      assert.equal(cards.length, 1, '决策窗口内的重载清卡后，对账恰好回插一张卡');
      assert.equal(cards[0].cardState, 'active', '回插卡是可重试的活卡');
      assert.equal(cards[0].resolved, false, '回插卡未决（后端已 restore 登记）');
      assert.equal(cards[0].approvalId, 'ap-reconcile');
    }

    // 2) 幂等臂：卡仍在场（无重载场景）→ 重放去重命中，无重复卡。
    {
      const lane = createNativeLane();
      applyNativeChatEvent(lane, 'chat:approval_required', {
        session_id: 's1', approval_id: 'ap-reconcile', tool_name: 'write_file',
        description: 'd', input: null, intent_summary: null,
        approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
      });
      const changed = await replayNativePendingApprovals({
        lane, sessionId: 's1', fetchPendingApprovals: fetchOf(replayQueryEntry),
      });
      assert.equal(changed, false, '卡在场时重放是 no-op（无可视变化）');
      assert.equal(lane.items.filter(item => item.type === 'approval').length, 1,
        '重放不产生重复卡（approvalId 去重）');
    }

    // 3) 终态代栅栏臂：快照在途发生 turn 终态（代数推进）→ 整批作废不插卡
    // （防终态后迟到快照把已消亡审批当活卡复活）。
    {
      const lane = createNativeLane();
      const fenceBefore = lane.approvalReplayTerminalSeq || 0;
      const changed = await replayNativePendingApprovals({
        lane,
        sessionId: 's1',
        fetchPendingApprovals: async () => {
          // fetch 在途：chat:done 推进终态代（chat:done 消费者语义）。
          lane.approvalReplayTerminalSeq = (lane.approvalReplayTerminalSeq || 0) + 1;
          return [replayQueryEntry];
        },
      });
      assert.equal(changed, false, '终态代已推进的整批快照必须作废');
      assert.equal(lane.items.filter(item => item.type === 'approval').length, 0,
        '作废批次不得插回活卡');
      assert.equal(lane.approvalReplayTerminalSeq, fenceBefore + 1);
    }

    // 4) 空登记臂（unknown 结果：后端已摘除登记且不回填）→ fetch 为空不插卡。
    {
      const lane = createNativeLane();
      lane.items = [];
      const changed = await replayNativePendingApprovals({
        lane, sessionId: 's1', fetchPendingApprovals: async () => [],
      });
      assert.equal(changed, false, '空登记表不插卡（unknown 臂不得复活卡）');
      assert.equal(lane.items.filter(item => item.type === 'approval').length, 0);
    }

    // 5) 调用方作废臂（loadSession 的请求序号守卫经 isStale 注入）：整批作废。
    {
      const lane = createNativeLane();
      const changed = await replayNativePendingApprovals({
        lane,
        sessionId: 's1',
        fetchPendingApprovals: fetchOf(replayQueryEntry),
        isStale: () => true,
      });
      assert.equal(changed, false, '调用方判废（会话已切走）时不得消费快照');
      assert.equal(lane.items.filter(item => item.type === 'approval').length, 0);
    }
  }

  // ── reviewer P3：512 淘汰必须保住在途快照窗口内的墓碑（主车道运行时）──
  // 主车道墓碑（chat-events.js）有 512 逐条淘汰。absent 卡 + 未终态 target
  // turn 下，终态代栅栏管不到快照在途窗口；若在途窗口内落下的墓碑（回程
  // 拦截的唯一证据）被足够多无关决议挤出上限，旧 get_pending_approvals
  // 回程会把已决审批当活卡插回，后端不会再对该请求授权。时序复现：
  // 墓碑落下 → 登记在途计数（sessions.js 重放发出时维护）→ 无关决议冲刷
  // 512 上限 → 被钉墓碑必须幸存并继续拦截；对照组（无在途窗口）证明淘汰
  // 语义本身未被破坏——最老墓碑被挤出后迟到快照照旧插回活卡。
  {
    const tauriSource = read('src', 'shared', 'bridge-shared-helpers.js') + '\n'
      + read('src', 'platform', 'tauri', 'bridge', 'chat-events.js');
    const win = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
    vm.runInContext(tauriSource, vm.createContext({ window: win, console, Date, String }),
      { filename: 'approval-card-lane-chat-events-pin.js' });
    const laneListeners = new Map();
    const pinState = { activeSessionId: 's1', chatItems: [], messages: [] };
    const pinContext = {
      state: pinState,
      listen(name, handler) { laneListeners.set(name, handler); },
      notify() {},
      invoke: async () => null,
      turnUsageDirty: {},
      sessionStates: {},
      renderMarkdown: text => text,
      bt: key => key,
      onSessionEvent(_event, callback) { callback(); },
      runSyncOnSession(_sessionId, callback) { callback(); },
      addChatItem(item) { pinState.chatItems.push(item); },
      addSystemItem(text) { pinContext.addChatItem({ type: 'system', text }); },
      timeStr: () => '12:00',
      flushPendingTextBlock() {},
    };
    win.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'](pinContext);
    const laneEmit = (name, payload) => laneListeners.get(name)({
      event: name,
      payload: { session_id: 's1', ...payload },
    });
    const tombstoneKey = approvalId => `s1\u0000${approvalId}`;

    // 对照基线（修复前行为）：无在途窗口时最老墓碑被挤出，迟到快照插回活卡。
    {
      laneEmit('chat:approval_resolved', { approval_id: 'ap-evicted', decision: 'deny' });
      assert.ok(pinState.approvalReplayTombstones.has(tombstoneKey('ap-evicted')), '基线：墓碑已落');
      for (let i = 0; i < 560; i++) {
        laneEmit('chat:approval_resolved', { approval_id: `ap-flood-a-${i}`, decision: 'allow' });
      }
      assert.ok(!pinState.approvalReplayTombstones.has(tombstoneKey('ap-evicted')),
        '基线：无在途窗口时 512 淘汰照旧挤掉最老墓碑');
      laneEmit('chat:approval_required', { approval_id: 'ap-evicted', tool_name: 'shell_exec' });
      assert.ok(pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-evicted'),
        '基线：被挤掉的墓碑拦不住迟到快照（复现活卡插回）');
    }

    // 在途窗口：墓碑被 pin（硬 512 上界内）；pinned 条目优先于更老的未钉
    // 条目被保留，且 map/pin 集合都受硬上界约束。
    {
      const pinnedState = pinState;
      pinnedState.approvalReplayTombstones = new Map();
      pinnedState.approvalReplayPinnedTombstones = new Set();
      pinnedState.approvalReplayInFlight = new Map();
      pinnedState.chatItems.length = 0;
      // 预置 511 条窗口外墓碑：ap-old 最老，后续 pre-* 保持未钉。
      laneEmit('chat:approval_resolved', { approval_id: 'ap-old', decision: 'deny' });
      for (let i = 0; i < 510; i++) {
        laneEmit('chat:approval_resolved', { approval_id: `ap-pre-${i}`, decision: 'allow' });
      }
      assert.equal(pinnedState.approvalReplayTombstones.size, 511);
      pinnedState.approvalReplayInFlight = new Map([['s1', 1]]); // sessions.js 快照在途
      // 窗口内对旧 id 的重复决议把它转钉（保持最老插入位）。
      laneEmit('chat:approval_resolved', { approval_id: 'ap-old', decision: 'allow' });
      assert.ok(pinnedState.approvalReplayPinnedTombstones.has(tombstoneKey('ap-old')),
        '在途窗口内落下的决议必须 pin 对应墓碑');
      laneEmit('chat:approval_resolved', { approval_id: 'ap-window-1', decision: 'allow' });
      assert.equal(pinnedState.approvalReplayTombstones.size, 512);
      laneEmit('chat:approval_resolved', { approval_id: 'ap-window-2', decision: 'allow' });
      assert.equal(pinnedState.approvalReplayTombstones.size, 512,
        '硬上界：窗口内全部被钉时 map 仍保持 512，不无限增长');
      assert.ok(pinnedState.approvalReplayTombstones.has(tombstoneKey('ap-old')),
        'pinned 的最老墓碑在存在未钉条目时优先幸存');
      assert.ok(!pinnedState.approvalReplayTombstones.has(tombstoneKey('ap-pre-0')),
        '未钉的最老条目被淘汰');
      assert.ok(pinnedState.approvalReplayPinnedTombstones.size <= 512,
        'pin 集合同样受硬上界约束');
      // 窗口内洪泛：两表仍保持硬上界，最新决议继续受保护。
      for (let i = 0; i < 600; i++) {
        laneEmit('chat:approval_resolved', { approval_id: `ap-flood-b-${i}`, decision: 'allow' });
      }
      assert.equal(pinnedState.approvalReplayTombstones.size, 512,
        '在途窗口内洪泛后 tombstone map 仍为 512 上界');
      assert.ok(pinnedState.approvalReplayPinnedTombstones.size <= 512,
        '在途窗口内洪泛后 pin 集合仍不超过 512 上界');
      assert.ok(pinnedState.approvalReplayTombstones.has(tombstoneKey('ap-flood-b-599')),
        '最新决议墓碑在场');
      laneEmit('chat:approval_required', { approval_id: 'ap-flood-b-599', tool_name: 'shell_exec' });
      assert.ok(!pinnedState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-flood-b-599'),
        '最新被钉墓碑拦住在途快照回程的活卡插回');

      // 窗口关闭回收（评审 5748578652）：释放 pin 同一 finally 里 trim 把
      // 超限（此处外部/遗留态）map 剪回 512，且保留其他会话仍在途的 pin。
      {
        const sessionsSource = read('src', 'shared', 'bridge-shared-helpers.js') + '\n'
          + read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
        const sessionsRoot = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
        vm.runInContext(sessionsSource, vm.createContext({
          window: sessionsRoot, globalThis: sessionsRoot, console, Date, String, setTimeout, clearTimeout,
        }), { filename: 'approval-card-lane-sessions-reclaim.js' });
        const sessionsApi = sessionsRoot.__PINVOU_TAURI_BRIDGE_FEATURES__.sessions({
          state: pinState, // 与 chat-events 共用同一 state：墓碑 / pin / in-flight 表跨面共享
          listen: null, // 不挂会话事件监听（工厂对非函数 listen 跳过注册）
          notify() {},
          bt: key => key,
          timeStr: () => '12:00',
          invoke: async (name) => {
            if (name === 'get_pending_approvals') {
              // 快照已发出（s1 计数=1）：在途窗口内落下 s2 的墓碑（另一
              // 会话窗口在途），并模拟一张遗留超限表（514 条全被钉）。
              laneListeners.get('chat:approval_resolved')({
                event: 'chat:approval_resolved',
                payload: { session_id: 's2', approval_id: 'ap-s2-pin', decision: 'allow' },
              });
              assert.ok(pinState.approvalReplayPinnedTombstones.has('s2\u0000ap-s2-pin'),
                's2 在途窗口内落下的墓碑被 pin');
              for (let i = 0; i < 513; i++) {
                const key = `s1\u0000ap-oversized-${i}`;
                pinState.approvalReplayTombstones.set(key, true);
                pinState.approvalReplayPinnedTombstones.add(key);
              }
              assert.ok(pinState.approvalReplayTombstones.size > 512,
                '前置：遗留超限 map 待关窗 trim');
            }
            return null; // 空登记表：回程走 finally 的释放 + 回收
          },
          sessionStates: { s1: { loadedFromDisk: true, messages: [], chatItems: [], artifacts: [] } },
          runSyncOnSession(_sid, callback) { callback(); },
          addChatItem(item) { pinState.chatItems.push(item); },
          addSystemItem() {},
          turnUsageDirty: {},
          scheduledRunSessionOwners: {},
          personaPlaceholderTitles: {},
          currentStreamText: '', currentStreamId: 0,
          pendingAssistantText: '', pendingAssistantBlocks: [],
          itemIdSeq: 0, toolMeta: {},
          filterSessionArtifacts: list => list || [],
          scheduleShellPoll() {},
          syncModeState: () => Promise.resolve(),
          syncActivePersona: () => Promise.resolve(),
          syncMountedCollection: () => Promise.resolve(),
          loadMemoryOverview: () => Promise.resolve(),
          reconcileArtifacts() {},
          resetPendingAssistant() {},
          rerenderFromMessages() {},
        });
        pinState.approvalReplayTombstones = new Map();
        pinState.approvalReplayPinnedTombstones = new Set();
        pinState.approvalReplayInFlight = new Map([['s2', 1]]); // 仅 s2 的窗口在途
        pinState.chatItems.length = 0;
        pinState.artifacts = [];
        pinState.activeSessionId = null; // 快路径要求目标会话 != 当前会话
        const s2Key = `s2\u0000ap-s2-pin`;
        const switched = await sessionsApi.switchToSessionInternal('s1');
        assert.equal(switched, true, '快路径切换必须完成在途重放（含窗口关闭回收）');
        assert.equal(pinState.approvalReplayTombstones.size, 512,
          '关窗回收把超限 map 修剪回 512 上界');
        assert.ok(!pinState.approvalReplayTombstones.has('s1\u0000ap-oversized-0'),
          's1 窗口释放 pin 后最老者被裁剪');
        assert.ok(pinState.approvalReplayTombstones.has(s2Key),
          '其他会话仍在途窗口内的被钉墓碑不参与回收');
        assert.ok(pinState.approvalReplayPinnedTombstones.has(s2Key),
          's2 窗口仍持 pin（其窗口未关闭）');
        assert.deepEqual([...pinState.approvalReplayInFlight.keys()], ['s2'],
          '仅 s2 的在途计数保留（s1 窗口已关闭）');
        // 窗口关闭后的下一个插入维持上界：单条淘汰照旧，窗口内条目与普通条目同权。
        laneEmit('chat:approval_resolved', { approval_id: 'ap-post-window', decision: 'allow' });
        assert.ok(pinState.approvalReplayTombstones.has(tombstoneKey('ap-post-window')),
          '窗口关闭后墓碑照常落下');
        assert.ok(pinState.approvalReplayTombstones.size <= 512,
          '下一个插入后 map 仍在 512 上界内');
        assert.ok(!pinState.approvalReplayTombstones.has('s1\u0000ap-oversized-2'),
          '最老未钉条目被下一个插入照常挤出');
      }
    }

    // ── 评审 P2（Jensen 2026-12-18）：全钉满 512 时淘汰最老 pinned 墓碑
    // 不能只是忘掉证据——那会让在途快照把已决议审批重新插回活卡。淘汰
    // 一个 pinned 墓碑必须推进该会话的回放终态代（失效整个在途窗口），
    // 而未钉淘汰（普通 LRU）不得误脉冲终态代。
    {
      const trackerSource = read('src', 'shared', 'bridge-shared-helpers.js');
      const trackerWin = {};
      vm.runInContext(trackerSource, vm.createContext({ window: trackerWin, globalThis: trackerWin, console, Date, String }),
        { filename: 'approval-card-lane-tombstone-evict-invalidate.js' });
      // 1) 全钉满 512 → 新插入淘汰最老 pinned → 推进在途会话的终态代。
      const state = { approvalReplayInFlight: new Map([['s1', 1]]) };
      const tracker = trackerWin.PinvouBridgeShared.createStateApprovalTombstoneTracker(state);
      tracker.tombstone('s1', 'ap-evict-pinned');
      for (let i = 0; i < 511; i++) tracker.tombstone('s1', `ap-pin-${i}`);
      assert.equal(state.approvalReplayTombstones.size, 512, '前置：512 硬上界全钉');
      assert.equal((state.approvalReplayTerminalSeq && state.approvalReplayTerminalSeq.get('s1')) || 0, 0,
        '前置：窗口内未发生 pinned 淘汰前终态代不动');
      tracker.tombstone('s1', 'ap-new');
      assert.equal(state.approvalReplayTombstones.size, 512, '淘汰后仍守 512 硬上界');
      assert.ok(!state.approvalReplayTombstones.has('s1\u0000ap-evict-pinned'),
        '最老 pinned 墓碑被淘汰');
      assert.equal(state.approvalReplayTerminalSeq.get('s1'), 1,
        '淘汰 pinned 墓碑必须推进该会话的回放终态代，使在途快照整批作废');
      // 2) 普通未钉淘汰不得推进终态代。
      const plainState = {};
      const plainTracker = trackerWin.PinvouBridgeShared.createStateApprovalTombstoneTracker(plainState);
      for (let i = 0; i < 513; i++) plainTracker.tombstone('s2', `ap-plain-${i}`);
      assert.ok(!plainState.approvalReplayTerminalSeq || !plainState.approvalReplayTerminalSeq.has('s2'),
        '未钉墓碑的普通 LRU 淘汰不得误伤回放终态代');
    }

    // ── reviewer P2（评审 5749588942 / 5749912714）：窗口关闭回收不得早于
    // 返回快照的消费 ── 3f8f6a4d1 把「释放 pin + 回收」放进读回程的
    // finally，而 pending 的消费（approvalIsTombstoned 过滤）在其后：窗口外
    // 未钉的老墓碑——正是回程要据以拦卡的证据——会在消费前被关窗回收挤出，
    // 已决审批以活卡插回。时序：老墓碑（窗口外落、未钉、最老）在返回快照
    // 里 → 在途窗口内同会话决议把 map 顶过 512（窗口内全被钉；老 id 自身
    // 的重复决议在窗口内转钉且保持最老位）→ 关窗时释放 pin 后回收挤出最老
    // 未钉 = 老墓碑 → 消费时查无墓碑。修复后：窗口（释放 pin + 回收）只在
    // 最后一个在途快照的返回 pending 已被消费或作废之后关闭；读取失败 /
    // 消费抛错仍由关闭 finally 兜底（错误路径回归见本块末）。
    {
      const makeSessionsApi = () => {
        const sessionsSource = read('src', 'shared', 'bridge-shared-helpers.js') + '\n'
          + read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
        const sessionsRoot = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
        vm.runInContext(sessionsSource, vm.createContext({
          window: sessionsRoot, globalThis: sessionsRoot, console, Date, String, setTimeout, clearTimeout,
        }), { filename: 'approval-card-lane-sessions-order.js' });
        return sessionsRoot.__PINVOU_TAURI_BRIDGE_FEATURES__.sessions;
      };
      const baseDi = invokeImpl => ({
        state: pinState, // 与 chat-events 共用同一 state：墓碑 / pin / 在途计数跨面共享
        listen: null, // 不挂会话事件监听（工厂对非函数 listen 跳过注册）
        notify() {},
        bt: key => key,
        timeStr: () => '12:00',
        invoke: invokeImpl,
        sessionStates: { s1: { loadedFromDisk: true, messages: [], chatItems: [], artifacts: [] } }, // 快路径缓冲
        runSyncOnSession(_sid, callback) { callback(); },
        addChatItem(item) { pinState.chatItems.push(item); },
        addSystemItem() {},
        turnUsageDirty: {},
        scheduledRunSessionOwners: {},
        personaPlaceholderTitles: {},
        currentStreamText: '', currentStreamId: 0,
        pendingAssistantText: '', pendingAssistantBlocks: [],
        itemIdSeq: 0, toolMeta: {},
        filterSessionArtifacts: list => list || [],
        scheduleShellPoll() {},
        syncModeState: () => Promise.resolve(),
        syncActivePersona: () => Promise.resolve(),
        syncMountedCollection: () => Promise.resolve(),
        loadMemoryOverview: () => Promise.resolve(),
        reconcileArtifacts() {},
        resetPendingAssistant() {},
        rerenderFromMessages() {},
      });
      const resetReplayState = () => {
        pinState.approvalReplayTombstones = new Map();
        pinState.approvalReplayPinnedTombstones = new Set();
        pinState.approvalReplayInFlight = new Map();
        pinState.chatItems.length = 0;
        pinState.activeSessionId = null; // 快路径要求目标会话 != 当前会话
      };
      // 在途窗口内构造「512 且全部被钉」的关窗前态：510 条窗口内决议入图
      // 入钉，老墓碑 ap-old 对自身 id 的重复决议（resolve 回声收敛场景）
      // 在窗口内转钉且保持最老插入位，再 1 条决议填满硬上界 512（全被钉）。
      const floodInWindow = (prefix, oldId) => {
        for (let i = 0; i < 510; i++) {
          laneEmit('chat:approval_resolved', { approval_id: `${prefix}-${i}`, decision: 'allow' });
        }
        laneEmit('chat:approval_resolved', { approval_id: oldId, decision: 'allow' });
        laneEmit('chat:approval_resolved', { approval_id: `${prefix}-extra`, decision: 'allow' });
        assert.equal(pinState.approvalReplayTombstones.size, 512,
          '关窗前态：硬上界内 512 条全被钉（510 洪泛 + 老墓碑转钉 + 1 条）');
        assert.equal(pinState.approvalReplayPinnedTombstones.size, 512,
          '关窗前态：窗口内全部墓碑被 pin（含老墓碑的窗口内重复决议）');
      };
      const snapshotFor = oldId => [
        { approvalId: oldId, toolName: 'shell_exec', description: 'd' },
        { approvalId: 'ap-live', toolName: 'write_file', description: 'd' },
      ];

      // 1) 最后一个在途回程（单快照窗口）：消费必须先于关窗回收——未修复
      //    时本用例失败（复现评审探针：老墓碑被回收挤出后活卡插回）。
      {
        resetReplayState();
        laneEmit('chat:approval_resolved', { approval_id: 'ap-old', decision: 'deny' });
        assert.ok(pinState.approvalReplayTombstones.has('s1\u0000ap-old') &&
          !pinState.approvalReplayPinnedTombstones.has('s1\u0000ap-old'),
          '前置：窗口外老墓碑已落且未被钉');
        const api = makeSessionsApi()(baseDi(async name => {
          if (name === 'get_pending_approvals') {
            floodInWindow('ap-flood-a', 'ap-old'); // 读在途：窗口内全部转钉
            return snapshotFor('ap-old');
          }
          return null;
        }));
        const switched = await api.switchToSessionInternal('s1');
        assert.equal(switched, true, '重放随快路径完成');
        assert.ok(pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-live'),
          '同快照的无墓碑条目照常插卡（证明消费块确实执行）');
        assert.ok(!pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-old'),
          '核心断言：关窗回收不得早于消费——老墓碑必须在消费时仍在场拦住活卡插回');
        assert.ok(!pinState.approvalReplayInFlight.has('s1'), '最后回程必须清理在途计数');
        assert.equal(pinState.approvalReplayTombstones.size, 512,
          '消费后的关窗回收仍把 map 修剪回 512 上界（回收不丢，只是延后到消费之后）');
        assert.equal(pinState.approvalReplayPinnedTombstones.size, 0, '关窗释放全部 pin');
      }

      // 2) 同 sid 双快照：前一快照仍在途（计数>0）时，本回程不得关窗——
      //    消费照常、pin 保持、map 保持超限；关窗（释放+回收）只属于最后
      //    一个在途回程（见 3)）。
      {
        resetReplayState();
        laneEmit('chat:approval_resolved', { approval_id: 'ap-old', decision: 'deny' });
        pinState.approvalReplayInFlight.set('s1', 1); // 更早的同会话快照仍在途
        let reads = 0;
        const api = makeSessionsApi()(baseDi(async name => {
          if (name === 'get_pending_approvals') {
            reads += 1;
            if (reads === 1) {
              floodInWindow('ap-flood-b', 'ap-old');
              return snapshotFor('ap-old');
            }
          }
          return null;
        }));
        const switched = await api.switchToSessionInternal('s1');
        assert.equal(switched, true, '重放随快路径完成');
        assert.ok(pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-live'),
          '非最后回程的快照仍照常消费');
        assert.ok(!pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-old'),
          '非最后回程：窗口未关，老墓碑仍在场拦住活卡');
        assert.equal(pinState.approvalReplayInFlight.get('s1'), 1,
          '计数>0：窗口不关，清理留给最后的在途回程');
        assert.equal(pinState.approvalReplayTombstones.size, 512,
          '窗口未关：map 保持硬上界');
        assert.ok(pinState.approvalReplayPinnedTombstones.size > 0, '窗口未关：pin 保持');
      }

      // 3) 最后回程（2) 的窗口收口者）：消费先于关窗回收，随后计数清零、
      //    释放 pin、回收修剪回上界。
      {
        resetReplayState();
        laneEmit('chat:approval_resolved', { approval_id: 'ap-old', decision: 'deny' });
        const api = makeSessionsApi()(baseDi(async name => {
          if (name === 'get_pending_approvals') {
            floodInWindow('ap-flood-c', 'ap-old');
            return snapshotFor('ap-old');
          }
          return null;
        }));
        const switched = await api.switchToSessionInternal('s1');
        assert.equal(switched, true, '重放随快路径完成');
        assert.ok(!pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-old'),
          '最后回程：消费先于关窗回收，老墓碑拦住活卡插回');
        assert.ok(pinState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-live'),
          '最后回程的快照照常消费');
        assert.ok(!pinState.approvalReplayInFlight.has('s1'), '最后回程清理在途计数');
        assert.equal(pinState.approvalReplayTombstones.size, 512, '关窗回收修剪回 512 上界');
        assert.equal(pinState.approvalReplayPinnedTombstones.size, 0, '关窗释放全部 pin');
      }

      // 4) 错误路径：读取抛错（pending 作废）也必须关窗——释放 pin + 回收
      //    照旧，修复不得把窗口清理弄丢（try 体内提前 return 也要走 finally）。
      {
        resetReplayState();
        const api = makeSessionsApi()(baseDi(async name => {
          if (name === 'get_pending_approvals') {
            floodInWindow('ap-flood-d', 'ap-never');
            throw new Error('bridge read failed');
          }
          return null;
        }));
        const switched = await api.switchToSessionInternal('s1');
        assert.equal(switched, true, '读取失败不得阻塞会话切换');
        assert.equal(pinState.chatItems.filter(item => item.type === 'approval').length, 0,
          '作废快照不插任何卡');
        assert.ok(!pinState.approvalReplayInFlight.has('s1'), '错误路径必须关闭在途窗口');
        assert.equal(pinState.approvalReplayTombstones.size, 512, '错误路径仍回收修剪回 512 上界');
        assert.equal(pinState.approvalReplayPinnedTombstones.size, 0, '错误路径仍释放 pin');
      }
    }

    // ── reviewer P2（评审 5764675531）：缓冲回收不得在回放窗口开启时重置
    // 终态代栅栏 ── bridge.js 的 onSessionBufferPurged（LRU evict / delete）
    // 会调 purgeApprovalReplayTerminalSeq；若该 sid 的 get_pending_approvals
    // 快照仍在途，直接删条目会把已发生的终态 bump 一并抹掉——会话被逐出后
    // 重开、代数缺省 0，终态前发出的旧快照（captured fence 0）回程 0==0
    // 通过，已决审批以活卡插回。修复：窗口在途时暂缓（记入
    // approvalReplayTerminalSeqPurgePending），sessions.js 在最后一个在途
    // 回程关窗的 finally 里落地删除。时序复现（Jensen 点名的「终态→LRU
    // 回收→重开→旧快照返回」），走真实 switchToSessionInternal 重放路径。
    {
      const purgeChatEventsSource = read('src', 'shared', 'bridge-shared-helpers.js') + '\n'
        + read('src', 'platform', 'tauri', 'bridge', 'chat-events.js');
      const purgeWin = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
      vm.runInContext(purgeChatEventsSource, vm.createContext({ window: purgeWin, console, Date, String }),
        { filename: 'approval-card-lane-chat-events-purge-defer.js' });
      const purgeListeners = new Map();
      const purgeState = { activeSessionId: 's1', chatItems: [], messages: [] };
      const purgeCtx = {
        state: purgeState,
        listen(name, handler) { purgeListeners.set(name, handler); },
        notify() {},
        invoke: async () => null,
        turnUsageDirty: {},
        sessionStates: {},
        renderMarkdown: text => text,
        bt: key => key,
        onSessionEvent(_event, callback) { callback(); },
        runSyncOnSession(_sessionId, callback) { callback(); },
        addChatItem(item) { purgeState.chatItems.push(item); },
        addSystemItem(text) { purgeCtx.addChatItem({ type: 'system', text }); },
        timeStr: () => '12:00',
        flushPendingTextBlock() {},
      };
      const chatEventsApi = purgeWin.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'](purgeCtx);
      const makePurgeSessionsApi = invokeImpl => {
        const source = read('src', 'shared', 'bridge-shared-helpers.js') + '\n'
          + read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
        const sessionsRoot = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
        vm.runInContext(source, vm.createContext({
          window: sessionsRoot, globalThis: sessionsRoot, console, Date, String, setTimeout, clearTimeout,
        }), { filename: 'approval-card-lane-sessions-purge-defer.js' });
        return sessionsRoot.__PINVOU_TAURI_BRIDGE_FEATURES__.sessions({
          state: purgeState, // 与 chat-events 共用同一 state：终态代 / 在途计数跨面共享
          listen: null,
          notify() {},
          bt: key => key,
          timeStr: () => '12:00',
          invoke: invokeImpl,
          sessionStates: { s1: { loadedFromDisk: true, messages: [], chatItems: [], artifacts: [] } },
          runSyncOnSession(_sid, callback) { callback(); },
          addChatItem(item) { purgeState.chatItems.push(item); },
          addSystemItem() {},
          turnUsageDirty: {},
          scheduledRunSessionOwners: {},
          personaPlaceholderTitles: {},
          currentStreamText: '', currentStreamId: 0,
          pendingAssistantText: '', pendingAssistantBlocks: [],
          itemIdSeq: 0, toolMeta: {},
          filterSessionArtifacts: list => list || [],
          scheduleShellPoll() {},
          syncModeState: () => Promise.resolve(),
          syncActivePersona: () => Promise.resolve(),
          syncMountedCollection: () => Promise.resolve(),
          loadMemoryOverview: () => Promise.resolve(),
          reconcileArtifacts() {},
          resetPendingAssistant() {},
          rerenderFromMessages() {},
        });
      };
      const resetPurgeReplayState = () => {
        purgeState.approvalReplayTombstones = new Map();
        purgeState.approvalReplayPinnedTombstones = new Set();
        purgeState.approvalReplayInFlight = new Map();
        purgeState.approvalReplayTerminalSeq = new Map();
        purgeState.approvalReplayTerminalSeqPurgePending = new Set();
        purgeState.chatItems.length = 0;
        purgeState.activeSessionId = null; // 快路径要求目标会话 != 当前会话
      };
      const gatedInvoke = gate => async name => {
        if (name === 'get_pending_approvals') {
          await gate; // 快照在途：回程时机由测试控制
          return [{ approvalId: 'ap-stale', toolName: 'shell_exec', description: 'd' }];
        }
        return null;
      };
      const waitInFlight = async () => {
        for (let i = 0; i < 200; i++) {
          if ((purgeState.approvalReplayInFlight.get('s1') || 0) > 0) return;
          await new Promise(resolve => { setTimeout(resolve, 0); });
        }
        assert.ok(false, '快照在途窗口必须已登记（replayPendingApprovals 未进入）');
      };

      // 核心时序：快照发出（fence 0）→ 终态 bump 0→1 → 在途窗口内 LRU 回收
      // （条目必须存活）→ 回程 1≠0 整批作废 → 关窗落地暂缓回收 → 重开从 0 重臂。
      {
        resetPurgeReplayState();
        let releaseSnapshot;
        const gate = new Promise(resolve => { releaseSnapshot = resolve; });
        const api = makePurgeSessionsApi(gatedInvoke(gate));
        const switched = api.switchToSessionInternal('s1'); // 不 await：invoke 挂起中
        await waitInFlight();
        // 终态推进重放代数 0→1：直接置表（chat:done 监听器的完整 DI 依赖
        // 已由本文件源码契约钉住，见下方 approvalReplayTerminalSeq anchor；
        // 这里只关心回收与回程的时序，不重复装载整个终态清扫面）。
        purgeState.approvalReplayTerminalSeq.set('s1', 1);
        assert.equal(purgeState.approvalReplayTerminalSeq.get('s1'), 1, '前置：终态已推进重放代数');
        // 在途窗口内的缓冲回收（模拟 bridge.js onSessionBufferPurged 回调）。
        chatEventsApi.purgeApprovalReplayTerminalSeq('s1');
        assert.ok(purgeState.approvalReplayTerminalSeq.has('s1'),
          '在途窗口内回收必须暂缓：终态代条目存活（不得在快照在途时重置栅栏代数）');
        assert.ok(purgeState.approvalReplayTerminalSeqPurgePending.has('s1'),
          '暂缓回收标记在册（关窗后由 sessions.js 落地）');
        releaseSnapshot(); // 快照回程
        await switched;
        assert.ok(!purgeState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-stale'),
          '终态后的旧快照回程见栅栏 1≠0 整批作废（已决审批不得插回活卡）');
        assert.ok(!purgeState.approvalReplayInFlight.has('s1'), '窗口已关闭');
        assert.ok(!purgeState.approvalReplayTerminalSeq.has('s1'),
          '关窗 finally 落地暂缓回收：条目随缓冲死亡（重开即从 0 重臂）');
        assert.ok(!purgeState.approvalReplayTerminalSeqPurgePending.has('s1'), '暂缓标记已清');
      }

      // 负控 1：无在途窗口时回收照旧直删（round-8 L7-3 卫生语义保持）。
      {
        resetPurgeReplayState();
        purgeState.approvalReplayTerminalSeq.set('s1', 1);
        chatEventsApi.purgeApprovalReplayTerminalSeq('s1');
        assert.ok(!purgeState.approvalReplayTerminalSeq.has('s1'),
          '无在途窗口时回收照旧直删（条目不残留）');
        assert.ok(!purgeState.approvalReplayTerminalSeqPurgePending.has('s1'),
          '无在途窗口时不得留下暂缓标记');
      }

      // 负控 2（对照，未修复形态）：在途窗口内条目被直删 → 代数缺省 0，
      // 与 captured fence 0==0 通过 → 旧快照把已决审批插回活卡。用裸 Map
      // 操作模拟未修复的回收行为，钉住漏洞机制本身（变异红由提交前临时
      // 撤销 deferral 分支另证）。
      {
        resetPurgeReplayState();
        let releaseSnapshot;
        const gate = new Promise(resolve => { releaseSnapshot = resolve; });
        const api = makePurgeSessionsApi(gatedInvoke(gate));
        const switched = api.switchToSessionInternal('s1');
        await waitInFlight();
        purgeState.approvalReplayTerminalSeq.set('s1', 1); // 终态 bump 0→1
        purgeState.approvalReplayTerminalSeq.delete('s1'); // 未修复的回收：条目直接死亡
        releaseSnapshot();
        await switched;
        assert.ok(purgeState.chatItems.some(item => item.type === 'approval' && item.approvalId === 'ap-stale'),
          '对照（未修复形态）：条目被删后代数缺省 0==0，旧快照把已决审批插回活卡');
      }
    }

    // ── 宿主 P2：未知终态处置（decision "unknown"）——主车道运行时 ──
    // 后端未知终态臂（ack + settle 双窗）摘除登记并广播 resolved-shaped
    // 事件、decision "unknown"。挂载面必须把卡渲染成不可决的未知态
    // （resolved=false 但 cardState=unknown，按钮面消失），不得保留可点
    // 的 active；迟到的权威决议事件仍要能就地收口（reconcile）。
    {
      pinState.approvalReplayTombstones = new Map();
      pinState.approvalReplayPinnedTombstones = new Set();
      pinState.approvalReplayInFlight = new Map();
      pinState.chatItems.length = 0;
      laneEmit('chat:approval_required', {
        approval_id: 'ap-unk', tool_name: 'shell_exec',
        description: 'd', input: null, force_prompt: false,
      });
      laneEmit('chat:approval_resolved', { approval_id: 'ap-unk', decision: 'unknown' });
      const unknownCard = pinState.chatItems.find(item => item.type === 'approval' && item.approvalId === 'ap-unk');
      assert.ok(unknownCard, '未知终态处置必须在场出卡后再落未知态');
      assert.equal(unknownCard.cardState, 'unknown', '未知终态卡必须落 unknown 态');
      assert.equal(unknownCard.resolved, false, '未知终态不得落 resolved（迟到权威决议仍可对账）');
      assert.equal(unknownCard.submitting, false, '未知终态必须清除提交中标志');
      // 迟到权威决议就地收口（reconcile）：resolved=true + 终态。
      laneEmit('chat:approval_resolved', { approval_id: 'ap-unk', decision: 'deny' });
      assert.equal(unknownCard.resolved, true, '迟到的权威决议必须收口未知卡');
      assert.equal(unknownCard.cardState, 'denied', '收口后卡落真实终态');
      // 确定拒绝语义不变：回声只对未决卡生效的既有约束不受影响。
      // 除 "unknown" 外的未知值仍是畸形载荷 no-op（fail-neutral 保留）。
      laneEmit('chat:approval_required', {
        approval_id: 'ap-mal2', tool_name: 'shell_exec',
        description: 'd', input: null, force_prompt: false,
      });
      laneEmit('chat:approval_resolved', { approval_id: 'ap-mal2', decision: 'allow_all' });
      const malformed = pinState.chatItems.find(item => item.type === 'approval' && item.approvalId === 'ap-mal2');
      assert.equal(malformed.cardState, 'active', '畸形决策值仍按 no-op（fail-neutral）');
      assert.equal(malformed.resolved, false, '畸形决策值不得落终态');
    }
  }

  // ── round-4 fail-neutral 的 native 车道同口径：未知决策值不得落终态 ──
  // 主车道（chat-events）已有 fail-neutral 钉；native lane 的 resolved
  // 分支曾是同样的三元直落 allowed 形状，这里锁行为：畸形回声 no-op，
  // 未决卡保持 active 等权威回声/终态清扫。
  {
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-mal', tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-mal', decision: 'allow_all',
    }), false, '未知决策值 no-op（无可视变化）');
    const malformed = lane.items.find(item => item.type === 'approval');
    assert.equal(malformed.resolved, false, '畸形回声不得落 resolved');
    assert.equal(malformed.cardState, 'active', '未决卡保持 active');
    // 缺失决策值同口径。
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-mal',
    }), false, '缺失决策值 no-op');
    assert.equal(lane.items.find(item => item.type === 'approval').cardState, 'active');
  }

  // ── 宿主 P2：未知终态处置——原生车道（CodexAcpView lane）运行时 ──
  // decision "unknown" 把卡落成不可决的 unknown 态（resolved=false，
  // NativeApprovalCard 的按钮面消失），不再邀请对可能已被消费的决策重复
  // 点击；迟到的权威决议事件仍可就地收口。确定拒绝（无广播）路径不变。
  {
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-nunk', tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    assert.equal(applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-nunk', decision: 'unknown',
    }), true, '未知终态处置落 unknown 态（可视变化）');
    const unknownCard = lane.items.find(item => item.type === 'approval');
    assert.equal(unknownCard.cardState, 'unknown', '原生车道未知卡必须落 unknown 态');
    assert.equal(unknownCard.resolved, false, '未知态不落 resolved（迟到权威决议仍可收口）');
    // 迟到权威决议就地收口。
    applyNativeChatEvent(lane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-nunk', decision: 'allow_for_session',
    });
    assert.equal(unknownCard.resolved, true, '迟到权威决议收口未知卡');
    assert.equal(unknownCard.cardState, 'allowed_session', '收口后落真实终态');
    // 无卡可落（absent 卡）时 unknown 仍落墓碑：登记已摘除，迟到重放不得复活。
    const absentLane = createNativeLane();
    assert.equal(applyNativeChatEvent(absentLane, 'chat:approval_resolved', {
      session_id: 's1', approval_id: 'ap-absent-unk', decision: 'unknown',
    }), false);
    applyNativeChatEvent(absentLane, 'chat:approval_required', {
      session_id: 's1', approval_id: 'ap-absent-unk', tool_name: 'shell_exec',
      description: 'd', input: null, intent_summary: null,
      approval_key: 'k', approval_grouping_key: 'g', force_prompt: false,
    });
    assert.equal(absentLane.items.filter(item => item.type === 'approval').length, 0,
      'unknown 落空也留墓碑（登记已摘除，重放不得复活）');
  }

  // ── chat:guardrail_denied：硬拒通知（不出卡）+ 稳定 reason 键透传 ──
  {
    const lane = createNativeLane();
    assert.equal(applyNativeChatEvent(lane, 'chat:guardrail_denied', {
      session_id: 's1', tool_name: 'shell_exec', reason: 'plan_mode',
    }), true);
    const notice = lane.items.find(item => item.type === 'system' && item.guardrailDenied);
    assert.ok(notice, '硬拒必须落一条系统提示');
    assert.equal(notice.toolName, 'shell_exec');
    assert.equal(notice.reason, 'plan_mode', 'reason 是稳定键，文案映射交给渲染层');
  }

  // ── chat:mode_changed：lane 无可视变化（native controls 由刷新路径驱动）──
  {
    const lane = createNativeLane();
    assert.equal(applyNativeChatEvent(lane, 'chat:mode_changed', {
      session_id: 's1', mode: 'auto', ask_on_guardrail: true,
    }), false, 'mode_changed 不得 bump 渲染（返回 false）');
    assert.equal(lane.items.length, 0, 'mode_changed 不产生 lane 项');
  }

  // ── 2. 源码契约 ─────────────────────────────────────────────────
  const chatEvents = read('src', 'platform', 'tauri', 'bridge', 'chat-events.js');
  const interaction = read('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  const sessionsBridge = read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
  const bridgeMain = read('src', 'platform', 'tauri', 'bridge.js');
  const codexView = read('src', 'features', 'codex', 'CodexAcpView.jsx');
  const chatView = read('src', 'features', 'chat', 'ChatView.jsx');
  const toolRenderers = read('src', 'features', 'tools', 'tool-renderers.jsx');
  const composerControls = read('src', 'features', 'chat', 'composer-controls.jsx');

  // round-19 评审 minor 3：chip 的未知档位归一必须落在 auto——每个桥侧
  // 畸形载荷兜底都把 yolo 显示视为最坏方向的谎，chip 不得与之相左；
  // 此前该三元式无红臂（回归成 `|| 'yolo'` 全套电池仍绿）。
  assert.match(
    composerControls,
    /const activeMode = ms\.mode === 'plan' \? 'plan' : ms\.mode === 'yolo' \? 'yolo' : 'auto';/,
    'chip 未知档位必须归一为 auto（绝不显示 yolo）',
  );
  assert.doesNotMatch(
    composerControls,
    /ms\.mode \|\| 'yolo'/,
    'chip 不得有 yolo 字面量兜底',
  );

  // chat-events：approval_required 监听器按 approvalId 去重后 addChatItem type "approval"。
  assert.match(chatEvents, /listen\("chat:approval_required"/, '聊天车道必须有审批卡监听器');
  assert.match(chatEvents, /function hasChatItemForApproval\(approvalId\) \{[\s\S]{0,300}?item\.type === "approval" && item\.approvalId === approvalId/,
    '去重按 type "approval" + approvalId（hasChatItemForTool 同款形态扫描）');
  assert.match(chatEvents, /if \(hasChatItemForApproval\(approvalId\)\) return;/, '重放/重复事件必须先去重');
  assert.match(chatEvents, /type: "approval",\s*\n\s*approvalId,/, '卡片项 type "approval" 携带 approvalId');
  // chat-events：guardrail_denied 按稳定 reason 键映射三语（BT 表）。
  assert.match(chatEvents, /listen\("chat:guardrail_denied"/, '守卫硬拒通知监听器');
  for (const key of ['session_denied', 'plan_mode', 'guardrail_ask_off']) {
    assert.ok(chatEvents.includes(`reason === "${key}"`), `reason 键 ${key} 必须按键映射文案`);
  }
  // chat-events：mode_changed 走统一收敛点（epoch 保护）。
  assert.match(chatEvents, /listen\("chat:mode_changed"/, '权威 mode 广播监听器');
  assert.match(chatEvents, /applyAuthoritativeModeState\(String\(p\.session_id\), p\)/,
    'mode_changed 必须经 applyAuthoritativeModeState 写回（在途 syncModeState 旧读作废）');

  // bridge.js：权威 modeState 形状扩为 { mode, multiAgent, askOnGuardrail }，缺省按开。
  assert.match(bridgeMain, /askOnGuardrail: st\.ask_on_guardrail == null \? true : !!st\.ask_on_guardrail/,
    'applyAuthoritativeModeState 必须携带 askOnGuardrail（缺省 true，旧负载不翻成关）');

  // interaction.js：tri-mode 桥接 API 与决策的显式 sessionId invoke 形状。
  assert.match(interaction, /async function setSessionMode\(targetSessionId, mode, askOnGuardrail\)/,
    'setSessionMode 支持显式目标会话与可选 askOnGuardrail');
  assert.match(interaction, /invoke\("set_session_mode", args\)/, '统一模式切换走 set_session_mode');
  assert.match(interaction, /async function setAskOnGuardrail\(targetSessionId, enabled\)/, '会话级守卫询问开关');
  assert.match(interaction, /invoke\("set_ask_on_guardrail", \{ sessionId: sid, enabled: !!enabled \}\)/,
    '守卫询问开关 invoke 形状（显式 sessionId）');
  assert.match(interaction, /const switchAttempt = shared\.beginModeSwitchAttempt\(\);/,
    'setAskOnGuardrail 必须在派发前取共享栅栏 attempt（与 setSessionMode 同一派发序，消除 ABA/跨面竞态）');
  assert.doesNotMatch(interaction, /askGuardrailAttempts/,
    '不得再用闭包内 per-sid 计数器：会 ABA 复用并在删除/重建后泄漏');
  assert.match(interaction, /let previousAsk = true;\s*runSyncOnSession\(sid, function \(\) \{\s*const confirmed = shared\.lastConfirmedAskOnGuardrail\(sid\);\s*previousAsk = typeof confirmed === "boolean"\s*\?\s*confirmed\s*:\s*\(state\.modeState && state\.modeState\.askOnGuardrail\) !== false;/,
    '乐观翻转前必须在触发会话的 runSyncOnSession 内记录最近确认的权威 ask 值（失败回滚基线；round-13：乐观写不得落裸全局面）');
  // reviewer P3：失败权威复核必须带 epoch 校验——重读发出到返回之间若落到
  // 更新的权威写回/广播（applyAuthoritativeModeState 统一 bump 共享 epoch
  // 表），本次读取已陈旧，应用它会覆盖更新的权威状态；丢弃后回滚值兜底
  // （syncModeState 同一契约）。同时校验共享栅栏：较新结算在重读窗口内落地
  // 时该恢复读也必须作废。
  assert.match(interaction, /const epoch = modeStateEpochs\[sid\] \|\| 0;[\s\S]{0,400}?if \(!shared\.isModeSwitchAttemptStale\(sid, switchAttempt\) &&\s*\(modeStateEpochs\[sid\] \|\| 0\) === epoch\) \{[\s\S]{0,200}?applyAuthoritativeModeState\(sid, ms\);/,
    'setAskOnGuardrail 失败重读必须捕获并校验 epoch（陈旧读取不得覆盖权威广播）');
  assert.match(interaction, /async function decideApproval\(approvalId, decision, targetSessionId\)/,
    '决策回传支持显式目标会话');
  assert.match(interaction, /invoke\("decide_approval", \{ sessionId: sid, approvalId, decision \}\)/,
    'decide_approval invoke 必须显式携带 sessionId（await 期间切会话不串台）');
  assert.match(interaction, /async function getPendingApprovals\(targetSessionId\)/, '挂起审批查询');
  assert.match(interaction, /async function planStuckGoAuto\(itemId, targetSessionId\)/,
    'plan-stuck 卡的 Auto 档继续（不经 Yolo 确认门）');

  // sessions.js：切会话重放（快/慢两条路径都要挂）。
  assert.match(sessionsBridge, /async function replayPendingApprovals\(sid\)/, '聊天车道切会话重放助手');
  assert.match(sessionsBridge, /invoke\("get_pending_approvals", \{ sessionId: sid \}\)/, '重放走挂起登记查询');
  assert.match(sessionsBridge, /item\.type === "approval" && item\.approvalId === approvalId/, '重放按 approvalId 去重');
  assert.equal(
    (sessionsBridge.match(/await replayPendingApprovals\(id\);/g) || []).length, 2,
    'switchToSessionInternal 的快路径与慢路径都必须挂重放',
  );
  // v3.5：物化时车道全局默认三档都应用（旧代码只认 plan，显式 yolo/auto 的
  // work 默认被静默丢弃）；草稿兜底与后端 resolved 默认对齐为 auto。
  assert.match(sessionsBridge, /\["plan", "yolo", "auto"\]\.includes\(laneDefault\)/,
    '未绑定物化应用三档车道默认');
  assert.match(sessionsBridge, /\["plan", "yolo", "auto"\]\.includes\(stagedDraftMode\)/,
    '绑定物化应用三档暂存 mode');

  // CodexAcpView：事件表 + 决策 invoke 形状 + remount 还原。
  for (const event of ['chat:approval_required', 'chat:guardrail_denied', 'chat:mode_changed']) {
    assert.ok(codexView.includes(`'${event}',`), `NATIVE_CHAT_EVENTS 必须包含 ${event}`);
  }
  assert.match(codexView, /invoke\('decide_approval', \{ sessionId: sid, approvalId, decision \}\)/,
    '原生车道决策 invoke 必须显式携带 sessionId');
  assert.match(codexView, /invoke\('get_pending_approvals', \{ sessionId: target \}\)/,
    'loadSession 原生分支必须还原挂起审批卡（经共享重放 helper 的 fetch 依赖）');
  // 「查询 camelCase → 事件 snake_case」重灌自评审 item 4 起收敛到共享 helper
  // （code-native-lane.js），还原与 decide 失败对账共用同一去重键实现。
  const nativeLaneReplaySrc = read('src', 'features', 'codex', 'code-native-lane.js');
  assert.match(nativeLaneReplaySrc, /applyNativeChatEvent\(lane, 'chat:approval_required', \{[\s\S]{0,400}?approval_id: entry\.approvalId/,
    '还原按「查询 camelCase → 事件 snake_case」重灌（与 live 事件同一去重键，helper 内）');
  assert.match(codexView, /if \(name === 'chat:mode_changed' && sessionId === activeIdRef\.current\) \{[\s\S]{0,600}?refreshNativeControls\(sessionId\)/,
    'mode_changed 经 refreshNativeControls 权威刷新（请求序号 + 归属保护）');
  // reviewer P3：原生开关失败不再回滚捕获旧值——两次相反写入都失败时各自
  // 回滚会把显示停在两次写都没落库的值上；失败改走 refreshNativeControls
  // 权威重读（自带请求序号代际 + 归属守卫）收敛到后端事实。
  {
    const toggleSlice = codexView.slice(
      codexView.indexOf('async function toggleNativeAskOnGuardrail'),
      codexView.indexOf('/// 确认卡【确认】'),
    );
    assert.ok(toggleSlice.includes('async function toggleNativeAskOnGuardrail'), '切片必须命中开关函数');
    assert.match(toggleSlice, /catch \(err\) \{[\s\S]{0,200}?showError\(err\);[\s\S]{0,200}?await refreshNativeControls\(targetSessionId\);/,
      '开关失败必须走 refreshNativeControls 权威重读收敛（不恢复捕获旧值）');
    assert.ok(!toggleSlice.includes('previous'), '开关失败路径不得残留捕获旧值回滚');
  }
  // v3.5：Auto→Yolo 直达（旧代码无此分支，Yolo 点击静默落空）；确认门对
  // 一切进入 Yolo 的切换生效。
  assert.match(codexView, /if \(target === 'yolo'\) \{\s*\n\s*const prefs = await refreshCodePermPrefs\(\);/,
    '原生车道 Yolo 确认门不再绑定 isPlan');
  assert.match(codexView, /target === 'yolo' && isPlan\s*\?\s*await invoke\('exit_plan_to_yolo'[\s\S]{0,400}?: target === 'yolo'\s*\?\s*await invoke\('set_session_mode', \{ sessionId: sid, mode: 'yolo' \}\)/,
    'Plan 退回 exit_plan_to_yolo；Auto→Yolo 走 set_session_mode（sid 显式钉目标，确认门回程切会话不打 live-active；r8-followup-2 起为条件三元）');
  // v3.5：草稿暂存 auto 也随建会话应用（旧代码只认 plan/yolo）。
  assert.match(codexView, /staged\.mode === 'yolo'\s*\?\s*await invoke\('exit_plan_to_yolo'[\s\S]{0,200}?: staged\.mode === 'auto'\s*\?\s*await invoke\('set_session_mode', \{ sessionId, mode: 'auto' \}\)/,
    '原生车道草稿暂存 auto 落地（r8-followup-2 起为条件三元）');
  // r8-followup-2 P2：三元不得有兜底臂——model/collection/multiAgent-only
  // 草稿（hasStaged 同样放行）此前不发任何模式写，catch-all 会把会话的
  // resolved Plan/Yolo 默认覆写成 Auto（J 执行级复现三例）。
  assert.match(codexView, /staged\.mode === 'auto'\s*\?\s*await invoke\('set_session_mode', \{ sessionId, mode: 'auto' \}\)\s*\n\s*:\s*null;/,
    '草稿暂存三元以 null 收尾：未显式暂存 mode 的控制-only 草稿不得落任何模式写');

  // ChatView：auto 分支在门之前直返；YOLO 确认门对一切进入 Yolo 的切换生效
  // （v3.5：Auto→Yolo 直达同一门 + set_session_mode，不再绕道 Plan）。
  {
    const handler = chatView.slice(
      chatView.indexOf('async function handleModeChipSwitch'),
      chatView.indexOf('async function handleToggleAskOnGuardrail'),
    );
    assert.ok(handler.includes('async function handleModeChipSwitch'), '切片必须命中 handleModeChipSwitch');
    const autoAt = handler.indexOf("target === 'auto'");
    const gateAt = handler.indexOf("if (target !== 'yolo') return;");
    assert.ok(autoAt >= 0, 'handleModeChipSwitch 必须有 auto 分支');
    assert.ok(gateAt > autoAt, 'auto 分支必须先于 Yolo 门直返（auto 永不过门）');
    assert.match(handler, /bridge\.interaction\.setSessionMode\(activeSessionId, 'auto'\)/,
      'auto 分支显式携带发起会话 sid');
    // v3.5：门后按来路分派——Plan 退回走 exit_plan_to_yolo；Auto→Yolo 走
    // set_session_mode（同显式 sid），消灭旧 `!isPlan` 早退的静默吞没。
    assert.match(handler, /if \(gateSid !== activeSessionIdRef\.current\) return;/, '门后归属复检仍在');
    assert.match(handler, /if \(isPlan\) \{[\s\S]{0,200}?exitPlanToYolo\(gateSid\);[\s\S]{0,200}?\} else if \(typeof bridge\.interaction\.setSessionMode === 'function'\) \{[\s\S]{0,200}?setSessionMode\(gateSid, 'yolo'\);/,
      'Plan 退回 exit_plan_to_yolo；Auto→Yolo 走 set_session_mode，均过同一确认门');
    assert.match(chatView, /chatYoloGateAllows\(gateSid, \{ kind: 'planStuckGo', itemId \}\)/,
      'plan-stuck 的 Yolo 继续仍走一次性确认门（动作显式入参）');
    // Auto 档继续：goAuto 短路在过门调用之前（不过门）。
    const planStuckHandler = chatView.slice(
      chatView.indexOf('async function handlePlanStuckGo'),
      chatView.indexOf('async function confirmChatYoloSwitch'),
    );
    const goAutoAt = planStuckHandler.indexOf("targetMode === 'auto'");
    const pendingAt = planStuckHandler.indexOf("chatYoloGateAllows(gateSid, { kind: 'planStuckGo', itemId })");
    assert.ok(goAutoAt >= 0 && pendingAt > goAutoAt, 'plan-stuck 的 Auto 继续不得记录 Yolo 确认动作');
    // chip 接线：askOnGuardrail + 开关回调 + 草稿态禁用（无会话可写）。
    assert.match(chatView, /askOnGuardrail=\{bs && bs\.modeState \? bs\.modeState\.askOnGuardrail : undefined\}/,
      '聊天车道 chip 读取 bridge modeState 的 askOnGuardrail');
    assert.match(chatView, /askToggleDisabled=\{!activeSessionId\s*\|\|\s*!\(bridge\.interaction && typeof bridge\.interaction\.setAskOnGuardrail === 'function'\)\}/,
      '草稿态（无会话）与无 setAskOnGuardrail 能力的表面（web）都禁用守卫开关');
    assert.match(chatView, /onToggleAskOnGuardrail=\{handleToggleAskOnGuardrail\}/, '开关回调接线');
    assert.match(chatView, /bridge\.interaction\.setAskOnGuardrail\(activeSessionId, enabled\)/,
      '开关走 bridge（乐观翻转 + 失败回滚在 bridge 层）');
  }

  // chat:done 终态清扫（v3.5）：后端 clear_pending 清登记后，残留 active 卡
  // 就地落 cancelled，不再可点。
  assert.match(chatEvents, /item\.type === "approval" && !item\.resolved[\s\S]{0,120}?item\.cardState = "cancelled";/,
    'turn 终态清扫未决策审批卡');
  assert.match(chatEvents, /item\.type === "approval" && item\.approvalId === approvalId/, 'live 事件按 approvalId 去重');

  // round-2 M5：决策收敛广播 chat:approval_resolved——只对未决卡生效（幂等），
  // 决策值映射三终态；不覆盖发起方的乐观终态与终态清扫的 cancelled。
  // round-4：未知/缺失决策值先按 no-op 早退（fail-neutral）——审批面上的
  // 畸形载荷不得把未决卡映射成 "allowed"。宿主 P2：权威 "unknown" 处置
  // 加入白名单（落 unknown 态），其余未知值仍是畸形 no-op。
  assert.match(read('src', 'shared', 'bridge-shared-helpers.js'),
    /const APPROVAL_RESOLUTION_DECISIONS = \["deny", "allow", "allow_for_session", "unknown"\];/,
    '审批决策白名单必须收敛到共享助手（双车道同一词汇表）');
  assert.match(chatEvents, /listen\("chat:approval_resolved", function \(e\) \{ onSessionEvent\(e, function \(\) \{[\s\S]{0,560}?!window\.PinvouBridgeShared\.isApprovalResolutionDecision\(decision\)[\s\S]{0,260}?item\.type === "approval" && item\.approvalId === approvalId && !item\.resolved[\s\S]{0,300}?decision === "deny" \? "denied"[\s\S]{0,120}?"allowed_session"/,
    '收敛广播处理器拒识别未知决策、只落未决卡并映射三终态');
  // round-2 M5：decideApproval 的失败恢复不得覆盖终态清扫已落的 cancelled
  // （await 期间 chat:done 先到 → catch 恢复让位 resolved）。宿主 P2：
  // 同一恢复还必须让位已落地的 unknown 处置（卡已是 unknown 态时不得
  // 翻回 active，见 unknown 守卫的独立钉）。
  assert.match(interaction, /card\.submitting = false;[\s\S]{0,1600}?if \(card\.resolved\) \{[\s\S]{0,700}?card\.cardState = previous\.cardState;/,
    'decide 失败恢复让位终态（不复活已取消卡；恢复臂现为 else 分支——lint 波翻转 no-negated-condition，行为不变）');

  // round-2 M1：聊天车道草稿态芯片切换必须落到 setDraftMode（绝不静默吞没），
  // 且草稿 Yolo 过同一一次性确认门（codex 车道 needsYoloConfirmation 对草稿
  // 生效，两车道同约）。
  {
    const handler = chatView.slice(
      chatView.indexOf('async function handleModeChipSwitch'),
      chatView.indexOf('async function handleToggleAskOnGuardrail'),
    );
    const draftAt = handler.indexOf('if (!activeSessionId) {');
    const setSessionAt = handler.indexOf("bridge.interaction.setSessionMode(activeSessionId, 'auto')");
    assert.ok(draftAt >= 0, 'handleModeChipSwitch 必须有草稿分支');
    assert.ok(setSessionAt > draftAt, '草稿分支先于已物化会话的 setSessionMode 路径');
    assert.match(handler, /await bridge\.interaction\.setDraftMode\(target\);/,
      '草稿态 auto/yolo 切换写 lane 全局默认（setDraftMode），不吞没');
    assert.match(handler, /chatYoloGateAllows\(null, \{ kind: 'modeChip', via: 'draftMode' \}\)/,
      '未绑定草稿点 Yolo 过一次性确认门（动作显式入参）');
    assert.match(chatView, /await resolveBindingForGate\(gateSid\);[\s\S]{0,800}?if \(typeof bridge\.interaction\.getCodePermissionPrefs === 'function'\) \{[\s\S]{0,400}?needsYoloConfirmation\(prefs\)/,
      'round-7 P2：门判定不再按目录绑定收窄——未绑定会话同样咨询 prefs（entry-scoped；round-4 P2 后间隙含生命周期代际复查）');
  }

  // round-2 M4：codex Yolo 确认门在 entry 捕获发起会话，确认回程切会话也
  // 落在弹门会话上（live-active 从未见过门卡）；round-9 补钉来路档位
  // （fromAuto）：exit_plan_to_yolo 与 set_session_mode('yolo') 今天等价，
  // 把 Plan→Yolo 退回与 Auto→Yolo 直达各自钉在发起命令族上防静默分叉。
  assert.match(codexView, /setPendingYoloSwitch\(\{ draft: !activeId, sid: activeId \|\| null, fromAuto: !isPlan \}\)/,
    '确认门捕获发起会话 sid 与来路档位');
  assert.match(codexView, /performNativeModeSwitch\('yolo', \{ isPlan: !pending\.fromAuto \}, pending\.sid\)/,
    '确认落点钉在弹门会话，并按来路命令族分派');
  assert.match(codexView, /const sid = \(typeof targetSessionId === 'string' && targetSessionId\)\s*\n\s*\? targetSessionId\s*\n\s*: activeId;/,
    'performNativeModeSwitch 支持显式目标会话');
  assert.match(codexView, /const isActiveTarget = sid === activeId;/, '非当前会话目标不刷本会话控件');

  // round-2 M3：codex 车道 turn 终态也清扫审批卡（与主车道同约，此前只有
  // 主车道有——僵尸可点卡）。
  assert.match(read('src', 'features', 'codex', 'code-native-lane.js'), /item\.type === 'approval' && !item\.resolved[\s\S]{0,80}?item\.cardState = 'cancelled';/,
    'codex 车道终态清扫未决审批卡');


  // tool-renderers：ApprovalCard 三按钮 + PlanStuckCard 的 Auto/Yolo 双出路。
  assert.match(toolRenderers, /const ApprovalCard = \(\{ item, t, onDecide \}\) => \{/, '审批卡组件');
  assert.match(toolRenderers, /decide\('allow'\)/, 'Allow 按钮');
  assert.match(toolRenderers, /decide\('allow_for_session'\)/, 'Allow for session 按钮');
  assert.match(toolRenderers, /decide\('deny'\)/, 'Deny 按钮');
  assert.match(toolRenderers, /export \{[^}]*ApprovalCard[^}]*\}/, 'ApprovalCard 必须导出');
  assert.match(toolRenderers, /const goStuck = \(target\) => \{[\s\S]{0,120}?onGo\(item\.id, target\);/,
    'plan-stuck 卡的 Auto/Yolo 出路（经 onGo 的 mode 参数;缺 onGo 拒绝静默,round-18）');
  assert.match(toolRenderers, /goStuck\('yolo'\)/, 'plan-stuck 卡的 Yolo 出路');
  assert.match(toolRenderers, /goStuck\('auto'\)/, 'plan-stuck 卡的 Auto 出路');

  // ── 宿主 P2：未知终态处置在两个挂载面都渲染成不可决的未知态 ──
  // 后端未知终态臂（ack + settle 双窗）登记已摘除 + 广播 decision
  // "unknown"；resolved-shaped 收敛事件把挂载卡改成 cardState "unknown"
  // （resolved 保持 false，迟到权威决议仍可收口）。按钮面必须消失：
  // 渲染分支走 `done || unknownOutcome`（与终态同一臂），lockButtons 覆盖
  // unknownOutcome，状态文案读 approvalOutcomeUnknown / nativeApproval-
  // OutcomeUnknown（i18n 三语齐备）。determine 拒绝臂不广播，行为不变。
  {
    const approvalSlice = toolRenderers.slice(
      toolRenderers.indexOf('const ApprovalCard = ({ item, t, onDecide }) => {'),
      toolRenderers.indexOf('export { ToolOutput'),
    );
    assert.match(approvalSlice, /const unknownOutcome = !done && !submitting && item\.cardState === 'unknown';/,
      '未知终态判定（resolved=false + cardState=unknown + 非提交中）');
    assert.match(approvalSlice, /const lockButtons = submitting \|\| webReadOnly \|\| unknownOutcome;/,
      '未知态必须锁按钮');
    assert.match(approvalSlice, /done \|\| unknownOutcome \? \([\s\S]{0,200}?statusText\}<\/div>\s*\) : \(/,
      '未知态走终态渲染臂（按钮面消失）');
    assert.match(approvalSlice, /unknownOutcome \? t\.approvalOutcomeUnknown/,
      '未知态状态文案读 approvalOutcomeUnknown');
    const nativeSlice = codexView.slice(
      codexView.indexOf('function NativeApprovalCard'),
      codexView.indexOf('// 原生车道的 Plan 方案审批卡'),
    );
    assert.match(nativeSlice, /const unknownOutcome = !done && !submitting && item\.cardState === 'unknown';/,
      '原生车道未知终态判定');
    assert.match(nativeSlice, /done \|\| unknownOutcome \? \(/,
      '原生车道未知态走终态渲染臂（按钮面消失）');
    assert.match(nativeSlice, /copy\.nativeApprovalOutcomeUnknown/,
      '原生车道未知态文案读 nativeApprovalOutcomeUnknown');
    for (const lang of ['en', 'ja', 'zh']) {
      const copy = read('src', 'shared', 'i18n', `${lang}.js`);
      assert.ok(copy.includes('approvalOutcomeUnknown:'), `${lang}: approvalOutcomeUnknown 必须三语齐备`);
      assert.ok(copy.includes('nativeApprovalOutcomeUnknown:'), `${lang}: nativeApprovalOutcomeUnknown 必须三语齐备`);
    }
    // 后端广播源钉在 interaction.rs 的 ordering pin（cargo 侧）；这里钉
    // 主车道/原生车道两枚监听器都认 "unknown" 决策值（缺一处即红）。
    assert.match(read('src', 'shared', 'bridge-shared-helpers.js'),
      /const APPROVAL_RESOLUTION_DECISIONS = \["deny", "allow", "allow_for_session", "unknown"\];/,
      '共享决策白名单必须认 unknown 决策值（主车道/Web 同源）');
    assert.match(chatEvents, /window\.PinvouBridgeShared\.isApprovalResolutionDecision\(decision\)/,
      '主车道收敛监听器必须经共享白名单认 unknown 决策值');
    const nativeLaneSource = read('src', 'features', 'codex', 'code-native-lane.js');
    assert.match(nativeLaneSource, /\['deny', 'allow', 'allow_for_session', 'unknown'\]\.includes\(decision\)/,
      '原生车道收敛分支必须认 unknown 决策值');
    // decideApproval 失败恢复必须让位已落地的 unknown 处置（事件先落时
    // 不得把卡翻回 active）。
    assert.match(interaction, /if \(card\.cardState === "unknown"\) return;[\s\S]{0,700}?card\.cardState = previous\.cardState;/,
      '失败恢复必须让位已落地的 unknown 处置（事件先落时不翻回 active；恢复臂现为 else 分支——lint 波翻转条件，行为不变）');
  }

  // composer chip：三档选项（Yolo→Auto→Plan，从最宽松到最严格）+ 仅非 Plan 档显示守卫开关。
  assert.match(composerControls, /switchTo\('yolo'\)[\s\S]{0,900}?switchTo\('auto'\)[\s\S]{0,900}?switchTo\('plan'\)/,
    '下拉顺序 Yolo → Auto → Plan（从最宽松到最严格；round-13 的 Auto 行 disabled/title 属性加宽了窗口）');
  assert.match(composerControls, /const showAskToggle = activeMode !== 'plan';/, '守卫开关只在 Auto/Yolo 档显示');
  assert.match(composerControls, /const askOnGuardrail = \(askOnGuardrailProp === undefined \|\| askOnGuardrailProp === null\)\s*\n\s*\? \(\(ms && ms\.askOnGuardrail\) !== false\)/,
    '展示值缺省按开（旧快照无此键不翻成关）');

  // ── 3. 主车道运行时（chat-events.js，session_nav_race 风格的 VM harness）──
  // round-4：源码契约之外补可执行回归——畸形收敛回声 fail-neutral、终态清扫
  // 保留显式决策、回声对已决卡幂等（正则 pin 锁形状，这里锁行为）。
  {
    const vmRoot = {};
    vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js') + '\n' + read('src', 'platform', 'tauri', 'bridge', 'chat-events.js'), {
      window: vmRoot, globalThis: vmRoot, setTimeout, clearTimeout,
    }, { filename: 'chat-events-harness.js' });
    const factory = vmRoot.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'];
    assert.equal(typeof factory, 'function', 'chat-events feature 工厂已注册');
    const listeners = {};
    const state = {
      settings: { language: 'zh' },
      chatItems: [],
      messages: [],
      modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
      sessions: [{ id: 's1' }],
      activeSessionId: 's1',
      artifacts: [],
      turnDirtyArtifacts: [],
      turnPresentedArtifacts: [],
      tokens: { max: 0 },
    };
    factory({
      state,
      listen: (event, handler) => { listeners[event] = handler; },
      notify: () => {},
      onSessionEvent: (e, fn) => fn(),
      runSyncOnSession: (sid, fn) => fn(),
      addChatItem: item => { item.id = 'item-' + (state.chatItems.length + 1); state.chatItems.push(item); },
      addSystemItem: text => { state.chatItems.push({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }); },
      addAuthoritySyncNotice: () => {},
      bt: key => key,
      timeStr: () => '',
      applyAuthoritativeModeState: () => {},
      recordAuthoritySyncDiagnostic: () => {},
      authoritySyncBufferSnapshot: () => ({}),
      isNotifySuppressed: () => false,
      invoke: () => Promise.resolve({}),
      turnUsageDirty: {},
      sessionStates: {},
      renderMarkdown: s => s,
      autoCreateScheduledTaskDraft: () => {},
      toolCallAlreadyStarted: () => false,
      toolCallAlreadyFinished: () => false,
      hasChatItemForTool: () => false,
      flushPendingTextBlock: () => {},
      flushAssistantMessageToHistory: () => {},
      startReasoningBlock: () => {},
      appendReasoningBlock: () => {},
      finalizeStreamingReasoning: () => {},
      reasoningEventIndex: () => 0,
      startThinking: () => {},
      thinkingTool: () => {},
      thinkingIdle: () => {},
      stopThinking: () => {},
      mergeFloatChunks: () => {},
      downsampleFromBase64: () => {},
      patchItemById: () => {},
      itemIdSeq: { value: 0 },
      pendingStreamNotifications: { get value() { return null; } },
      pendingAssistantText: { get value() { return ''; }, set value(v) {} },
      pendingAssistantBlocks: { get value() { return []; }, set value(v) {} },
      currentStreamText: { get value() { return ''; }, set value(v) {} },
      currentStreamId: { get value() { return 0; }, set value(v) {} },
      toolMeta: {},
      finalizeAssistantStreamBeforeReasoning: () => {},
      flushQueued: () => {},
      preserveInterruptedAssistantPresentation: () => {},
      cancelPendingStreamNotify: () => {},
      recordTurnStarted: () => {},
      markRemoteTurn: () => {},
      isScheduledRunSession: () => false,
      memoryWriteLabel: () => '',
      memoryWriteStatusLabel: () => '',
      normalizeMemoryCandidateText: s => s,
      handleMemoryWrite: () => {},
      scheduledTaskAutoCreateSeq: { get value() { return 0; } },
      shellToolResultDisplay: null,
      toolResultText: s => s,
      stripInternalToolRuntimeSuffix: s => s,
      toolResultDisplayContent: s => s,
      isShellExecutionTool: () => false,
      formatShellSnapshot: () => '',
      shellCommandForItem: () => '',
      shellSnapshotKey: () => '',
      basename: p => String(p),
      scheduleShellPoll: () => {},
      presentArtifactAbsPath: () => null,
      parseToolResultPayload: () => ({}),
      numOr0: v => v || 0,
      isPresentArtifactTool: () => false,
      artifactPathFromToolOutput: () => null,
      shouldUseToolOutputAsArtifact: () => false,
      noteArtifactChange: () => {},
      reconcileArtifacts: () => {},
      pushArtifactPath: () => {},
      extractArtifactPath: () => null,
      extractArtifactPaths: () => [],
      isDeliverable: () => false,
      isTmpPath: () => false,
      normalizedPath: p => p,
      isAbsPath: () => false,
      escapeHtml: s => s,
      mentionsShellTool: () => false,
      persistMessagesFor: () => {},
      hasUnresolvedItem: () => false,
      updateToolItem: () => {},
      saveWorkingSetTo: () => {},
      loadWorkingSetFrom: () => {},
      userMessageDisplayText: s => s,
      isInternalUserMessageProvenance: () => false,
      userMessageInputProvenance: () => '',
      makeQueuedMessage: () => ({}),
      stripMentionBlockForComposerRestore: s => s,
      rebuiltQueuedPayload: () => ({}),
      rebuiltQueuedMetaPayload: () => ({}),
      getComposerDraft: () => '',
      setComposerDraft: () => {},
      prefillComposer: () => {},
      queuedPayloadEnvelope: () => ({}),
      submitUserInput: () => {},
      planCardHydrationKey: () => '',
      parsePlanSnapshot: () => ({ plan: null, todos: null }),
      parseUserAnswers: () => null,
      parseCarefulBlocked: () => null,
      compactPruneRollupText: () => '',
      removeCompactionStartItem: () => {},
      addOrMergePruneCompaction: () => {},
      hasChatItemForApproval: undefined,
      touchSessionBuffer: () => {},
      getBuffer: () => ({ chatItems: state.chatItems, messages: [] }),
      flushPendingStreamRender: () => {},
      safeConsoleInfo: () => {},
      sweepUnpairedToolMeta: () => {},
      findPresentedArtifact: () => null,
      startMonitorPolling: () => {},
      reportSessionSwitchFailure: () => {},
      reconcileRemoteTurn: () => {},
      refreshHistoryList: () => Promise.resolve(),
    });

    const seedCard = (id, decision) => {
      state.chatItems.push({
        type: 'approval', approvalId: id, toolName: 'shell_exec', description: 'd',
        input: null, intentSummary: '', forcePrompt: false,
        resolved: !!decision, cardState: decision || 'active', submitting: false, time: '',
      });
    };

    // round-4 fail-neutral：未知/缺失 decision 的收敛回声不得把未决卡映射成
    // "allowed"——卡保持未决等权威回声/终态清扫。
    seedCard('ap-unk', null);
    const before = JSON.stringify(state.chatItems);
    listeners['chat:approval_resolved']({ payload: { session_id: 's1', approval_id: 'ap-unk', decision: 'SOME_NEW_DECISION' } });
    listeners['chat:approval_resolved']({ payload: { session_id: 's1', approval_id: 'ap-unk' } });
    assert.equal(JSON.stringify(state.chatItems), before, '未知/缺失决策 = no-op，卡不得被落成 allowed');

    // 幂等：deny 落未决卡；对已决卡（发起方乐观终态/清扫 cancelled）是 no-op。
    seedCard('ap-live', null);
    listeners['chat:approval_resolved']({ payload: { session_id: 's1', approval_id: 'ap-live', decision: 'deny' } });
    assert.equal(state.chatItems.at(-1).cardState, 'denied', 'deny 回声落终态');
    assert.equal(state.chatItems.at(-1).resolved, true);
    listeners['chat:approval_resolved']({ payload: { session_id: 's1', approval_id: 'ap-live', decision: 'allow' } });
    assert.equal(state.chatItems.at(-1).cardState, 'denied', '回声不覆盖已决卡');

    // 终态清扫：未决卡 → cancelled；显式决策保留。
    seedCard('ap-sweep', null);
    seedCard('ap-denied', 'denied');
    listeners['chat:done']({ payload: { session_id: 's1', generation: 1, status: 'Completed' } });
    const byId = Object.fromEntries(state.chatItems.map(item => [item.approvalId, item]));
    assert.equal(byId['ap-sweep'].cardState, 'cancelled', '未决卡就地落 cancelled');
    assert.equal(byId['ap-denied'].cardState, 'denied', '显式决策不被清扫覆盖');

    console.log('approval_card_lane: plain-lane runtime ok');
  }

  // ── 3. Web 车道 + 重放栅栏（评审 P2/P3 修复钉）────────────────────
  {
    const web = read('src', 'platform', 'web', 'bridge.js');
    // 去重键 = 会话 id + approval id：不同会话合法复用同一 approval id，
    // 全局 id-only Set 会吞掉第二个会话的等待说明；有界 Map（最旧逐出）。
    // chat:approval_resolved 清除等待通告并落同键 tombstone（有界 + 在途快照钉住），
    // 阻止晚到补读快照把已决审批复活成等待通告。
    assert.match(web, /const dedupKey = String\(p\.session_id \|\| ""\) \+ "\\u0000" \+ approvalId;/,
      'web 审批通告去重必须按 会话+approval id 复合键（全局 id-only 键跨会话吞通告）');
    assert.match(web, /webApprovalNoticeIds = new Map\(\)/,
      'web 审批通告去重必须是有界 Map 而非无界 Set');
    assert.match(web, /webApprovalNoticeIds\.size > WEB_APPROVAL_NOTICE_CAP/,
      'web 审批通告去重必须有界');
    assert.match(web, /listen\("chat:approval_resolved", function \(e\) \{[\s\S]{0,900}?window\.PinvouBridgeShared\.isApprovalResolutionDecision\(decision\)[\s\S]{0,200}?tombstoneWebApproval\(sid, approvalId\);/,
      'web 审批面必须监听 chat:approval_resolved，用共享白名单识别决策并在 onSessionEvent 外记录 tombstone');
    assert.match(web, /webApprovalTombstones = new Map\(\)/,
      'web 审批 resolved tombstone 必须是有界 Map');
    assert.match(web, /webApprovalTombstoneTracker = window\.PinvouBridgeShared\.createApprovalTombstoneTracker\(\{[\s\S]{0,300}?cap: WEB_APPROVAL_TOMBSTONE_CAP/,
      'web 审批 resolved tombstone 必须走共享有界 tracker（512 硬上界，双车道同实现）');
    assert.match(web, /sweepWebApprovalNoticesForSession\(sid\);\s*\n\s*const doneBuffer = sid \? getBuffer\(sid\) : null;/,
      'chat:done 终态必须清扫 webApprovalUnsupported 等待通告并 tombstone 其 id');
    assert.match(web, /if \(webApprovalNoticeIds\.has\(dedupKey\)\) return;\s*\n\s*if \(webApprovalIsTombstoned\(p\.session_id, approvalId\)\) return;/,
      'live approval_required 必须检查 tombstone，已决 id 不得重新落等待通告');
    // 受理前姿态门：Auto 档在受理前显式拒绝该不受支持的执行路径——
    // 事后通告不是完成态；姿态命令查找失败 fail-closed（可重试拒绝，
    // review P2：旧 fail-open 会在 posture 未知时受理，受理后才暴露
    // Web 端无法完成的流程）。
    assert.match(web, /invoke\("get_mode_state", \{ sessionId: sid \}\)/,
      'web 发送受理前必须解析会话姿态');
    assert.match(web, /let modeState = await invoke\("get_mode_state", \{ sessionId: sid \}\)\.catch\(function \(\) \{ return null; \}\);\s*\n\s*if \(!confirmedWebMode\(modeState\?\.mode\)\) \{\s*\n\s*modeState = await invoke\("get_mode_state"/,
      '姿态查找失败必须先即时重试一次（瞬态远程 RPC 失败是常态）');
    assert.match(web, /if \(!confirmedWebMode\(modeState\?\.mode\)\) \{\s*\n\s*webPostureUnknownAndThrow\(sid\);\s*\n\s*\}\s*\n\s*if \(modeState\.mode === "auto"\)/,
      '重试后模式仍未知必须受理前 fail-closed 拒绝（webPostureUnknown 可重试文案），Auto 门检在有效 modeState 上进行');
    assert.match(web, /modeState\.mode === "auto"[\s\S]{0,120}webAutoNoticeAndThrow\(sid\);/,
      'Auto 姿态必须在受理前显式拒绝（经共享拒绝助手，webAutoSendBlocked 三语文案）');
    assert.match(web, /function webPostureUnknownAndThrow\(sid\) \{[\s\S]{0,400}?addSystemItem\(bt\("webPostureUnknown"\)\);[\s\S]{0,200}?throw new Error\(bt\("webPostureUnknown"\)\);/,
      'posture 未知拒绝必须先落系统通告再 throw（用户面在受理前）');
    const postureHits = (web.match(/webPostureUnknown:/g) || []).length;
    assert.ok(postureHits >= 3, `webPostureUnknown 文案必须三语齐备（实得 ${postureHits} 处）`);
    assert.ok(!/webAutoSendNoticeSids\.set[\s\S]{0,400}webPostureUnknown/.test(web) && !/webPostureUnknownAndThrow[\s\S]{0,200}webAutoSendNoticeSids\.has/.test(web),
      'posture 未知拒绝不得复用 Auto 通告去重（可重试拒绝每次都要能重说）');
    const blockedHits = (web.match(/webAutoSendBlocked:/g) || []).length;
    assert.ok(blockedHits >= 3, `webAutoSendBlocked 文案必须三语齐备（实得 ${blockedHits} 处）`);
    assert.match(web, /function doSendForAdmitted\(/,
      '发送主体必须拆出为 doSendForAdmitted（姿态门先行，不重构调用方）');
    // 拒绝必须自带用户面（评审回执）：Auto 门只 throw 不落通告时，composer
    // 路径与后台 flushQueued 都表现为静默不动。通告/throw 收口到共享助手
    // （zhuowp 5780927743 第三条起 acceptPlan 的 post-accept-Auto 臂复用同一
    // 拒绝面），两个门检臂都必须经它先落系统通告再 throw（按 sid 路由,后台
    // flush 重试也标注正确会话）。
    assert.match(web, /function webAutoNoticeAndThrow\(sid\) \{[\s\S]{0,500}?runSyncOnSession\(sid, function \(\) \{[\s\S]{0,400}?addSystemItem\(bt\("webAutoSendBlocked"\)\);[\s\S]{0,200}?throw new Error\(bt\("webAutoSendBlocked"\)\);/,
      '姿态门拒绝必须经共享助手先 runSyncOnSession 落系统通告再 throw（按 sid 路由,后台 flush 重试也标注正确会话）');
    assert.match(web, /if \(modeState\.mode === "auto"\) \{\s*\n\s*webAutoNoticeAndThrow\(sid\);/,
      '当前档 Auto 门检必须走共享拒绝助手');
    // zhuowp 5780927743 第三条：acceptPlan 受理前还须校验将生效的执行模式
    // （pre_plan_mode 回退，含重启过的 Plan 会话的 Auto 缺省）——从 Auto 进入
    // 的 Plan 卡 mode === "plan" 门检放行、却以 Auto 执行，而审批卡在 Web 面
    // 无决策面。门经后端投影 post_accept_mode 拒绝，且只对 acceptPlan 开
    // （doSendFor/editLastTurn 的当前档语义不变）。
    assert.match(web, /if \(opts && opts\.requireExecutablePostAccept\) \{\s*\n\s*if \(modeState\.post_accept_mode === "auto"\) \{\s*\n\s*webAutoNoticeAndThrow\(sid\);\s*\n\s*\}/,
      'acceptPlan 必须校验 post_accept_mode（将恢复的执行模式）并走同一拒绝面');
    assert.match(web, /if \(modeState\.mode !== "plan" && modeState\.mode !== "yolo"\) \{\s*\n\s*webPostureUnknownAndThrow\(sid\);/,
      'web 姿态门必须白名单可执行档位：缺失/未知 mode 必须 fail-closed 为 posture-unknown（不得放行到服务端 Auto）');
    assert.match(web, /if \(modeState\.post_accept_mode !== "plan" && modeState\.post_accept_mode !== "yolo"\) \{\s*\n\s*webPostureUnknownAndThrow\(sid\);/,
      'post_accept_mode 缺失/未知同样必须 fail-closed 为 posture-unknown');
    assert.match(web, /async function acceptPlan\(itemId, planMarkdown, echo, planId\) \{[\s\S]{0,3200}?return await webAutoAdmissionGate\(sid, function \(\) \{\s*\n\s*return acceptPlanAdmitted\(sid, itemId, planMarkdown, echo, planId, admissionToken\);\s*\n\s*\}, \{ requireExecutablePostAccept: true \}\);[\s\S]{0,120}?\} finally \{\s*\n\s*releaseAdmission\(sid, admissionToken\);\s*\n\s*(?:\/\/[^\n]*\n\s*)*try \{\s*\n\s*flushQueued\(sid\);/,
      'acceptPlan 必须携带 requireExecutablePostAccept 进入姿态门,并在受理拥有者持有下过门（finally 释放 + 补排空;round-24 M1 起补排空重抛就地收容）');
    assert.match(web, /webAutoSendNoticeSids = new Map\(\)/,
      'Auto 拦截通告必须按 sid 去重（flushQueued 每 turn-end 重试,不去重会逐轮刷屏）');
    assert.match(web, /webAutoSendNoticeSids\.size > WEB_AUTO_SEND_NOTICE_CAP/,
      'Auto 拦截通告去重必须有界（512 最旧逐出,同 webApprovalNoticeIds 口径）');
    assert.match(web, /if \(p\.mode !== "auto"\) \{\s*webAutoSendNoticeSids\.delete\(String\(p\.session_id\)\);[\s\S]{0,900}?flushQueued\(String\(p\.session_id\)\);/,
      '会话离开 Auto（chat:mode_changed）必须清除该 sid 的拦截通告去重并冲队首（round-13：被拒队首在可发时立即重试；round-33 M1 起补排空重抛就地收容，窗口放宽到收容注释+try）');
    // ===== review P2（receipt-equals-effective，回执=生效状态）=====
    // 切换命令在引擎热同步失败上 reject 时，内存模式已生效——回执必须
    // 收敛到生效状态而非停在点击前的旧档；未解决的失败必须扣住编辑重发
    // （重发回合会按引擎从未确认的 live posture 执行）。
    const sharedBase = read('src', 'shared', 'bridge-shared-helpers.js');
    const tauriInteraction = read('src', 'platform', 'tauri', 'bridge', 'interaction.js');
    assert.match(sharedBase, /const modeSyncUnresolvedSids = new Set\(\);\s*\n\s*\/\/ Round-24 review L05-4a: attempt ids are a process-global monotonic[\s\S]{0,900}?let modeSyncAttemptSeq = 0;/,
      'attempt 序列必须是进程级全局单调（per-sid 计数器在 recreate-same-id 后重置,旧纪元完成可穿越栅栏,round-24 L05-4a；曾有的 per-sid attempt Map 只写不读=死状态,lint 波移除）');
    assert.match(sharedBase, /function beginModeSwitchAttempt\(\) \{\s*\n\s*\/\/ The returned seq id IS the attempt identity \(L05-4a\): the fence\s*\n\s*\/\/ comparisons run against modeSyncSettled, and the per-sid attempt map\s*\n\s*\/\/ this write used to feed was never read anywhere — removed \(sonarjs\s*\n\s*\/\/ no-unused-collection\), not disabled\.\s*\n\s*const next = \+\+modeSyncAttemptSeq;\s*\n\s*return next;/,
      'attempt 身份必须在命令派发前分配且取自全局序列（dispatch 序严格递增,晚到响应才有栅栏可比；死 Map 移除后 sid 参数一并去除）');
    assert.match(sharedBase, /async function handleModeSwitchFailure\(sid, error, failCopy, attempt, preMode, requestedMode\) \{[\s\S]{0,300}?if \(\(modeSyncSettled\.get\(sid\) \|\| 0\) > attempt\) return;\s*\n\s*modeSyncSettled\.set\(sid, attempt\);[\s\S]{0,800}?modeSyncUnresolvedSids\.add\(sid\);[\s\S]{0,300}?if \(!modeSyncUnresolvedArmedBy\.has\(sid\)\) modeSyncUnresolvedArmedBy\.set\(sid, attempt\);/,
      '失败恢复必须先按派发序栅栏挡陈旧拒绝，再在回读 await 前武装标记；武装者记录 first-writer-wins（第二次失败不得重盖 older 的武装者,否则拒绝臂会误释放 older 守卫）');
    assert.match(sharedBase, /function settleModeSwitchSuccess\(sid, attempt\) \{\s*\n\s*if \(\(modeSyncSettled\.get\(sid\) \|\| 0\) > attempt\) return false;\s*\n\s*modeSyncSettled\.set\(sid, attempt\);\s*\n\s*modeSyncUnresolvedSids\.delete\(sid\);\s*\n\s*modeSyncUnresolvedArmedBy\.delete\(sid\);\s*\n\s*return true;/,
      '成功结算必须按派发序栅栏并返回受理结果（陈旧成功不得撤销较新失败的恢复标记,调用方据此在投影前放弃效果）');
    assert.match(sharedBase, /\} catch \{[\s\S]{0,300}?addSystemItemFor\(sid, failCopy \+ error\);/,
      '回读也失败（会话已删/桥断）必须保持朴素失败文案——不得伪称已生效');
    assert.match(sharedBase, /const effectiveMode = currentMode && \(currentMode\.mode \|\| "auto"\);\s*\n\s*const rejectionProven = preMode != null && requestedMode != null &&\s*\n\s*requestedMode !== preMode && effectiveMode === preMode;\s*\n\s*if \(rejectionProven\) \{[\s\S]{0,400}?modeSyncUnresolvedSids\.delete\(sid\);\s*\n\s*modeSyncUnresolvedArmedBy\.delete\(sid\);\s*\n\s*\}\s*\n\s*addSystemItemFor\(sid, failCopy \+ error\);\s*\n\s*return;\s*\n\s*\}\s*\n\s*if \(effectiveMode === preMode\) \{/,
      'pre-write 拒绝判别（review P2+same-mode 对照）：仅当回读等于派发前模式且请求目标不同 ⇒ 命令在落地前被拒——朴素失败文案、不伪称已生效、仅解除本次武装的编辑守卫；same-mode/未钉目标的等值回读不得解除守卫（写可能已落地而发布失败）');
    assert.match(sharedBase, /if \(!settleModeSwitchSuccess\(sid, switchAttempt\)\) \{ notify\(\); return; \}[\s\S]{0,200}?applyAuthoritativeModeState\(sid, st, "plan"\);[\s\S]{0,300}?\} catch \(e\) \{ await handleModeSwitchFailure\(sid, e, bt\("switchModeFailed"\), switchAttempt, preSwitchMode, "plan"\); \}/,
      '共享 setPlanModeNext 成功臂必须先取结算受理门再投影/落注记（陈旧成功零效果）,失败臂携带派发前模式供拒绝判别');
    for (const [laneName, laneSource] of [
      ['tauri', tauriInteraction],
      ['web', web],
    ]) {
      assert.match(laneSource, /if \(outcome && outcome\.ask_error\) \{\s*\n\s*addSystemItemFor\(sid, bt\("modeAskPersistFailed"\) \+ outcome\.ask_error\);\s*\n\s*\}/,
        `${laneName} setSessionMode 必须把 ask 半边作为未保存注记（ask_error 进 outcome 而非 Err 回执）`);
      // 回放后 exitPlanToYolo 的机器随 main 的 shared 收编进共享基座
      // （lane 只留壳），lane 侧直接计数降一档；共享侧由下方 exitPlan 钉锁定。
      const beginHits = (laneSource.match(/\.beginModeSwitchAttempt\(/g) || []).length;
      assert.ok(beginHits >= 3, `${laneName} 每个切换面都必须在派发前取 attempt 身份（实得 ${beginHits} 处）`);
      const settleHits = (laneSource.match(/\.settleModeSwitchSuccess\(/g) || []).length;
      assert.ok(settleHits >= 3, `${laneName} 每个切换面成功都必须按桩结算（实得 ${settleHits} 处）`);
      const fenceHits = (laneSource.match(/\.handleModeSwitchFailure\(/g) || []).length;
      assert.ok(fenceHits >= 3, `${laneName} 每个切换面失败都必须按桩栅栏收敛（实得 ${fenceHits} 处）`);
      assert.match(laneSource, /editResendSyncBlocked\(sid\)\) \{[\s\S]{0,200}?addSystemItemFor\(sid, bt\("editResendSyncPending"\)\);[\s\S]{0,100}?notify\(\);\s*\n\s*return;/,
        `${laneName} editLastTurn 必须在未解决同步失败上拒收编辑重发（可重试文案）`);
      const preModeHits = (laneSource.match(/= state\.modeState && state\.modeState\.mode;/g) || []).length;
      assert.ok(preModeHits >= 3, `${laneName} 每个切换面都必须在派发前捕获会话权威模式（pre-write 拒绝判别,实得 ${preModeHits} 处）`);
      const acceptGateHits = (laneSource.match(/settleModeSwitchSuccess\((?:sid|meta\.id), (?:switchAttempt|laneAttempt)\)\) \{/g) || []).length;
      assert.ok(acceptGateHits >= 3, `${laneName} 成功臂必须以结算受理门包裹投影/注记/卡片动作（陈旧成功零效果,实得 ${acceptGateHits} 处）`);
      const preModeFenceHits = (laneSource.match(/handleModeSwitchFailure\((?:meta\.id, laneModeError, bt\("switchModeFailed"\), laneAttempt, lanePreMode, laneDefault|sid, e, bt\("(?:switchModeFailed|exitPlanFailed)"\), switchAttempt, preSwitchMode, (?:mode|"auto"|"yolo"))/g) || []).length;
      assert.ok(preModeFenceHits >= 3, `${laneName} 失败臂必须把派发前模式和请求目标传给拒绝判别（实得 ${preModeFenceHits} 处）`);
    }
    assert.match(web, /\} catch \(laneModeError\) \{[\s\S]{0,400}?await pinvouSharedweb\(\)\.handleModeSwitchFailure\(meta\.id, laneModeError, bt\("switchModeFailed"\), laneAttempt, lanePreMode, laneDefault\);/,
      'web lane-default 物化的切换失败臂同样必须收敛并携带派发前模式与请求目标');
    assert.match(sharedBase, /async function exitPlanToYolo\(targetSessionId, options\) \{[\s\S]{0,900}?const switchAttempt = beginModeSwitchAttempt\(\);[\s\S]{0,700}?if \(!settleModeSwitchSuccess\(sid, switchAttempt\)\) \{ notify\(\); return; \}[\s\S]{0,400}?await handleModeSwitchFailure\(sid, e, bt\("exitPlanFailed"\), switchAttempt, preSwitchMode, "yolo"\); \}/,
      '共享 exitPlanToYolo（main 收编位置）必须携带完整派发序栅栏+结算受理门+pre-write 拒绝判别机器（attempt 分配不再收 sid——死 Map 移除）');
    assert.match(web, /lane 只保留转发壳[\s\S]{0,200}?async function discardPlan\(itemId, planId\) \{ return pinvouSharedweb\(\)\.discardPlan/,
      'web lane 对 discardPlan/exitPlanToYolo 只保留转发壳（实现统一在共享基座）');
    assert.match(tauriInteraction, /lane 只保留转发壳[\s\S]{0,200}?async function discardPlan\(itemId, planId\) \{ return pinvouSharedtauriInteraction\(\)\.discardPlan/,
      'tauri lane 对 discardPlan/exitPlanToYolo 只保留转发壳（实现统一在共享基座）');
    const syncEffHits = (web.match(/modeSyncFailedEffective:/g) || []).length;
    assert.ok(syncEffHits >= 3, `modeSyncFailedEffective 文案必须三语齐备（实得 ${syncEffHits} 处）`);
    const askHits = (web.match(/modeAskPersistFailed:/g) || []).length;
    assert.ok(askHits >= 3, `modeAskPersistFailed 文案必须三语齐备（实得 ${askHits} 处）`);
    const resendHits = (web.match(/editResendSyncPending:/g) || []).length;
    assert.ok(resendHits >= 3, `editResendSyncPending 文案必须三语齐备（实得 ${resendHits} 处）`);
    // codex 道：切换 reject 必须先回读权威状态并按 preMode/requested/readback
    // 三臂判别（评审 item 3，接主车道 handleModeSwitchFailure 契约）——
    // get_mode_state 对缺失会话永不 Err，「失败 + 回读成功」证明不了已生效；
    // 仅回读离开切换前档位（effective 臂）给「已生效但同步失败」注记，
    // 写前拒绝/歧义/无锚点走普通失败回执；回读也失败才落素错误面。
    // 尾部间隙容纳注记后的渲染 tick 提升（round-16 评审）；round-32：注记锚
    // 随 durabilityNotice 旗更新（须在水合冲洗后存活）；齿在顺序——判别先于
    // 注记、素错误面兜底。真值表与臂细目在 mode_switch_receipt.test.mjs。
    const codexSource = read('src', 'features', 'codex', 'CodexAcpView.jsx');
    // round-19：判别体移入独立闭包（外层函数已抵复杂度门），钉窗放宽，
    // 臂序/注记/兜底文本与齿序不变。
    assert.match(codexSource, /\} catch \(err\) \{[\s\S]{0,2600}?const verdict = classifySwitchFailure\(preMode, target, refreshed \? refreshed\.modeReadback : null\);[\s\S]{0,400}?codexCopy\.modeSyncFailedEffective \+ err, \{ durabilityNotice: true \}\);[\s\S]{0,900}?\} catch \{ showError\(err\); \}/,
      'codex 道切换失败必须先回读并经 classifySwitchFailure 三臂判别：判别消费权威读回 modeReadback（真实物化会话的读取值）而非显示兜底 mode——显示兜底/缺失会话 resolved 默认替换读回会让被拒写入挣得持久「已生效」回执（zhuowp 04:06Z P2 第三项）；仅 effective 臂给「已生效但同步失败」注记；判别臂走普通失败回执；回读也失败才落素错误面（评审 item 3）');
    assert.match(codexSource, /codexCopy\.modeAskPersistFailed \+ switchOutcome\.ask_error/,
      'codex 道必须把 ask 半边作为未保存注记');
    // ===== 可执行栅栏（review P2 时序三态，评审点名的执行级复现口径）=====
    // (a) pending 读：失败恢复必须在 await 前武装（守卫立即生效）；
    // (b) rejected 读：标记保留（失败读从不证明同步已修复）；
    // (c) 迟到完成：较新的成功切换解除守卫后，恢复 A 的迟到读回不得
    //     重新封锁（尝试栅栏）。
    {
      const sharedRoot = {};
      vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js'), {
        window: sharedRoot, globalThis: sharedRoot, setTimeout, clearTimeout,
      }, { filename: 'shared-helpers-harness.js' });
      const notes = [];
      let modeReadGate = () => Promise.resolve({ mode: 'yolo' });
      const deps = {
        state: { activeSessionId: 's1', chatItems: [] },
        invoke: cmd => (cmd === 'get_mode_state' ? modeReadGate() : Promise.resolve({})),
        notify: () => {}, bt: key => key,
        addSystemItem: text => notes.push(text), addSystemItemFor: (sid, text) => notes.push(text),
        setDraftMode: async () => {}, applyAuthoritativeModeState: () => {},
        runSyncOnSession: (sid, fn) => fn(), runOnSession: (sid, fn) => fn(),
        patchItemById: () => {}, patchItemByIdFor: () => {}, addChatItem: () => {},
      };
      const shared = sharedRoot.PinvouBridgeShared.create('tauriInteraction', deps);
      const attemptOf = () => shared.beginModeSwitchAttempt('s1');
      // (a) pending 读：catch 即武装，读回挂起期间守卫已生效。
      let releaseRead;
      modeReadGate = () => new Promise(resolve => { releaseRead = resolve; });
      let attempt = attemptOf();
      const pendingRecovery = shared.handleModeSwitchFailure('s1', new Error('sync boom'), 'switchModeFailed: ', attempt);
      assert.equal(shared.editResendSyncBlocked('s1'), true,
        '读回 pending 期间编辑守卫必须已武装（armed-before-await）');
      releaseRead({ mode: 'yolo' });
      await pendingRecovery;
      assert.equal(shared.editResendSyncBlocked('s1'), true,
        '读回完成后未解决标记保持（成功切换才解除）');
      assert.ok(notes.at(-1).includes('modeSyncFailedEffective'),
        '读回成功落「已生效但引擎同步失败」收敛文案');
      // (b) rejected 读：标记保留 + 朴素失败文案（不伪称已生效）。
      attempt = attemptOf();
      modeReadGate = () => Promise.reject(new Error('bridge down'));
      await shared.handleModeSwitchFailure('s1', new Error('sync boom'), 'switchModeFailed: ', attempt);
      assert.equal(shared.editResendSyncBlocked('s1'), true,
        '读回被拒必须保留标记（失败读从不证明同步已修复）');
      assert.ok(notes.at(-1).includes('switchModeFailed: '),
        '读回被拒保持朴素失败文案');
      // (c) 迟到读回：恢复 A 读回挂起期间，较新的成功切换 B（派发序更新）
      // 解除守卫；A 的迟到读回被派发序栅栏挡下（不加标记、不落收敛文案）。
      let staleRelease;
      modeReadGate = () => new Promise(resolve => { staleRelease = resolve; });
      attempt = attemptOf();
      const staleRecovery = shared.handleModeSwitchFailure('s1', new Error('sync boom'), 'switchModeFailed: ', attempt);
      assert.equal(shared.editResendSyncBlocked('s1'), true, '恢复 A 武装');
      shared.settleModeSwitchSuccess('s1', attemptOf());
      assert.equal(shared.editResendSyncBlocked('s1'), false, '较新的成功切换解除守卫');
      staleRelease({ mode: 'plan' });
      await staleRecovery;
      assert.equal(shared.editResendSyncBlocked('s1'), false,
        '迟到的读回完成不得重新封锁已修复的会话（派发序栅栏）');
      assert.ok(!notes.at(-1).includes('modeSyncFailedEffective'),
        '迟到完成不得再落「已生效」文案（较新结算的回执为准）');
      // (d) 晚到的命令拒绝（review P2 第四态）：切换 A 派发后其拒绝响应
      // 一直挂着，较新的成功切换 B 已解除守卫；A 的拒绝此刻才到达
      // （catch 运行）——按派发序栅栏必须整体丢弃（不重新武装、不落文案）。
      const staleAttempt = attemptOf(); // A 的派发序（响应仍挂着）
      shared.settleModeSwitchSuccess('s1', attemptOf()); // B 派发并成功，解除守卫
      assert.equal(shared.editResendSyncBlocked('s1'), false, 'B 修复后守卫解除（对照态）');
      const notesBeforeLate = notes.length;
      await shared.handleModeSwitchFailure('s1', new Error('late sync boom'), 'switchModeFailed: ', staleAttempt);
      assert.equal(shared.editResendSyncBlocked('s1'), false,
        '晚到的命令拒绝不得重新武装已修复的会话（派发序栅栏）');
      assert.equal(notes.length, notesBeforeLate,
        '晚到的拒绝不落任何文案（较新结算的回执为准）');
      // (e) 结算受理门（review P2 成功侧排序）：陈旧成功 settlement 返回
      // false——调用方在投影/注记/卡片提交前据此放弃全部效果；最新 attempt
      // 返回 true 正常受理。
      assert.equal(shared.settleModeSwitchSuccess('s1', staleAttempt), false,
        '晚到成功结算必须被受理门拒绝（调用方在投影前放弃效果）');
      assert.equal(shared.settleModeSwitchSuccess('s1', attemptOf()), true,
        '最新派发的成功结算正常受理');
      // (f) pre-write 拒绝判别（review P2 第四态对照）：先制造一笔真实
      // 生效-未同步失败（读回模式 ≠ 派发前模式）武装守卫；随后一笔较新的
      // pre-write 拒绝（读回模式 == 派发前模式）只解除**自己武装**的守卫,
      // 不得释放 older 失败的真实守卫。
      modeReadGate = () => Promise.resolve({ mode: 'yolo' });
      const realUnsyncAttempt = attemptOf();
      await shared.handleModeSwitchFailure('s1', new Error('real unsync'), 'switchModeFailed: ', realUnsyncAttempt, 'plan');
      assert.equal(shared.editResendSyncBlocked('s1'), true,
        '生效-未同步（读回≠派发前）必须武装编辑守卫');
      assert.ok(notes.at(-1).includes('modeSyncFailedEffective'),
        '生效-未同步落「已生效但引擎同步失败」收敛文案');
      modeReadGate = () => Promise.resolve({ mode: 'plan' });
      await shared.handleModeSwitchFailure('s1', new Error('pre-write boom'), 'switchModeFailed: ', attemptOf(), 'plan', 'yolo');
      assert.equal(shared.editResendSyncBlocked('s1'), true,
        'pre-write 拒绝（读回==派发前且请求目标不同）只解除自己的守卫,older 失败的真实守卫保留');
      assert.ok(notes.at(-1).includes('switchModeFailed: ') && !notes.at(-1).includes('modeSyncFailedEffective'),
        'pre-write 拒绝落朴素失败文案（不伪称已生效）');
      // (g) 孤立 pre-write 拒绝：无 prior 失败时,守卫在读回证明未落地后
      // 完全解除（不再无谓阻塞编辑/重发）。
      modeReadGate = () => Promise.resolve({ mode: 'auto' });
      await shared.handleModeSwitchFailure('s3', new Error('pre-write boom'), 'switchModeFailed: ', shared.beginModeSwitchAttempt('s3'), 'auto', 'yolo');
      assert.equal(shared.editResendSyncBlocked('s3'), false,
        '孤立 pre-write 拒绝在读回证明未落地后解除守卫（不无谓阻塞编辑/重发）');
      // (h) same-mode 写后发布失败对照（review P2）：命令的 store 写无条件
      // 且先于可失败的 publish,请求目标 == 派发前模式时等值回读不再证明
      // 未落地——写可能已落地而发布失败 ⇒ 守卫必须保留（朴素文案,不伪称
      // 已生效,编辑/重发保持封锁直到下一次成功切换重新发布）；未钉请求
      // 目标的调用面同样保守保留。
      modeReadGate = () => Promise.resolve({ mode: 'plan' });
      await shared.handleModeSwitchFailure('s4', new Error('same-mode publish boom'), 'switchModeFailed: ', shared.beginModeSwitchAttempt('s4'), 'plan', 'plan');

      // (i) recreate-same-id fence monotonicity (round-24 review L05-4a):
      // deleting the session sweeps the fence maps; a recreated same-id
      // session (archive import preserves ids) must NOT restart attempt ids
      // from 1 — with a per-sid counter an old instance's in-flight
      // completion carrying the same small id would be accepted by the
      // recreated fence (`> attempt` accepts equal). The process-global
      // sequence keeps every id unique across epochs.
      const prePurgeAttempt = shared.beginModeSwitchAttempt('s9');
      shared.purgeModeSyncStateForSession('s9');
      const postPurgeAttempt = shared.beginModeSwitchAttempt('s9');
      assert.ok(postPurgeAttempt > prePurgeAttempt,
        'recreated same-id session must allocate a strictly newer attempt id (global monotonic fence, round-24 L05-4a)');
      // The recreated switch settles, THEN the pre-purge epoch's in-flight
      // completion lands: with a per-sid counter the two ids can be EQUAL
      // (`> attempt` accepts equal), the stale effects overwrite the newer
      // receipt. The global sequence keeps the epochs comparable.
      assert.equal(shared.settleModeSwitchSuccess('s9', postPurgeAttempt), true,
        'the recreated epoch settles normally');
      assert.equal(shared.settleModeSwitchSuccess('s9', prePurgeAttempt), false,
        'the pre-purge epoch completion must be rejected after the recreated epoch settled');
      assert.equal(shared.editResendSyncBlocked('s4'), true,
        'same-mode 等值回读（写已落地但发布失败）必须保留守卫——不得当作 pre-write 拒绝解除');
      assert.ok(notes.at(-1).includes('switchModeFailed: ') && !notes.at(-1).includes('modeSyncFailedEffective'),
        'same-mode 歧义态落朴素失败文案（无法声称已生效）');
      modeReadGate = () => Promise.resolve({ mode: 'auto' });
      await shared.handleModeSwitchFailure('s5', new Error('unpinned boom'), 'switchModeFailed: ', shared.beginModeSwitchAttempt('s5'), 'auto');
      assert.equal(shared.editResendSyncBlocked('s5'), true,
        '未钉请求目标的切换面在等值回读上同样保守保留守卫');
    }
    // (i) 跨实例栅栏（review P2, shared coordinator）：桌面 lane 的会话物化
    // 走 tauriSessions 工厂实例,芯片切换与编辑重发走 tauriInteraction 实例
    // ——两套 create() 闭包若各持 Maps,派发序栅栏对跨面切换全盲（两实例
    // attempt 各自从 1 起算,迟到物化结算照常通过并覆盖用户较新的芯片切
    // 换；物化失败武装的守卫也只存在于 sessions 实例,interaction 的
    // editResendSyncBlocked 读不到）。栅栏状态因此在模块级单例共享。
    {
      const sharedRoot2 = {};
      vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js'), {
        window: sharedRoot2, globalThis: sharedRoot2, setTimeout, clearTimeout,
      }, { filename: 'shared-helpers-harness-2.js' });
      const depsFor = (theme) => ({
        state: { activeSessionId: 'm1', chatItems: [] },
        invoke: cmd => (cmd === 'get_mode_state' ? modeReadGate2() : Promise.resolve({})),
        notify: () => {}, bt: key => key,
        addSystemItem: text => notes2.push(text), addSystemItemFor: (sid, text) => notes2.push(text),
        setDraftMode: async () => {}, applyAuthoritativeModeState: () => {},
        runSyncOnSession: (sid, fn) => fn(), runOnSession: (sid, fn) => fn(),
        patchItemById: () => {}, patchItemByIdFor: () => {}, addChatItem: () => {},
        theme,
      });
      const notes2 = [];
      let modeReadGate2 = () => Promise.resolve({ mode: 'plan' });
      const inter = sharedRoot2.PinvouBridgeShared.create('tauriInteraction', depsFor('tauriInteraction'));
      const sess = sharedRoot2.PinvouBridgeShared.create('tauriSessions', depsFor('tauriSessions'));
      // 场景一：物化切换（sessions 实例派发,attempt=1）在飞；用户对已激活
      // 会话完成较新的芯片切换（interaction 实例派发并结算,attempt=2）。
      // 迟到的物化结算必须被跨实例栅栏拒绝（调用方据此放弃投影）。
      const stagedAttempt = sess.beginModeSwitchAttempt('m1');
      const chipAttempt = inter.beginModeSwitchAttempt('m1');
      assert.equal(chipAttempt, stagedAttempt + 1,
        '跨实例派发必须共享同一递增序列（栅栏可比）');
      assert.equal(inter.settleModeSwitchSuccess('m1', chipAttempt), true,
        '较新的芯片切换先完成并正常受理');
      assert.equal(sess.settleModeSwitchSuccess('m1', stagedAttempt), false,
        '迟到的物化结算不得通过（较新的芯片切换已接管该会话）');
      // 场景二：物化切换失败（sessions 实例恢复,回读=生效-未同步）武装
      // 守卫；interaction 实例的 editResendSyncBlocked 必须看到同一守卫。
      modeReadGate2 = () => Promise.resolve({ mode: 'yolo' });
      const failAttempt = sess.beginModeSwitchAttempt('m2');
      await sess.handleModeSwitchFailure('m2', new Error('staged sync boom'), 'switchModeFailed: ', failAttempt, 'plan', 'yolo');
      assert.equal(inter.editResendSyncBlocked('m2'), true,
        'sessions 面武装的守卫对 interaction 面的编辑重发同样生效');
      // 跨实例的成功切换解除守卫（同一次成功重新发布）。
      assert.equal(inter.settleModeSwitchSuccess('m2', inter.beginModeSwitchAttempt('m2')), true);
      assert.equal(inter.editResendSyncBlocked('m2'), false,
        '跨实例成功切换解除守卫（一次成功发布即收敛）');
      // purge=真实删除契约（review P2）：purge 清全部栅栏态；驱逐路径
      // （宿主钩子 reason==="evict"）不得调用 purge——守卫必须存活。
      const failAttempt3 = sess.beginModeSwitchAttempt('m3');
      modeReadGate2 = () => Promise.resolve({ mode: 'yolo' });
      await sess.handleModeSwitchFailure('m3', new Error('boom3'), 'switchModeFailed: ', failAttempt3, 'plan', 'yolo');
      assert.equal(inter.editResendSyncBlocked('m3'), true, 'm3 守卫已武装');
      inter.purgeModeSyncStateForSession('m3');
      assert.equal(inter.editResendSyncBlocked('m3'), false,
        'purge（真实删除）清栅栏态——这是它存在的唯一契约');
      // 宿主钩子必须以 reason==="delete" 门控 purge：驱逐是容量回收（引擎
      // 仍活着,重开只重载消息,没有成功发布来修复同步）,守卫必须存活。
      const tauriMain = read('src', 'platform', 'tauri', 'bridge.js');
      assert.match(tauriMain, /interactionFeature\.purgeModeSyncStateForSession && reason === "delete"\)/,
        '宿主 purgeSessionBuffer 钩子必须在真实删除时才清 mode-sync 栅栏态（驱逐保留守卫）');
    }
    // 新加入的 Web 客户端补看在途审批：chat:approval_required 不重放,新标签页/
    // 新光标加入必须经会话历史首次加载补读一次 get_pending_approvals；
    // 列表非空 ⇒ 有 turn 在等审批,用 markRemoteTurn 复原 busy 面让停止键
    // 渲染（不伪造审批卡）；按 sid 在途标记防并发重复读。
    assert.match(web, /invoke\("get_pending_approvals", \{ sessionId: sid \}\)/,
      'Web 桥必须在会话历史首次加载时补读在途审批（get_pending_approvals,桌面切换会话同款）');
    assert.match(web, /markRemoteTurn\(sid, getBuffer\(sid\), false, "web_pending_approvals_replay"\)/,
      '在途审批补读列表非空时必须用 markRemoteTurn 复原 busy/remoteTurnActive 面（停止键可见,不伪造审批卡）');
    assert.match(web, /const webPendingApprovalsInFlight = Object\.create\(null\);/,
      '在途审批补读必须按 sid 在途标记防重叠加载并发重复读');
    assert.match(web, /buf\.loadedFromDisk = true;[\s\S]{0,160}webReplayPendingApprovals\(sid\);/,
      '后台会话历史首次落客户端后必须触发在途审批补读');
    assert.match(web, /scheduleShellPoll\(id, true\);[\s\S]{0,300}webReplayPendingApprovals\(id\);/,
      '会话切换全量加载（含 live 合并分支）后必须触发在途审批补读');
    // 重放终态栅栏（评审 5768948485 P2）：补读快照 promise 晚于该会话的
    // turn 终态解决时，迟到回程会把等待通告/busy 面插回已结束的会话且
    // 可能没有后续终态清除——快照发出前取终态序号,回程序号已推进即整批
    // 作废（桌面 sessions.js approvalReplayTerminalSeq 同形先例）;受理的
    // chat:done 必须推进序号;序号有界且不逐出在途快照的 sid（在途窗口
    // 内被逐出后以捕获值重臂会让撕裂快照重新过栅栏）。运行时回归在
    // session_nav_race_web.test.mjs（整桥 VM harness）。
    assert.match(web, /const webApprovalReplayTerminalSeq = new Map\(\);/,
      'Web 补读重放必须有按会话的终态栅栏序号表');
    assert.match(web, /const terminalFence = webApprovalReplayTerminalFence\(sid\);/,
      '补读快照必须在发出前取样终态栅栏序号');
    assert.match(web, /webApprovalReplayTerminalFence\(sid\) !== terminalFence\) return;/,
      '快照在途期间发生 turn 终态时整批迟到快照必须作废（不落通告、不拉 busy）');
    assert.match(web, /listen\("chat:done", function \(e\) \{[\s\S]{0,1200}?bumpWebApprovalReplayTerminalSeq\(sid\);/,
      '受理的 chat:done 必须推进该会话的重放终态栅栏序号');
    assert.match(web, /webApprovalReplayTerminalSeq\.size > WEB_APPROVAL_REPLAY_SEQ_CAP/,
      '重放终态栅栏序号表必须有界（512 最旧逐出,同 webApprovalNoticeIds 口径）');
    assert.match(web, /if \(webPendingApprovalsInFlight\[candidate\]\) continue;/,
      '栅栏序号逐出必须跳过在途快照的 sid（在途窗口内重臂会让撕裂快照重新过栅栏）');
    // web 物化必须应用全部三档 lane 默认（与桌面 sessions.js 未绑定 plain
    // 分支逐字镜像）：tri-mode 对账之前只应用 plan,显式的 yolo/auto work
    // 默认被静默丢弃。
    assert.match(web, /if \(\["plan", "yolo", "auto"\]\.includes\(laneDefault\)\) \{[\s\S]{0,500}?set_plan_mode_next[\s\S]{0,200}?set_session_mode[\s\S]{0,200}?mode: laneDefault/,
      'web 物化必须应用全部三档 lane 默认（plan→set_plan_mode_next,yolo/auto→set_session_mode）');
    // 普通聊天车道首轮不得再经 create_and_chat 快车道绕过姿态门：后端把
    // 未绑定 plain session 解析成 Auto,快车道让首轮无门禁跑 Auto 且草稿期
    // lane 默认来不及应用——已改为先物化再走 doSendFor 受门发送。负面锚定
    // 分发门槛；剩余的命令文本出现在 runFirstTurnSubmission 的不可达旧切片
    // （voice_operation_lifecycle 按源码切片钉住,摘除归其所有者）,已无活
    // 调用方（aux 车道走 web_access_chat,从不使用该命令）。
    assert.doesNotMatch(web, /canInvoke\("web_access_create_session_and_chat"\)/,
      'sendMessage 的 create_and_chat 快车道分发必须摘除（首轮统一先物化再受门发送）');
    assert.match(web, /const materialized = await ensureSession\(draftOwner\);/,
      'web 草稿首轮必须先经 ensureSession 物化（应用 lane 默认）再走 doSendFor 受门发送');

    const sessionsBridge = read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
    assert.match(sessionsBridge, /const terminalFence = approvalTerminalSeq\(sid\)/,
      '审批重放必须在快照发出前捕获终态代栅栏');
    assert.match(sessionsBridge, /approvalTerminalSeq\(sid\) !== terminalFence\) return;/,
      '终态代已推进时整批快照必须作废（终态后回程不得插回已消亡的审批）');
    // reviewer P3：在途重放快照钉住其窗口内的墓碑（512 淘汰不得挤掉活证据）。
    // 时序：快照发出（计数 +1）→ 快照在途窗口内另一表面落定同 id 审批、
    // absent 卡落空留下墓碑（被 pin）→ 足够多无关决议冲刷 512 上限 → 旧
    // 快照回程仍能凭墓碑拦住活卡插回（absent 卡 + 未终态 target turn 下
    // 终态代栅栏管不到这个窗口）。窗口关闭（最后一个在途回程）按 sid 释放。
    assert.match(sessionsBridge, /state\.approvalReplayInFlight\.set\(flightKey, \(state\.approvalReplayInFlight\.get\(flightKey\) \|\| 0\) \+ 1\);/,
      '重放快照发出前必须登记在途窗口计数（墓碑 pin 的依据）');
    assert.match(sessionsBridge, /\} finally \{[\s\S]{0,300}?releaseApprovalReplayPins\(sid\);/,
      '重放回程（含读取失败）必须在 finally 关闭在途窗口并释放 pin');
    assert.match(sessionsBridge, /releaseApprovalReplayPins\(sid\);[\s\S]{0,120}?reclaimApprovalReplayTombstones\(\);/,
      '窗口关闭释放 pin 后必须在同一 finally 回收超限墓碑（map 回到 512 上界）');
    const chatEvents = read('src', 'platform', 'tauri', 'bridge', 'chat-events.js');
    const sharedTrackerSource = read('src', 'shared', 'bridge-shared-helpers.js');
    assert.match(chatEvents, /function approvalTombstoneTracker\(\) \{\s*\n\s*return window\.PinvouBridgeShared\.createStateApprovalTombstoneTracker\(state\);/,
      'desktop chat-events 必须消费共享审批 tombstone tracker（与 web 同一实现，防漂移）');
    assert.match(sessionsBridge, /function approvalTombstoneTracker\(\) \{\s*\n\s*return window\.PinvouBridgeShared\.createStateApprovalTombstoneTracker\(state\);/,
      'desktop sessions 必须消费共享审批 tombstone tracker');
    assert.match(sharedTrackerSource, /if \(isInFlight\(String\(sid\)\) && pinned\) pinned\.add\(key\);/,
      '共享 tracker：在途快照窗口内落下的墓碑必须被 pin（淘汰不得丢弃活证据）');
    assert.match(sharedTrackerSource, /if \(!map\.has\(key\) && map\.size >= cap\) \{[\s\S]{0,400}?if \(pinned\.has\(oldest\)\) continue;/,
      '共享 tracker：512 硬上界逐条淘汰必须跳过被在途快照钉住的墓碑（全钉时也硬截断）');
    assert.match(sessionsBridge, /function releaseApprovalReplayPins\(sid\) \{\s*\n\s*approvalTombstoneTracker\(\)\.releasePins\(sid\);/,
      'desktop 关窗释放 pin 必须走共享 tracker');
    assert.match(sessionsBridge, /function reclaimApprovalReplayTombstones\(\) \{\s*\n\s*approvalTombstoneTracker\(\)\.trim\(\);/,
      'desktop 关窗 trim 必须走共享 tracker');
    // round-10 收紧：此前只断言标识符出现（purge 助手自身也含该标识符，
    // 删掉 bump 语句依旧全绿）——现钉到确切的 bump 语句（与 codex 车道的
    // 精确钉同款）。
    assert.match(chatEvents, /const approvalSeqMap = state\.approvalReplayTerminalSeq;\s*\n\s*approvalSeqMap\.set\(String\(sid\), \(approvalSeqMap\.get\(String\(sid\)\) \|\| 0\) \+ 1\);/,
      'chat:done 终态清扫必须推进审批重放代栅栏（sessions.js 消费）');
    // 评审 5764675531：缓冲回收不得在回放窗口开启时重置终态代栅栏——窗口在途
    // 时暂缓删除（pending 标记），关窗 finally 落地；无窗口时照旧直删。
    assert.match(chatEvents, /function purgeApprovalReplayTerminalSeq\(sid\) \{[\s\S]{0,500}?approvalReplayInFlight[\s\S]{0,300}?approvalReplayTerminalSeqPurgePending[\s\S]{0,300}?return;/,
      '缓冲回收必须在回放窗口在途时暂缓删除终态代条目（迟到快照不得借缺省 0==0 插回活卡）');
    assert.match(sessionsBridge, /reclaimApprovalReplayTombstones\(\);[\s\S]{0,900}?approvalReplayTerminalSeqPurgePending[\s\S]{0,400}?approvalReplayTerminalSeq\.delete\(flightKey\);/,
      '关窗 finally 必须落地暂缓的终态代条目删除（窗口已关，条目可安全随缓冲死亡）');
    // 512 帽逐出同口径（评审 5812242993）：帽内逐出若不跳过在途快照的 sid，
    // 在途窗口内被逐出后重开会话把代数重臂回 0，撕裂快照凭 0==0 复活已决
    // 卡——与 web 车道 bumpWebApprovalReplayTerminalSeq 的在途跳过对齐。
    assert.match(chatEvents, /if \(approvalSeqMap\.size > 512\) \{\s*\n\s*for \(const candidate of approvalSeqMap\.keys\(\)\) \{\s*\n\s*if \(state\.approvalReplayInFlight &&\s*\n\s*\(state\.approvalReplayInFlight\.get\(candidate\) \|\| 0\) > 0\) continue;/,
      '终态代帽逐出必须跳过在途回放窗口的 sid（与 web 车道同口径,撕裂快照不得借重臂 0 复活）');
    // native 车道同款栅栏（评审 P3 残留）：bump 在 codex chat:done 终态清扫处，
    // 消费在共享重放 helper replayNativePendingApprovals（评审 item 4 起：
    // loadSession 还原块与 decide 失败对账共用同一 helper，终态代栅栏随之
    // 收敛到 helper 内——sessionLoadRequestRef 只守会话切换，守不住同会话
    // 的 turn 终态）。
    const nativeLaneSrc = read('src', 'features', 'codex', 'code-native-lane.js');
    assert.match(nativeLaneSrc, /lane\.approvalReplayTerminalSeq = \(lane\.approvalReplayTerminalSeq \|\| 0\) \+ 1;/,
      'codex 车道 chat:done 终态清扫必须推进审批重放代栅栏（CodexAcpView 消费）');
    assert.match(nativeLaneSrc, /export async function replayNativePendingApprovals\(\{ lane, sessionId, fetchPendingApprovals, isStale \}\)/,
      'codex 车道重放必须收敛到共享 helper（还原与对账单一实现，防漂移成两份）');
    assert.match(nativeLaneSrc, /const terminalFence = lane\.approvalReplayTerminalSeq \|\| 0;/,
      'codex 车道重放必须在快照发出前捕获终态代栅栏（helper 内）');
    // round-10 补钉：decideNativeApproval 的同步防重入闩（submitting 置位于
    // await 之前 + finally 释放）与 resolved 拒入此前零测试——删掉守卫全套
    // 保持绿（同一提交帧双击会派发两条 decide_approval；终态卡重入会派发
    // 一条后端必拒的冗余决策）。尾部间隙容纳提交置位后的视觉 tick 提升
    // （round-32：per-card submitting 视觉半边不依赖 memo 比较器偶然）。
    assert.match(codexView, /if \(card\) \{[\s\S]{0,2200}?if \(card\.submitting \|\| card\.resolved\) return;[\s\S]{0,160}?card\.submitting = true;[\s\S]{0,280}?\}/,
      'decideNativeApproval 必须在 await 前同步拒绝在途与已终态卡（同帧双击/已决重入）');
    assert.match(codexView, /\} finally \{\s*\n\s*if \(card\) card\.submitting = false;/,
      'decideNativeApproval 失败臂必须在 finally 释放闩（卡保持可重试）');
    // native 车道墓碑 512 帽此前同样无钉（主车道墓碑有 512 行为回归）。
    assert.match(nativeLaneSrc, /if \(lane\.approvalTombstones\.size > 512\) \{[\s\S]{0,200}?lane\.approvalTombstones\.delete\(oldest\);/,
      'native 车道墓碑必须有界（512 最旧逐出，与主车道同口径）');
    assert.match(nativeLaneSrc, /\(lane\.approvalReplayTerminalSeq \|\| 0\) !== terminalFence\) return false;/,
      'codex 车道终态代已推进时整批快照必须作废（迟到的登记表不得插回活卡）');
    // 评审 item 4：还原与对账必须共用同一 helper（实现漂移成两份会让
    // decide 失败对账各自演化）；CodexAcpView 两个消费面 + 主车道孪生。
    const loadSessionSlice = codexView.slice(
      codexView.indexOf('async function loadSession'),
      codexView.indexOf('// After merging a snapshot'),
    );
    assert.ok(loadSessionSlice.includes('async function loadSession'), '切片必须命中 loadSession');
    assert.match(loadSessionSlice, /await replayNativePendingApprovals\(\{\s*\n\s*lane,\s*\n\s*sessionId: id,\s*\n\s*fetchPendingApprovals: target => invoke\('get_pending_approvals', \{ sessionId: target \}\),[\s\S]{0,300}?isStale: \(\) => sessionLoadRequestRef\.current !== requestId,/,
      'loadSession 还原块必须走共享重放 helper（自带终态代栅栏 + 幂等去重，load 请求序号守卫经 isStale 注入）');
    const decideSlice = codexView.slice(
      codexView.indexOf('async function decideNativeApproval'),
      codexView.indexOf('function markNativeApprovalResolved'),
    );
    assert.ok(decideSlice.includes('async function decideNativeApproval'), '切片必须命中 decideNativeApproval');
    assert.match(decideSlice, /catch \(err\) \{[\s\S]{0,2400}?await replayNativePendingApprovals\(\{\s*\n\s*lane: getNativeLane\(sid\),\s*\n\s*sessionId: sid,\s*\n\s*fetchPendingApprovals: target => invoke\('get_pending_approvals', \{ sessionId: target \}\),/,
      'decideNativeApproval 失败臂必须对账重放（确定性拒绝还原登记无事件；在途重载清卡后卡回位）');
    const interactionSrc = read('src', 'platform', 'tauri', 'bridge', 'interaction.js');
    assert.match(interactionSrc, /if \(!settledDuringAwait && typeof replayPendingApprovals === "function"\) \{\s*\n\s*try \{ await replayPendingApprovals\(sid\); \} catch \{ \/\* best-effort reconcile \*\/ \}\s*\n\s*\}/,
      '主车道 decideApproval 失败臂必须对账重放（sessions.js 现成原语；终态让位臂不重读）');
    const sessionsSrc = read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
    assert.match(sessionsSrc, /\n\s*replayPendingApprovals,/,
      'sessions 特征必须导出重放原语（interaction 集群复用单一实现）');
    const bridgeMainSrc = read('src', 'platform', 'tauri', 'bridge.js');
    assert.match(bridgeMainSrc, /replayPendingApprovals: sessionsFeature\.replayPendingApprovals,/,
      '宿主必须把 sessions 的重放原语注入 interaction 集群（decide 失败对账）');
  }

  console.log('approval_card_lane: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
