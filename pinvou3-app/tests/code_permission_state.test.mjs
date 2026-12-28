#!/usr/bin/env node
// code-permission-state.js 的纯逻辑回归：code 会话 mode 默认值解析（首次 Plan /
// 跟随全局 last_mode）、yolo 一次性确认门、chip 展示值归属保护。
// 附带 CodexAcpView.jsx 的轻量源码契约：mode 由后端驱动 + 确认卡接线存在。
// 风格对齐 code_native_lane.test.mjs：把模块复制到临时 type:module 目录再导入。
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-code-permission-'));
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
mkdirSync(path.join(temp, 'codex'), { recursive: true });
copyFileSync(
  path.join(root, 'src', 'features', 'codex', 'code-permission-state.js'),
  path.join(temp, 'codex', 'code-permission-state.js'),
);
copyFileSync(
  path.join(root, 'src', 'features', 'codex', 'native-session-handoff.js'),
  path.join(temp, 'codex', 'native-session-handoff.js'),
);
copyFileSync(
  path.join(root, 'src', 'features', 'codex', 'acp-session-operation.js'),
  path.join(temp, 'codex', 'acp-session-operation.js'),
);

try {
  const {
    CODE_MODE_FALLBACK,
    nativeModeFallback,
    needsYoloConfirmation,
    resolveNativeModeValue,
  } = await import(`${pathToFileURL(path.join(temp, 'codex', 'code-permission-state.js')).href}?t=${Date.now()}`);
  const {
    canApplyNativeControlsRefresh,
    claimNativeControlsRefreshId,
    finalizePreparedSessionCreation,
    resolveNativeModelId,
  } = await import(`${pathToFileURL(path.join(temp, 'codex', 'native-session-handoff.js')).href}?t=${Date.now()}`);
  const { createAcpSessionOperationTracker } = await import(
    `${pathToFileURL(path.join(temp, 'codex', 'acp-session-operation.js')).href}?t=${Date.now()}`
  );

  // ── 全局默认 mode 解析 ─────────────────────────────────────────
  assert.equal(CODE_MODE_FALLBACK, 'plan', '兜底必须是只读方向 Plan');
  assert.equal(nativeModeFallback(null), 'plan', 'prefs 未拉到（首次）→ Plan');
  assert.equal(nativeModeFallback({ last_mode: null, yolo_confirmed: false }), 'plan', '无记录 → Plan');
  assert.equal(nativeModeFallback({ last_mode: 'yolo', yolo_confirmed: true }), 'yolo', '跟随上次显式 mode');
  assert.equal(nativeModeFallback({ last_mode: 'plan', yolo_confirmed: true }), 'plan');
  assert.equal(nativeModeFallback({ last_mode: 'bogus', yolo_confirmed: false }), 'plan', '非法值兜底 Plan');
  // tri-mode：全局默认接受 auto（逐项审批档），不塌回 Plan。
  assert.equal(nativeModeFallback({ last_mode: 'auto', yolo_confirmed: true }), 'auto', '全局默认接受 auto');
  assert.equal(nativeModeFallback({ last_mode: 'auto', yolo_confirmed: false }), 'auto', 'auto 与确认门无关，原样返回');

  // ── yolo 一次性确认门 ──────────────────────────────────────────
  assert.equal(needsYoloConfirmation(null), true, 'prefs 读取失败按未确认（安全方向）');
  assert.equal(needsYoloConfirmation({ yolo_confirmed: false }), true, '未确认 → 弹卡');
  assert.equal(needsYoloConfirmation({ yolo_confirmed: true }), false, '已确认 → 直切');

  // ── chip 展示值归属保护 ────────────────────────────────────────
  // 会话控件已归属刷新 → 用会话实测值（get_mode_state 驱动，无视全局默认）。
  assert.equal(resolveNativeModeValue({
    activeId: 's1', controlsSessionId: 's1', controlsMode: 'yolo', draftMode: null, prefs: null,
  }), 'yolo');
  // 切会话途中（控件还是上一会话的）→ 全局默认，不闪上一会话的值。
  assert.equal(resolveNativeModeValue({
    activeId: 's2', controlsSessionId: 's1', controlsMode: 'yolo', draftMode: null, prefs: null,
  }), 'plan');
  assert.equal(resolveNativeModeValue({
    activeId: 's2', controlsSessionId: 's1', controlsMode: 'plan', draftMode: null,
    prefs: { last_mode: 'yolo', yolo_confirmed: true },
  }), 'yolo');
  // 首发物化中的新会话使用与该会话绑定的 handoff，不能闪成全局默认。
  assert.equal(resolveNativeModeValue({
    activeId: 's2', controlsSessionId: null, controlsMode: 'plan', draftMode: null,
    handoffMode: 'yolo', prefs: null,
  }), 'yolo');
  // Materialized session without owner controls or handoff: stale draftMode must not leak; use the global default.
  assert.equal(resolveNativeModeValue({
    activeId: 's2', controlsSessionId: null, controlsMode: null,
    draftMode: 'yolo', handoffMode: null, prefs: null,
  }), 'plan', 'existing session must use global default, never draft yolo');
  assert.equal(resolveNativeModeValue({
    activeId: 's2', controlsSessionId: 's1', controlsMode: 'yolo',
    draftMode: 'yolo', handoffMode: null, prefs: { last_mode: 'auto', yolo_confirmed: true },
  }), 'auto', 'existing session without handoff follows global last_mode, not draft');
  // The same draftMode still takes precedence in draft state (activeId: null) per the staged-draft contract.
  assert.equal(resolveNativeModeValue({
    activeId: null, controlsSessionId: null, controlsMode: null,
    draftMode: 'yolo', handoffMode: null, prefs: null,
  }), 'yolo', 'draft session still uses staged draftMode');
  // 草稿态：无暂存 → 全局默认（首次 Plan / 跟随 last_mode）；有暂存 → 暂存优先。
  assert.equal(resolveNativeModeValue({
    activeId: null, controlsSessionId: null, controlsMode: 'plan', draftMode: null, prefs: null,
  }), 'plan');
  assert.equal(resolveNativeModeValue({
    activeId: null, controlsSessionId: null, controlsMode: 'plan', draftMode: null,
    prefs: { last_mode: 'yolo', yolo_confirmed: true },
  }), 'yolo');
  assert.equal(resolveNativeModeValue({
    activeId: null, controlsSessionId: null, controlsMode: 'plan', draftMode: 'plan',
    prefs: { last_mode: 'yolo', yolo_confirmed: true },
  }), 'plan');
  // tri-mode：auto 原样展示（会话实测 / 草稿暂存），不塌回 Plan 兜底。
  assert.equal(resolveNativeModeValue({
    activeId: 's1', controlsSessionId: 's1', controlsMode: 'auto', draftMode: null, prefs: null,
  }), 'auto', '会话实测 auto 原样展示');
  assert.equal(resolveNativeModeValue({
    activeId: null, controlsSessionId: null, controlsMode: 'plan', draftMode: 'auto', prefs: null,
  }), 'auto', '草稿暂存 auto 原样展示');

  // ── CodexAcpView.jsx 接线契约 ──────────────────────────────────
  // A staged model must remain visible throughout delayed activation. A late control
  // response from the previous request cannot replace the authoritative new-session value.
  let controls = { sessionId: 'old-session', modelId: 'model-b' };
  const handoff = { sessionId: 'new-session', modelId: 'model-a' };
  assert.equal(resolveNativeModelId({
    activeId: null,
    controlsSessionId: controls.sessionId,
    controlsModelId: controls.modelId,
    draftModelId: 'model-a',
    handoffModelId: null,
  }), 'model-a');
  assert.equal(resolveNativeModelId({
    activeId: handoff.sessionId,
    controlsSessionId: controls.sessionId,
    controlsModelId: controls.modelId,
    draftModelId: null,
    handoffModelId: handoff.modelId,
  }), 'model-a');

  const applyRefresh = ({ requestId, latestRequestId, sessionId, modelId }) => {
    if (!canApplyNativeControlsRefresh({
      requestId,
      latestRequestId,
      sessionId,
      activeId: handoff.sessionId,
    })) return false;
    controls = { sessionId, modelId };
    return true;
  };
  assert.equal(applyRefresh({
    requestId: 2,
    latestRequestId: 2,
    sessionId: handoff.sessionId,
    modelId: 'model-a',
  }), true);
  assert.equal(applyRefresh({
    requestId: 1,
    latestRequestId: 2,
    sessionId: handoff.sessionId,
    modelId: null,
  }), false);
  assert.equal(resolveNativeModelId({
    activeId: handoff.sessionId,
    controlsSessionId: controls.sessionId,
    controlsModelId: controls.modelId,
    draftModelId: null,
    handoffModelId: handoff.modelId,
  }), 'model-a');

  // ── 请求序号发放：陈旧会话的刷新不得占用序号 ─────────────────────
  // 发起时已不归属当前会话的刷新注定被归属检查丢弃；若它占用序号，会把当前会话
  // 在途的权威刷新顶成过期且无人补发，控件卡死在全局兜底（跨会话抢占回归）。
  {
    let latest = 0;
    // 当前会话 B 的权威刷新正常领取序号。
    let claim = claimNativeControlsRefreshId({ sessionId: 'B', activeId: 'B', latestRequestId: latest });
    latest = claim.latestRequestId;
    assert.equal(claim.requestId, 1);
    // 用户在 accept_plan 在途期间从 A 切到 B；A 的陈旧刷新晚发起，不得顶掉序号。
    const stale = claimNativeControlsRefreshId({ sessionId: 'A', activeId: 'B', latestRequestId: latest });
    assert.equal(stale.requestId, 0, 'stale-session refresh must not claim a sequence number');
    assert.equal(stale.latestRequestId, 1, 'stale-session refresh must not supersede the active request');
    // B 的在途刷新返回后仍可提交；陈旧请求提交时被拒绝。
    assert.equal(canApplyNativeControlsRefresh({
      requestId: 1, latestRequestId: stale.latestRequestId, sessionId: 'B', activeId: 'B',
    }), true);
    assert.equal(canApplyNativeControlsRefresh({
      requestId: stale.requestId, latestRequestId: stale.latestRequestId, sessionId: 'A', activeId: 'B',
    }), false);
    // 同会话内仍保持后发胜出：B 再次刷新领取新序号，旧响应被丢弃。
    claim = claimNativeControlsRefreshId({ sessionId: 'B', activeId: 'B', latestRequestId: stale.latestRequestId });
    assert.equal(claim.requestId, 2);
    assert.equal(canApplyNativeControlsRefresh({
      requestId: 1, latestRequestId: claim.latestRequestId, sessionId: 'B', activeId: 'B',
    }), false);
    // 序号虽是最新，但会话不归属当前：归属检查必须独立承重，不能只靠序号差异。
    assert.equal(canApplyNativeControlsRefresh({
      requestId: 3, latestRequestId: 3, sessionId: 'A', activeId: 'B',
    }), false, 'a current sequence number must not let a stale session commit');
  }

  // Preparation can fail after the backend session exists. This exercises the
  // integration between creation and the real operation tracker: activation
  // invalidates the draft token, then sendNative-style rebinding makes the
  // visible error path current again.
  {
    const preparationError = new Error('model persistence failed');
    const calls = [];
    const visibleErrors = [];
    const tracker = createAcpSessionOperationTracker('draft');
    let operation = tracker.begin('draft', 'send');
    let activeSessionId = null;
    const created = await finalizePreparedSessionCreation({
      sessionId: 'new-session',
      prepareSession: async sessionId => {
        calls.push(`prepare:${sessionId}`);
        throw preparationError;
      },
      shouldActivate: () => {
        calls.push('should-activate');
        return tracker.isCurrent(operation);
      },
      activateSession: sessionId => {
        calls.push(`activate:${sessionId}`);
        activeSessionId = sessionId;
        tracker.switchSession(sessionId);
      },
      loadSession: async sessionId => {
        calls.push(`load:${sessionId}`);
        return null;
      },
      loadInactiveSessionInfo: null,
    });
    assert.equal(tracker.isCurrent(operation), false, 'activation invalidates the draft operation');
    if (created.activated && activeSessionId === created.id) {
      tracker.switchSession(created.id);
      operation = tracker.begin(created.id, 'send');
    }
    try {
      if (created.preparationError) throw created.preparationError;
    } catch (err) {
      if (tracker.isCurrent(operation)) visibleErrors.push(err);
    }
    assert.equal(activeSessionId, 'new-session');
    assert.equal(operation.sessionId, 'new-session');
    assert.deepEqual(visibleErrors, [preparationError]);
    assert.deepEqual(calls, [
      'prepare:new-session',
      'should-activate',
      'activate:new-session',
      'load:new-session',
    ]);
  }

  // ── finalize 非激活分支与异常传播 ─────────────────────────────────
  {
    const calls = [];
    const created = await finalizePreparedSessionCreation({
      sessionId: 's9',
      prepareSession: async () => { calls.push('prepare'); },
      shouldActivate: () => { calls.push('should-activate'); return false; },
      activateSession: () => { throw new Error('must not activate'); },
      loadSession: async () => { throw new Error('must not load'); },
      loadInactiveSessionInfo: async id => { calls.push(`info:${id}`); return { id }; },
    });
    assert.deepEqual(created, { id: 's9', info: { id: 's9' }, activated: false });
    assert.deepEqual(calls, ['prepare', 'should-activate', 'info:s9'],
      'non-activation must not activate or load, only fetch inactive info');
    const prepErr = new Error('prepare failed before activation check');
    await assert.rejects(finalizePreparedSessionCreation({
      sessionId: 's9',
      prepareSession: async () => { throw prepErr; },
      shouldActivate: () => false,
      activateSession: () => {},
      loadSession: async () => null,
      loadInactiveSessionInfo: null,
    }), prepErr, 'prepare failure with no activation must throw directly');
    const loadErr = new Error('load failed after activation');
    await assert.rejects(finalizePreparedSessionCreation({
      sessionId: 's9',
      prepareSession: null,
      shouldActivate: () => true,
      activateSession: () => {},
      loadSession: async () => { throw loadErr; },
      loadInactiveSessionInfo: null,
    }), loadErr, 'load failures must propagate to the caller');
  }

  // ── 权威控件 vs handoff 优先级（用不同值区分分支） ────────────────
  // 权威刷新按归属提交后，即使残留 handoff 也必须用实测值；无 handoff 且
  // 控件归属过期时显示空，绝不显示上一会话的值。
  assert.equal(resolveNativeModelId({
    activeId: 's1', controlsSessionId: 's1', controlsModelId: 'model-b',
    draftModelId: null, handoffModelId: 'model-a',
  }), 'model-b', 'session-owned authoritative model must beat the stale handoff');
  assert.equal(resolveNativeModelId({
    activeId: 's1', controlsSessionId: 'old', controlsModelId: 'model-b',
    draftModelId: null, handoffModelId: null,
  }), null, 'no handoff + stale controls must show null, never the previous session model');
  assert.equal(resolveNativeModeValue({
    activeId: 's1', controlsSessionId: 's1', controlsMode: 'plan',
    draftMode: null, handoffMode: 'yolo', prefs: null,
  }), 'plan', 'session-owned authoritative mode must beat the stale handoff');

  const view = readFileSync(path.join(root, 'src', 'features', 'codex', 'CodexAcpView.jsx'), 'utf8');
  assert.match(view, /invoke\('get_code_permission_prefs'\)/, '启动/切换拉取全局 code 权限偏好');
  assert.match(view, /invoke\('confirm_code_yolo'\)/, '确认卡【确认】写全局标志');
  assert.match(view, /resolveNativeModeValue\(/, 'chip 展示值经纯逻辑解析');
  assert.match(view, /resolveNativeModelId\(/, 'native model display must use the tested handoff resolver');
  assert.match(view, /finalizePreparedSessionCreation\(/, 'native session creation must use the tested preparation lifecycle');
  // sendNative's preparation step moved into the shared runAcpSendPipeline:
  // the pipeline must rebind the send operation to the created session before
  // invoking materializeDraft, and sendNative's materializeDraft must throw
  // the preparation error first thing inside that callback.
  assert.match(
    view,
    /operation = beginAcpSendOperation\(targetId\);[\s\S]{0,300}if \(materializeDraft\) await materializeDraft\(\{ created, targetId, operation \}\);/,
    'native preparation errors must surface only after the send operation is rebound',
  );
  assert.match(
    view,
    /materializeDraft: async \(\{ created \}\) => \{[\s\S]{0,300}if \(created\.preparationError\) throw created\.preparationError;/,
    'native preparation errors must surface only after the send operation is rebound',
  );
  // activeIdRef 只允许在 layout effect 内重指：渲染期赋值会被携带旧 prop 的中间
  // 渲染打回旧值，吞掉 loadSession 的乐观交接（首发标签闪回全局兜底的根因之一）。
  assert.equal((view.match(/activeIdRef\.current = activeId;/g) || []).length, 1,
    'activeIdRef must be assigned from the prop exactly once');
  assert.ok(
    view.indexOf('activeIdRef.current = activeId;') > view.indexOf('useLayoutEffect(() => {')
      && view.indexOf('activeIdRef.current = activeId;') < view.indexOf('acpConfigOperationTracker.switchSession'),
    'activeIdRef must only be re-pointed inside the layout effect so optimistic handoffs survive intermediate renders',
  );
  const clearNativeDraft = view.indexOf('function clearNativeDraftControls(staged)');
  assert.ok(
    clearNativeDraft >= 0
      && view.indexOf('setNativeDraftControls(current => current === staged ? {} : current)', clearNativeDraft) > clearNativeDraft
      && view.indexOf('nativeDraftControlsHandoffRef.current = null;', clearNativeDraft) > clearNativeDraft,
    'clearing draft controls must stay identity-guarded and must drop the matching handoff',
  );
  assert.ok(
    view.includes(': (nativeDraftControlsHandoff?.mountedId ?? null)')
      && view.includes(': Boolean(nativeDraftControlsHandoff?.multiAgent)'),
    'knowledge and multi-agent display must keep the same activation handoff as model/mode',
  );
  const yoloCard = readFileSync(path.join(root, 'src', 'shared', 'yolo-confirm-card.jsx'), 'utf8');
  assert.match(view, /<YoloConfirmCard/, 'CodexAcpView 复用共享 yolo 确认卡');
  assert.match(yoloCard, /data-testid="native-yolo-confirm"/, 'yolo 确认卡渲染');
  assert.match(view, /needsYoloConfirmation\(prefs\)/, '切 yolo 前过确认门');
  assert.doesNotMatch(view, /mountedId: null, mode: 'yolo'/, '不再写死 yolo 初始 mode');
  assert.doesNotMatch(view, /\|\| 'yolo'/, '不再有 || \'yolo\' 兜底');

  // ── tri-mode：auto 目标永不弹一次性确认门（门只对 yolo）─────────────
  // switchNativeMode 的确认门钉在 yolo 分支上（v3.5：不再绑定 isPlan——
  // Auto→Yolo 直达同过一门，不再绕道 Plan）；auto 分支直调
  // set_session_mode，不经门。取两个函数之间的源码切片做范围断言。
  {
    const gateBody = view.slice(
      view.indexOf('async function switchNativeMode'),
      view.indexOf('async function performNativeModeSwitch'),
    );
    assert.ok(gateBody.includes('async function switchNativeMode'), '切片必须命中 switchNativeMode');
    assert.match(
      gateBody,
      /if \(target === 'yolo'\) \{[\s\S]*?needsYoloConfirmation\(prefs\)/,
      '一次性确认门钉在 yolo 分支（对 plan/auto 来路一致生效）',
    );
    const performBody = view.slice(
      view.indexOf('async function performNativeModeSwitch'),
      view.indexOf('async function confirmPendingYoloSwitch'),
    );
    assert.match(
      performBody,
      /target === 'yolo' && isPlan\s*\?\s*await invoke\('exit_plan_to_yolo'[\s\S]{0,300}?: target === 'yolo'\s*\?\s*await invoke\('set_session_mode', \{ sessionId: sid, mode: 'yolo' \}\)/,
      'Auto→Yolo 直达分支存在（旧代码缺失，Yolo 点击静默落空；r8-followup-2 起为条件三元）',
    );
    assert.match(
      performBody,
      /: target === 'auto'\s*\?\s*await invoke\('set_session_mode', \{ sessionId: sid, mode: 'auto' \}\)/,
      'auto 目标显式守卫直调 set_session_mode（后端热同步安全姿态），不弹确认门',
    );
    // r8-followup-2 P2：三元以 null 收尾——未识别/no-op 目标不得兜底落
    // 模式写（catch-all 会把非 auto 目标写成 Auto）。
    assert.match(
      performBody,
      /\?\s*await invoke\('set_session_mode', \{ sessionId: sid, mode: 'auto' \}\)\s*\n\s*:\s*null;/,
      '切换三元以 null 收尾：无兜底模式写（round-r8 follow-up-2 P2）',
    );
    // round-19 评审 M1：web 草稿臂同样先拒 Auto 再暂存（草稿若放行会把
    // lane 全局默认写成 auto，未来会话全部物化进 Web 发送门之后的死路，
    // 与物化臂口径对齐）；Auto 菜单行在 Web 草稿态与物化态都置灰。
    assert.match(
      performBody,
      /if \(!sid\) \{[\s\S]{0,700}?if \(target === 'auto' && isWeb\) return;[\s\S]{0,250}?stageDraftMode\(target\);/,
      'web 草稿臂必须先拒 Auto 再 stageDraftMode（ChatView 草稿臂同款守卫）',
    );
    assert.match(
      view,
      /autoRowDisabled=\{!!isWeb\}/,
      'Auto 菜单行在 Web 草稿态与物化态都置灰',
    );
    // 会话级「守卫命中时询问」开关：显式 sessionId 命令 + chip 接线。
    assert.match(view, /invoke\('set_ask_on_guardrail', \{ sessionId: targetSessionId, enabled: Boolean\(enabled\) \}\)/,
      '守卫询问开关走显式 sessionId 的 set_ask_on_guardrail');
    assert.match(view, /askOnGuardrail=\{nativeAskOnGuardrail\}/, 'chip 传入会话归属保护下的展示值');
    assert.match(view, /onToggleAskOnGuardrail=\{toggleNativeAskOnGuardrail\}/, 'chip 开关回调接线');
    assert.match(view, /askOnGuardrail: modeState \? modeState\.ask_on_guardrail !== false : true/,
      '控件权威读取按 default_true 缺省，旧后端无此键不把开关翻成关');
    // round-9（PR #809 评审修复，chat 车道同约）：切会话弃置旧会话的 yolo
    // 确认卡（确认卡属于弹门时的发起会话，不能被新会话顺手确认）；门在
    // entry 捕获发起会话（M4）之外再钉来路档位（fromAuto）——确认按发起
    // 命令族分派，exit_plan_to_yolo 与 set_session_mode('yolo') 今天等价，
    // 钉住防两条路径日后静默分叉。
    assert.match(
      view,
      /useEffect\(\(\) => \{[^}]*setPendingYoloSwitch\(null\);[^}]*\}, \[activeId\]\);/,
      '切会话必须弃置旧会话的 yolo 确认卡（chat 车道弃置语义同约）',
    );
    assert.match(
      view,
      /setPendingYoloSwitch\(\{ draft: !activeId, sid: activeId \|\| null, fromAuto: !isPlan \}\)/,
      '确认门捕获发起会话 sid 与来路档位（fromAuto 漂移守卫）',
    );
    assert.match(
      view,
      /performNativeModeSwitch\('yolo', \{ isPlan: !pending\.fromAuto \}, pending\.sid\)/,
      '确认按来路命令族分派（Plan→exit_plan_to_yolo / Auto→set_session_mode）',
    );
    // round-10 parity 的钉缺口（round-11 评审）：codex 车道的确认卡代数纪律与
    // chat 车道同构（chat 车道 6 钉、codex 车道 0 钉——删掉任一 guard 全套
    // 测试保持绿）。钉住三件套：门开推进代数、切会话推进代数、确认回程
    // 代数不匹配整单作废（不清对话框、不继续旧确认）。
    assert.match(
      view,
      /pendingYoloDialogGenRef\.current \+= 1;\s*\n\s*setPendingYoloSwitch\(\{ draft: !activeId, sid: activeId \|\| null, fromAuto: !isPlan \}\)/,
      '打开确认门必须推进对话框代数（genAtConfirm 捕获基线）',
    );
    assert.match(
      view,
      /useEffect\(\(\) => \{\s*\n\s*pendingYoloDialogGenRef\.current \+= 1;/,
      '切会话必须推进对话框代数（弃置在途确认，chat 车道同约）',
    );
    assert.match(
      view,
      /const genAtConfirm = pendingYoloDialogGenRef\.current;[\s\S]{0,400}?if \(pendingYoloDialogGenRef\.current !== genAtConfirm\) return;/,
      '确认回程代数不匹配必须整单作废（不清对话框、不继续旧确认）',
    );
    // round-31（zhuowp 5854578975 P2）：门内的偏好查询是异步的——查询在途时
    // 切会话会推进代数并弃置确认卡（切会话弃置契约）。迟到回复必须在入口
    // 按代次作废：首个 await 之前捕获代次，开卡或继续切换之前校验——离场
    // 会话的迟到回复不得在其上重新弹卡（确认仍会武装备份离场会话），也不
    // 得继续该会话的切换（确认回程栅栏覆盖 confirm 回复；此钉覆盖偏好回
    // 复）。删除捕获或校验任一侧即红。
    assert.match(
      gateBody,
      /const genAtEntry = pendingYoloDialogGenRef\.current;[\s\S]{0,300}?await refreshCodePermPrefs\(\);[\s\S]{0,200}?if \(pendingYoloDialogGenRef\.current !== genAtEntry\) return;/,
      '偏好查询的迟到回复必须在开卡/继续切换前按入口代次作废（切会话弃置契约的入口孪生）',
    );
  }

  console.log('code_permission_state: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
