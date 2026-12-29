#!/usr/bin/env node
// 回归：中断轮「仅展示」保留条目在权威对账(reconcile)合并时的放置规则。
// 用户报告(#1.0.2, 2026-11-26)：中断后继续的会话,旧进度文本出现在最终答复之后。
// 根因链：中断时 preserveInterruptedAssistantPresentation 把保留条目锚到
// 「最后一条用户气泡」——排队未准入的乐观气泡也会当选,其 messageIndex 永不
// 落盘;对账合并时 ordinal 兜底把锚点解析到**更新的轮**,未命中即被追加到
// 会话最末尾。首轮修复:数字锚失配→哨兵丢弃;空 reasoning 不保留。
// 修正：数字锚失配 ≠ 所属轮失效——发送侧编号=客户端消息
// 数组下标,权威重放=持久消息数组下标,引擎前插不显示的运行时记录会让同一条
// 用户消息的下标整体后移。定稿身份判定准则（不错归 > 保留率）：
// 数字锚命中原下标且气泡文本与锚文本一致=位置未变(保留);原下标无用户气泡
// (下标漂移)且 ordinal+锚文本双校验命中=位置变化(保留,按新位置锚定);核验
// 失败=所属轮失效(哨兵丢弃,绝不追加到会话末尾)——含两种反例:原下标被不同
// 文本的气泡占用(轮次更替,不回退序号/文本腿,反例①);ordinal 不可用或对不上
// 时纯文本唯一命中不再定位(无法区分同一轮与更早同文历史轮,反例②)。ordinal
// 只在记录端确认工作集含完整历史前缀(workingSetFromDisk)时才落账——后台局部
// 缓冲的序号 0 在完整重放后指向最早的历史轮,裸序号不得跨重放比对;冷加载慢
// 路径必须先落 loadedFromDisk 再镜像(否则首载后立即中断时已确认序号落不了账)。
// 补证据冲突准则：数字锚命中且文本一致时仍须与已落账的可
// 信 ordinal 交叉核验（保存时刻下标与序号必指同一条气泡）——两轮同文、引擎
// 前插使重放用户下标整体后移、旧下标被前一轮同文气泡占用时,文本一致会误导
// 数字锚接受前一轮气泡(反例③,片段错插前一轮);下标与序号指向不同轮(含序号
// 越界)=证据冲突,无法核实原轮 → 丢弃;两路证据一致的位置稳定条目照常保留。
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
// CRLF checkouts (core.autocrlf=true on Windows) hand us \r\n text while the
// merge end marker below embeds a literal LF. Boundary search must run on
// normalized text, or indexOf returns -1, end lands before the function start
// and both lanes report "merge slice not found" before any hydration runs.
const readHostSource = hostPath =>
  fs.readFileSync(path.join(appRoot, hostPath), 'utf8').replace(/\r\n?/g, '\n');

const MERGE_START_MARKER = 'function mergeHydratedChatItems(liveChatItems, liveCurrentStreamId)';
const MERGE_END_MARKER = '    return remappedCurrentStreamId;\n  }';

function findMergeSlice(hostSource, hostPath) {
  const start = hostSource.indexOf(MERGE_START_MARKER);
  const end = hostSource.indexOf(MERGE_END_MARKER, start) + MERGE_END_MARKER.length;
  assert.ok(start > 0 && end > start, `${hostPath} merge slice not found`);
  return hostSource.slice(start, end);
}

const helperSource = fs.readFileSync(path.join(appRoot, 'src/shared/bridge-shared-helpers.js'), 'utf8');

function loadShared() {
  const window = {};
  const context = vm.createContext({ window, console });
  vm.runInContext(helperSource, context, { filename: 'bridge-shared-helpers.js' });
  return { window, context, shared: window.PinvouBridgeShared };
}

const md = text => `<p>${text}</p>`;
const user = (text, messageIndex) => ({ type: 'user', text, html: md(text), time: '', messageIndex });
const assistant = (text, extra = {}) => ({ type: 'assistant', text, html: md(text), time: '', ...extra });
const marked = (text, anchor) => assistant(text, { interruptedDisplayOnly: true, ...anchor });

// 提取 lane 本地的 mergeHydratedChatItems（tauri: bridge/sessions.js 引共享
// interruptedDisplayRange;web: bridge.js 内联同语义副本），在真实 bsh 之上求值。
// itemIdSeq 必须是数字（与两条 lane 的实际形态一致：web 是 var 数字、tauri 是
// context.itemIdSeq 数字）——对象单元格会让 ++itemIdSeq 产出 NaN id。
function loadLaneMerge(runtime) {
  const { context, shared } = loadShared();
  const state = { chatItems: [], messages: [] };
  const hostPath = runtime === 'web'
    ? 'src/platform/web/bridge.js'
    : 'src/platform/tauri/bridge/sessions.js';
  const deps = { state };
  const cluster = runtime === 'web' ? 'web' : 'tauriSessions';
  const keyed = shared.create(cluster, deps);
  const merge = vm.runInContext(`(${findMergeSlice(readHostSource(hostPath), hostPath)})`, Object.assign(context, {
    state,
    hydratedChatItemKey: keyed.hydratedChatItemKey,
    // 两条 lane 的计数器都是纯数字：web merge 闭包读裸 itemIdSeq、tauri merge
    // 读 context.itemIdSeq，++ 各自原地递增（clone.id 必须是安全整数）。
    context: runtime === 'tauri' ? { itemIdSeq: 100 } : undefined,
    itemIdSeq: 100,
  }), { filename: hostPath });
  return { state, shared, context, merge };
}

// 真实共享 preserveInterruptedAssistantPresentation（web+tauriChatEvents 共享）：
// 两阶段精确事件顺序与 ordinal 前缀门控的测试都经它驱动，不手写锚点。
// pending 单元格优先取 state 自带的（preserve 清空的是注入的同一单元格）。
function loadSharedPreserve(shared, state) {
  const instance = shared.create('tauriChatEvents', {
    state,
    pendingAssistantText: state.pendingAssistantText || { value: '' },
    pendingAssistantBlocks: state.pendingAssistantBlocks || { value: [] },
  });
  return instance.preserveInterruptedAssistantPresentation;
}

function rebuild(items) {
  return items;
}

// 慢路径源码块执行器：截取两条 lane switchToSessionInternal 的冷加载分支
// （freshBuffer → … → rerenderFromMessages），在真实共享 loadWorkingSetFrom
// 上执行，验证 loadedFromDisk 确认位与 workingSetFromDisk 镜像的先后关系。
function runColdDiskHydration(runtime) {
  const { context, shared } = loadShared();
  const state = {};
  const cells = {
    currentStreamText: { value: '' },
    currentStreamId: { value: 0 },
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
  };
  const instance = shared.create(runtime === 'web' ? 'web' : 'tauriSessions', { state, ...cells });
  const hostPath = runtime === 'web'
    ? 'src/platform/web/bridge.js'
    : 'src/platform/tauri/bridge/sessions.js';
  const hostSource = readHostSource(hostPath);
  const markerIndex = hostSource.indexOf('The slow-path disk rehydration bypasses getBuffer');
  const startMarker = 'sessionStates[id] = freshBuffer();';
  const start = hostSource.lastIndexOf(startMarker, markerIndex);
  const endMarker = 'rerenderFromMessages();';
  const end = hostSource.indexOf(endMarker, markerIndex) + endMarker.length;
  assert.ok(start > 0 && end > start, `${hostPath} slow-path slice not found`);
  const sessionStates = {};
  const runSlowPath = vm.runInContext(`(async function () {\n${hostSource.slice(start, end)}\n})`, Object.assign(context, {
    state,
    ...cells,
    sessionStates,
    id: 'cold-session',
    saved: { messages: [{ role: 'user', content: [{ type: 'text', text: 'persisted' }] }], artifacts: [] },
    personaEvents: [],
    pinvouReviews: [],
    pinvouSceneEvents: [],
    steeredMessages: [],
    turnTimeline: [],
    freshBuffer: () => ({}),
    restoreEvictedSessionDraft: () => {},
    loadWorkingSetFrom: instance.loadWorkingSetFrom,
    resetPendingAssistant: () => {},
    mergeHydratedArtifacts: durable => durable || [],
    filterSessionArtifacts: items => items || [],
    rerenderFromMessages: () => {},
  }), { filename: `${hostPath}:slow-path` });
  return { state, cells, shared, context, sessionStates, runSlowPath };
}

// All cases in this loop run on BOTH lanes (tauri and web) on the current tree:
// - The start=-1 sentinel drop exists on web (mergeHydratedChatItems, function
//   at src/platform/web/bridge.js:2339, sentinel return at :2364; tauri twin
//   bridge/sessions.js:931 / :956), so the 11 sentinel legs — which also pin
//   the A-form anchor-identity/ordinal machine (afterUserOrdinal family) — run
//   for both lanes below.
// - The slow-path loadedFromDisk ordering matches on both lanes: tauri sets
//   `sessionStates[id].loadedFromDisk = true` before `loadWorkingSetFrom`
//   (bridge/sessions.js:1264-1265, rationale comment :1260-1263) and web does
//   the same (web/bridge.js:2562-2563, rationale comment :2558-2561), so the
//   confirm bit lands in the buffer before being mirrored into
//   workingSetFromDisk and an immediate first-load interrupt can record the
//   confirmed ordinal. Both ordering legs execute without lane skips.
for (const runtime of ['tauri', 'web']) {
  test(`${runtime}: stale numeric anchor without verifiable identity is dropped, never appended at the end`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted answer'),
      user('continue', 2),
      assistant('final report'),
    ]);
    const before = state.chatItems.length;
    // 中断时最后一条用户气泡是排队的乐观气泡(messageIndex=30,永不落盘):
    // 数字锚失配且无锚点身份可核验（升级前持久化的旧保留条目没有
    // afterUserText）→ 哨兵 → 丢弃。旧行为会 ordinal 兜底锚到「continue」
    // 并把条目追加到会话末尾。
    merge([
      marked('stale progress text', { afterMessageIndex: 30, afterUserOrdinal: 1 }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'stale progress text'));
  });

  test(`${runtime}: ownership invalidation still drops when the anchor identity is absent from the replay`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted answer'),
      user('continue', 2),
      assistant('final report'),
    ]);
    const before = state.chatItems.length;
    // 数字锚 4 失配（排队乐观气泡的客户端下标，永不落盘），ordinal 1 命中的
    // 是文本不同的 'continue'（准入后的新轮），锚文本 'queued task' 在重放里
    // 不存在 → 身份核验失败 = 所属轮失效 → 哨兵丢弃。
    merge([
      marked('queued progress', { afterMessageIndex: 4, afterUserOrdinal: 1, afterUserText: 'queued task' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'queued progress'));
  });

  test(`${runtime}: unresolvable ordinal fallback (out-of-range user ordinal, no identity) is dropped`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted answer'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('orphan tail', { afterMessageIndex: -1, afterUserOrdinal: 5 }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'orphan tail'));
  });

  test(`${runtime}: ambiguous anchor text is not guessed into a round`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('repeat', 0),
      assistant('first answer'),
      user('middle', 2),
      assistant('second answer'),
      user('repeat', 4),
      assistant('third answer'),
    ]);
    const before = state.chatItems.length;
    // ordinal 1 命中 'middle'，文本对不上；锚文本 'repeat' 在重放里出现两次，
    // 无法唯一核验归属 → 不猜（宁弃保留），绝不解析进任何一轮。
    merge([
      marked('ambiguous tail', { afterMessageIndex: -1, afterUserOrdinal: 1, afterUserText: 'repeat' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'ambiguous tail'));
  });

  test(`${runtime}: partial-buffer ordinal 0 must not hit the earliest history round and text-only identity is dropped`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // Web 后台会话首次接收远端消息：浏览器尚未加载历史时局部缓冲里唯一的
    // 用户气泡记序号 0（未确认前缀，实际落账为 -1）；完整重放后序号 0 指向
    // 最早历史轮（基线缺陷）。（反例②）后文本唯一命中不再构成定位
    // 依据——此处「锚文本命中远端轮」与「原轮已消失、只剩更早同文历史轮」
    // 从合并函数视角不可区分 → 宁弃不错归：既不进最早历史轮（基线缺陷），
    // 也不凭文本回补进远端轮，整体丢弃。
    state.chatItems = rebuild([
      user('earliest history', 0),
      assistant('old answer'),
      user('mid history', 2),
      assistant('mid answer'),
      user('remote background question', 4),
      assistant('continuation report'),
      user('later prompt', 6),
      assistant('later answer'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('remote interrupted tail', { afterMessageIndex: -1, afterUserOrdinal: 0, afterUserText: 'remote background question' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'remote interrupted tail'));
  });

  test(`${runtime}: partial-buffer ordinal 0 with unverifiable identity is dropped (never the earliest round)`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('earliest history', 0),
      assistant('old answer'),
    ]);
    const before = state.chatItems.length;
    // 远端轮从未落盘（锚文本不在重放里）→ 身份核验失败 → 丢弃。基线缺陷
    // （序号 0 命中最早历史轮、片段进旧轮）不得复现。
    merge([
      marked('never persisted tail', { afterMessageIndex: -1, afterUserOrdinal: 0, afterUserText: 'remote background question' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'never persisted tail'));
    assert.ok(!state.chatItems.some(item => item.text === 'old answer' && item.interruptedDisplayOnly === true));
  });

  test(`${runtime}: index reoccupied by another round's bubble is turnover, not drift`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 反例①：重放后原下标 0 被第一轮气泡（不同文本）占用，
    // 保存的锚文本指向第二轮（ordinal 1 + 文本在第二轮双校验均成立——正是
    // 这组「证据齐备」的输入暴露了裸下标锚的错归）。数字锚只认下标不认文本
    // 时，第二轮的中断进度被插进第一轮。
    state.chatItems = rebuild([
      user('first round question', 0),
      assistant('first answer'),
      user('second round question', 4),
      assistant('continuation report'),
      user('third prompt', 6),
      assistant('after'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('round-two interrupted tail', { afterMessageIndex: 0, afterUserOrdinal: 1, afterUserText: 'second round question' }),
    ], 0);
    // 原下标被不同文本的气泡占用 = 轮次更替，锚点不可信 → 丢弃（宁弃不
    // 错归）：既不进第一轮，也不凭文本/序号在别处回补。
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'round-two interrupted tail'));
  });

  test(`${runtime}: text-only unique match must not anchor a vanished round into an older same-text round`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 反例②：中断时锚定的轮已从重放消失（编辑/分叉/压缩），
    // 只剩更早的一条同文历史消息。无数字锚（-1）、无可信序号（局部缓冲 -1），
    // 锚文本唯一命中那条历史消息——文本相同 ≠ 同一轮，文本回退把进度插进
    // 历史消息所在轮即错归。快照无邻位上下文可佐证命中处身份 → 丢弃。
    state.chatItems = rebuild([
      user('same question', 0),
      assistant('old answer'),
      user('later prompt', 2),
      assistant('final report'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('orphan progress', { afterMessageIndex: -1, afterUserOrdinal: -1, afterUserText: 'same question' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'orphan progress'));
  });

  test(`${runtime}: same-text older round occupying the numeric anchor conflicts with the trusted ordinal`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 反例③：两轮同发「继续」、第二轮中断。发送侧锚 = 客户端
    // 下标 2 + 可信序号 1（workingSetFromDisk 确认后落账）；引擎前插运行时
    // 记录使重放用户下标 0、2 → 2、4，旧下标 2 被第一轮同文气泡占用。数字
    // 锚命中原下标且文本一致就接受、跳过可信序号时，第二轮片段被插进第一轮
    // 回复之后、第二轮提示之前（错归）。下标证据与可信序号证据指向不同轮 =
    // 证据冲突，无法核实原轮 → 丢弃（不错归 > 保留率）。
    state.chatItems = rebuild([
      user('继续', 2),
      assistant('first answer'),
      user('继续', 4),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('round-two interrupted tail', { afterMessageIndex: 2, afterUserOrdinal: 1, afterUserText: '继续' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'round-two interrupted tail'),
      'conflicting evidence must drop the fragment, not park it between round one');
    const secondRoundUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === '继续' && item.messageIndex === 4);
    assert.ok(!state.chatItems.some(item => item.type === 'assistant' && item.interruptedDisplayOnly === true),
      'the second-round fragment must not survive in any round');
    assert.ok(secondRoundUserIndex >= 0, 'replay stays intact');
  });

  test(`${runtime}: anchor hit and trusted ordinal pointing at different rounds is dropped even when the ordinal target reads differently`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 证据冲突的另一形态：数字锚命中第一轮（文本一致），可信序号 1 指向第
    // 二轮且该轮文本与锚文本不同。保存时刻下标与序号必然指同一条气泡（都是
    // 当时最后一条用户气泡），重放中两者分开 = 工作集已变，下标命中处身份
    // 无法核实 → 丢弃，不得凭文本一致把片段留在第一轮。
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('first answer'),
      user('second prompt', 2),
      assistant('final report'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('round-one stray tail', { afterMessageIndex: 0, afterUserOrdinal: 1, afterUserText: 'first prompt' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'round-one stray tail'));
  });

  test(`${runtime}: anchor hit with a trusted ordinal that no longer resolves in replay is dropped`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 可信序号在重放中越界（重放只剩 2 条用户气泡，序号 5 不存在）：无法把
    // 序号证据落到任何一条气泡上，下标命中处身份不可核实 → 丢弃。序号只在
    // 完整前缀确认时落账，越界说明重放丢过用户消息，工作集已变。
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('first answer'),
      user('second prompt', 2),
      assistant('final report'),
    ]);
    const before = state.chatItems.length;
    merge([
      marked('unverifiable tail', { afterMessageIndex: 0, afterUserOrdinal: 5, afterUserText: 'first prompt' }),
    ], 0);
    assert.equal(state.chatItems.length, before);
    assert.ok(!state.chatItems.some(item => item.text === 'unverifiable tail'));
  });

  test(`${runtime}: cold disk hydration confirms the history prefix before mirroring it`, async () => {
    // 冷加载时序缺陷：桌面/web 慢路径此前先
    // loadWorkingSetFrom（镜像确认位=false）再把 loadedFromDisk 落到缓冲上，
    // 活动工作集一直持有未确认标记——首载历史后立即中断时已确认的序号永远
    // 落不了账。用两条 lane 的慢路径源码块在真实共享 loadWorkingSetFrom 上
    // 执行：确认位必须先落缓冲、再被镜像进 workingSetFromDisk。
    const { state, sessionStates, runSlowPath } = runColdDiskHydration(runtime);
    await runSlowPath();
    assert.equal(sessionStates['cold-session'].loadedFromDisk, true, 'slow path must confirm the disk prefix on its buffer');
    assert.equal(state.workingSetFromDisk, true, 'active working set must mirror the confirmed prefix (ordinals recordable on a first-load interrupt)');
  });

  test(`${runtime}: first-load interrupt records the confirmed ordinal and replay keeps the tail in its round`, async () => {
    // 冷加载时序端到端：冷加载（真实慢路径块）→ 立即中断（真实 preserve，
    // 已确认序号落账——修复前镜像位 false 时恒为 -1）→ 权威重放（引擎前插
    // 运行时记录，下标整体 +1）→ 真实 merge 按 ordinal+锚文本双校验把尾部
    // 放回原轮：不丢弃、不错归他轮、不越过锚点轮。
    const cold = runColdDiskHydration(runtime);
    await cold.runSlowPath();
    cold.state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted answer'),
      user('second prompt', 2),
      { type: 'assistant', text: 'partial progress', html: md('partial progress'), time: '' },
    ]);
    const preserve = loadSharedPreserve(cold.shared, cold.state);
    preserve();
    const retained = cold.state.chatItems.filter(item => item.interruptedDisplayOnly === true);
    assert.equal(retained.length, 1);
    assert.equal(retained[0].afterMessageIndex, 2);
    assert.equal(retained[0].afterUserOrdinal, 1, 'confirmed prefix must let the ordinal reach the disk');
    assert.equal(retained[0].afterUserText, 'second prompt');

    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 1),
      assistant('persisted answer'),
      user('second prompt', 3),
      assistant('continuation report'),
      user('third prompt', 5),
      assistant('after'),
    ]);
    merge(retained, 0);
    const tailIndex = state.chatItems.findIndex(item => item.text === 'partial progress');
    const continuationIndex = state.chatItems.findIndex(item => item.text === 'continuation report');
    const thirdUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'third prompt');
    assert.ok(tailIndex > continuationIndex, 'confirmed-ordinal tail must survive the index shift inside its own round');
    assert.ok(tailIndex < thirdUserIndex, 'confirmed-ordinal tail must not leak past the next turn');
  });
}

// These cases pass on both lanes against the current sources; keep both legs.
for (const runtime of ['tauri', 'web']) {
  test(`${runtime}: engine-side index shift keeps the interrupted tail in its own round (position change)`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 权威重放：引擎在持久历史前部插入了 1 条不显示的运行时记录，重放下标
    // 相对发送侧整体 +1（'second prompt' 发送时 messageIndex=2，落盘为 3）。
    state.chatItems = rebuild([
      user('first prompt', 1),
      assistant('persisted answer'),
      user('second prompt', 3),
      assistant('continuation report'),
      user('third prompt', 5),
      assistant('after'),
    ]);
    const before = state.chatItems.length;
    // 数字锚 2 失配（重放里没有 messageIndex=2 的用户气泡）≠ 所属轮失效：
    // ordinal 1 + 锚文本 'second prompt' 双校验命中 → 位置变化 → 按新位置
    // 锚定，尾部保留在锚点轮内（'continuation report' 之后、'third prompt'
    // 之前），绝不丢弃、也绝不越过锚点轮追加到会话末尾。
    merge([
      marked('interrupted tail', { afterMessageIndex: 2, afterUserOrdinal: 1, afterUserText: 'second prompt' }),
    ], 0);
    assert.equal(state.chatItems.length, before + 1);
    const tailIndex = state.chatItems.findIndex(item => item.text === 'interrupted tail');
    const continuationIndex = state.chatItems.findIndex(item => item.text === 'continuation report');
    const thirdUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'third prompt');
    assert.ok(tailIndex > continuationIndex, 'retained tail must stay inside its own round');
    assert.ok(tailIndex < thirdUserIndex, 'retained tail must not leak past the next turn');
  });

  test(`${runtime}: positional range wins over identical older text (streamed copy stays in its own turn)`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('engine-normalized wording'),
      user('continue', 2),
      assistant('final report'),
    ]);
    // 数字锚命中时范围优先（既有语义不变）：范围内未命中时保持范围内 splice
    // （与 scheduled_tasks_unit 的 remoteInterruptedTurnKeepsItsDisplayPosition
    // 同语义:流式副本归属其被流式输出的轮,即便文本与更早的落盘内容相同）,
    // 绝不越过锚点轮之外追加。标记项（interruptedDisplayOnly）永远不走同键
    // 全局回退分支——range 必为对象:要么有界范围,要么哨兵丢弃。
    merge([
      marked('engine-normalized wording', { afterMessageIndex: 2, afterUserOrdinal: 1 }),
    ], 0);
    const remoteUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'continue');
    const partialIndex = state.chatItems.findIndex(item => item.type === 'assistant' && item.interruptedDisplayOnly === true);
    assert.ok(remoteUserIndex >= 0 && remoteUserIndex < partialIndex, 'retained copy must stay after its own turn bubble');
    assert.ok(state.chatItems.filter(item => item.text === 'engine-normalized wording').length >= 2);
  });

  test(`${runtime}: legit unpersisted tail inside a bounded range still splices before the next turn`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('durable head'),
      user('continue', 2),
      assistant('final report'),
    ]);
    // 未持久化的中断尾部(权威 transcript 没有同键内容):保留语义不变,
    // 落在锚点轮末尾(下一条用户气泡之前),绝不越过「continue」。
    merge([
      marked('unpersisted interrupted tail', { afterMessageIndex: 0, afterUserOrdinal: 0 }),
    ], 0);
    assert.equal(state.chatItems.length, 5);
    assert.equal(state.chatItems[2].text, 'unpersisted interrupted tail');
    assert.equal(state.chatItems[3].text, 'continue');
  });

  test(`${runtime}: verified ordinal fallback still anchors remote-admission turns (no messageIndex captured)`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('durable head'),
      user('continue', 2),
      assistant('final report'),
    ]);
    // 远端准入轮没有 messageIndex（afterMessageIndex=-1）：ordinal 兜底已
    // 升级为 ordinal+锚文本双校验——序号 0 处的用户气泡文本与锚文本一致
    // 才锚定（真实 preserve 总会记录 afterUserText），双校验通过即同一轮。
    merge([
      marked('remote-admission tail', { afterMessageIndex: -1, afterUserOrdinal: 0, afterUserText: 'first prompt' }),
    ], 0);
    assert.equal(state.chatItems.length, 5);
    assert.equal(state.chatItems[2].text, 'remote-admission tail');
  });

  test(`${runtime}: in-range key match still merges in place (drift-free retention)`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted wording', { id: 11 }),
      user('continue', 2),
      assistant('final report'),
    ]);
    merge([
      marked('persisted wording', { afterMessageIndex: 0, afterUserOrdinal: 0, afterUserText: 'first prompt' }),
    ], 0);
    assert.equal(state.chatItems.length, 4);
    assert.equal(state.chatItems[1].text, 'persisted wording');
    assert.equal(state.chatItems[1].interruptedDisplayOnly, true);
    // 范围内同键命中：原位合并保留权威条目的既有 id（不产生重复副本）。
    assert.equal(state.chatItems[1].id, 11);
  });

  test(`${runtime}: retained clones get numeric ids and the live stream id remaps onto the merged item`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('durable head', { id: 11 }),
      user('continue', 2),
      assistant('final report'),
    ]);
    // 未持久化尾部携带在途流 id=88：追加克隆的 id 必须是安全整数（夹具曾用
    // 对象当计数器导致 ++ 产出 NaN id），且 merge 返回值把在途流 id 重映射到
    // 新克隆 id，权威条目的 id 不受影响。
    const remapped = merge([
      marked('unpersisted interrupted tail', { afterMessageIndex: 0, afterUserOrdinal: 0, id: 88 }),
    ], 88);
    assert.equal(state.chatItems.length, 5);
    const tail = state.chatItems[2];
    assert.equal(tail.text, 'unpersisted interrupted tail');
    assert.ok(Number.isSafeInteger(tail.id) && tail.id > 0, `clone id must be a safe integer, got ${tail.id}`);
    assert.equal(remapped, tail.id, 'live stream id must remap onto the appended clone');
    assert.equal(state.chatItems[1].id, 11, 'authoritative items keep their own ids');

    // 范围内同键命中时，在途流 id 重映射到权威条目的既有 id。
    const { state: state2, merge: merge2 } = loadLaneMerge(runtime);
    state2.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted wording', { id: 21 }),
      user('continue', 2),
      assistant('final report'),
    ]);
    const remappedInPlace = merge2([
      marked('persisted wording', { afterMessageIndex: 0, afterUserOrdinal: 0, id: 99 }),
    ], 99);
    assert.equal(remappedInPlace, 21, 'live stream id must remap onto the authoritative item on in-place merge');
    assert.equal(state2.chatItems[1].id, 21);
  });

  test(`${runtime}: queued chip then flushed optimistic bubble — exact report event order through real preserve`, () => {
    const { state, shared, merge } = loadLaneMerge(runtime);
    const laneShared = shared.create('web', {
      state,
      pendingAssistantText: { value: '' },
      pendingAssistantBlocks: { value: [] },
    });
    const preserve = loadSharedPreserve(shared, state);
    // Phase 1（普通排队 chip）：当前轮生成中，用户发送 → 只进 queued 队列
    // （composer 上方待发 chip），不产生用户气泡、没有 messageIndex。
    state.workingSetFromDisk = true; // 已加载历史的完整视图
    state.messages = [
      { role: 'user', content: [{ type: 'text', text: 'first prompt' }] },
      { role: 'assistant', content: [{ type: 'text', text: 'persisted answer' }] },
    ];
    state.chatItems = rebuild([
      user('first prompt', 0),
      assistant('persisted answer'),
    ]);
    state.queued = [];
    state.queued.push(laneShared.makeQueuedMessage(101, 'second task', 'second task', 'second task', [], null, false));
    assert.ok(!state.chatItems.some(item => item.type === 'user' && item.text === 'second task'),
      'queued chip phase must not create a user bubble');

    // Phase 2（flushQueued → 在途发送的乐观气泡）：本轮 done 后队首出队，
    // doSendFor 以 messageIndex = state.messages.length 建气泡并推进 messages。
    const optimisticMessageIndex = state.messages.length;
    assert.equal(optimisticMessageIndex, 2);
    state.messages.push({ role: 'user', content: [{ type: 'text', text: 'second task' }] });
    state.chatItems.push(user('second task', optimisticMessageIndex));
    state.chatItems.push({ type: 'assistant', text: '', html: '', time: '', streaming: true });
    // 在途轮已流式出部分进度（html 非空才会被 preserve 标记）。
    const streamingItem = state.chatItems[state.chatItems.length - 1];
    streamingItem.text = 'partial progress';
    streamingItem.html = md('partial progress');

    // Phase 3（中断）：真实 preserve —— 排队 flush 出的乐观气泡当选锚点
    // （最后一条用户气泡），锚点带 messageIndex、序号与锚文本。
    preserve();
    const retained = state.chatItems.filter(item => item.interruptedDisplayOnly === true);
    assert.equal(retained.length, 1);
    assert.equal(retained[0].afterMessageIndex, optimisticMessageIndex);
    assert.equal(retained[0].afterUserOrdinal, 1);
    assert.equal(retained[0].afterUserText, 'second task');

    // Phase 4（另一端续轮触发权威对账）：引擎在持久历史前部插入 1 条不显示
    // 的运行时记录 → 重放下标整体 +1，数字锚 2 失配。轮次身份核验（ordinal
    // 1 + 锚文本）确认位置变化 → 尾部保留在「second task」轮内，绝不丢弃、
    // 绝不越过锚点轮。
    state.chatItems = rebuild([
      user('first prompt', 1),
      assistant('persisted answer'),
      user('second task', 3),
      assistant('continuation report'),
      user('third prompt', 5),
      assistant('after'),
    ]);
    merge(retained, 0);
    const tailIndex = state.chatItems.findIndex(item => item.text === 'partial progress');
    const continuationIndex = state.chatItems.findIndex(item => item.text === 'continuation report');
    const thirdUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'third prompt');
    assert.ok(tailIndex > continuationIndex, 'tail must survive the index shift inside its own round');
    assert.ok(tailIndex < thirdUserIndex, 'tail must not leak past the next turn');
  });

  test(`${runtime}: anchor hit and trusted ordinal agreeing on the same bubble keep position-stable retention`, () => {
    const { state, merge } = loadLaneMerge(runtime);
    // 位置稳定正例（与反例③同文碰撞形态互为对照）：重放无下标漂移，数字锚
    // 2 命中的就是第二轮气泡本身；可信序号 1 与命中气泡的用户序号一致 →
    // 下标与序号互证 → 照常保留在第二轮内（'continuation report' 之后、
    // 'third prompt' 之前），不受第一轮同文「继续」的存在影响。
    state.chatItems = rebuild([
      user('继续', 0),
      assistant('first answer'),
      user('继续', 2),
      assistant('continuation report'),
      user('third prompt', 4),
      assistant('after'),
    ]);
    merge([
      marked('round-two interrupted tail', { afterMessageIndex: 2, afterUserOrdinal: 1, afterUserText: '继续' }),
    ], 0);
    const tailIndex = state.chatItems.findIndex(item => item.text === 'round-two interrupted tail');
    const continuationIndex = state.chatItems.findIndex(item => item.text === 'continuation report');
    const thirdUserIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'third prompt');
    assert.ok(tailIndex > continuationIndex, 'agreeing evidence keeps the tail inside its own round');
    assert.ok(tailIndex < thirdUserIndex, 'agreeing evidence still bounds the tail before the next turn');
  });
}

test('shared kept-filter: empty reasoning artifacts are not retained across authority reloads', () => {
  const { shared } = loadShared();
  const kept = shared.create('tauriMain', { state: {} }).liveChatItemKeptForHydration;
  assert.equal(kept({ type: 'reasoning', text: '' }), false);
  assert.equal(kept({ type: 'reasoning', text: '   ' }), false);
  assert.equal(kept({ type: 'reasoning', text: 'actual reasoning' }), true);
  assert.equal(kept({ type: 'assistant', text: 'x', interruptedDisplayOnly: true }), true);
  assert.equal(kept({ type: 'assistant', text: 'x' }), false);
});

test('shared preserve: ordinal is gated on the confirmed history prefix, anchor text always recorded', () => {
  const { shared } = loadShared();
  const buildState = chatItems => ({
    chatItems,
    messages: [],
    workingSetFromDisk: false,
    pendingAssistantText: { value: 'pending' },
    pendingAssistantBlocks: { value: [{ type: 'text' }] },
  });

  // 局部缓冲（Web 后台首次接收远端准入，尚未加载历史）：workingSetFromDisk
  // 未确认 → ordinal 不落账（-1），锚文本照记——重放对账据此做轮次身份定位。
  const partialState = buildState([
    { type: 'user', text: 'remote background question', time: '' },
    { type: 'assistant', text: '', html: md('partial'), time: '' },
  ]);
  partialState.workingSetFromDisk = false;
  loadSharedPreserve(shared, partialState)();
  const partialRetained = partialState.chatItems.filter(item => item.interruptedDisplayOnly === true);
  assert.equal(partialRetained.length, 1);
  assert.equal(partialRetained[0].afterMessageIndex, -1);
  assert.equal(partialRetained[0].afterUserOrdinal, -1);
  assert.equal(partialRetained[0].afterUserText, 'remote background question');

  // 完整视图（workingSetFromDisk=true）：ordinal 照常落账（本地发送的气泡带
  // messageIndex，一并记录）。
  const loadedState = buildState([
    user('first', 0),
    { type: 'assistant', text: 'a', html: md('a'), time: '' },
    user('second', 2),
    { type: 'assistant', text: '', html: md('tail'), time: '' },
  ]);
  loadedState.workingSetFromDisk = true;
  loadSharedPreserve(shared, loadedState)();
  const loadedRetained = loadedState.chatItems.filter(item => item.interruptedDisplayOnly === true);
  assert.equal(loadedRetained.length, 1);
  assert.equal(loadedRetained[0].afterMessageIndex, 2);
  assert.equal(loadedRetained[0].afterUserOrdinal, 1);
  assert.equal(loadedRetained[0].afterUserText, 'second');

  // 无任何用户气泡：放弃保留（既有语义），但 pending 清空。
  const emptyState = buildState([{ type: 'assistant', text: '', html: md('x'), time: '' }]);
  loadSharedPreserve(shared, emptyState)();
  assert.ok(!emptyState.chatItems.some(item => item.interruptedDisplayOnly === true));
  assert.equal(emptyState.pendingAssistantText.value, '');
  assert.equal(emptyState.pendingAssistantBlocks.value.length, 0);
});

test('shared loadWorkingSetFrom mirrors loadedFromDisk onto the working set (prefix confirmation bit)', () => {
  const { shared } = loadShared();
  const state = {};
  const instance = shared.create('web', {
    state,
    currentStreamText: { value: '' },
    currentStreamId: { value: 0 },
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
  });
  instance.loadWorkingSetFrom({ messages: [], chatItems: [], loadedFromDisk: true });
  assert.equal(state.workingSetFromDisk, true, 'loaded buffer must confirm the shared history prefix');
  instance.loadWorkingSetFrom({ messages: [], chatItems: [] });
  assert.equal(state.workingSetFromDisk, false, 'partial background buffer must not claim the prefix');
});

test('merge slice boundaries survive CRLF checkouts (core.autocrlf=true)', () => {
  // Windows regression guard (review of 16cae390): with autocrlf checkouts the
  // LF-terminated end marker never appears in the raw text, indexOf returns -1
  // and the calculated end lands before the function start, so both lanes
  // failed with "merge slice not found" before exercising hydration. The
  // negative control below must hold on every platform for this pin to be
  // meaningful on an LF working tree like macOS.
  for (const hostPath of ['src/platform/web/bridge.js', 'src/platform/tauri/bridge/sessions.js']) {
    const lfSource = fs.readFileSync(path.join(appRoot, hostPath), 'utf8').replace(/\r\n?/g, '\n');
    const crlfSource = lfSource.replace(/\n/g, '\r\n');
    assert.equal(crlfSource.indexOf(MERGE_END_MARKER), -1,
      `${hostPath}: raw CRLF text must hide the LF-terminated end marker for this pin to hold`);
    const slice = findMergeSlice(crlfSource.replace(/\r\n?/g, '\n'), hostPath);
    assert.ok(slice.startsWith(MERGE_START_MARKER), `${hostPath}: normalized CRLF text must yield the merge function`);
    assert.ok(slice.endsWith(MERGE_END_MARKER), `${hostPath}: the slice must include the full function tail`);
    // The real disk-read path (possibly CRLF on a Windows checkout) stays green.
    assert.ok(findMergeSlice(readHostSource(hostPath), hostPath).includes('return remappedCurrentStreamId'),
      `${hostPath}: the normalized disk source must expose the merge tail`);
  }
});
