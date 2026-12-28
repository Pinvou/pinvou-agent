import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const source = fs.readFileSync(path.join(root, 'src/shared/render-stage-probe.js'), 'utf8');

// ── 受控时钟 ────────────────────────────────────────────────────────
// 探针的 now() 优先 performance.now()、无则退回 Date.now()。生产在浏览器里
// 永远走 performance 分支，而裸 vm 上下文没有 performance 全局——不注入的话
// 套件会静默走 Date 分支（production 分支零覆盖），且相邻语句之间的真实墙钟
// ε 会渗进阈值判定：实测 4x CPU 超订下 ε>20ms 出现 11/20000 次，足以让
// 「恰 120ms 不上报」的边界锁翻红。因此每个 loader 都装一个**不自行前进**的
// 可注入时钟：默认注入 performance 桩（覆盖生产分支），clock:'date' 时只注入
// Date 桩（覆盖回退分支）。时钟只在测试显式调用 h.clock.advance() 时前进。
const CLOCK_BASE_MS = 1000;

// 上游删除了测试缝 _liveEntry（snapshot 返回拷贝，避免暴露内部）。
// 本套件的耗时模拟需要活条目引用（t_recv/t_frame 的时钟语义无法用拷贝表达），
// 故在 vm 沙箱副本上按上游删除前的原样重建该缝：仅本沙箱持有，被测产物
// src/shared/render-stage-probe.js 本身保持无缝。
//
// 缝的锚点是**代码**（导出对象里的 snapshot 成员声明）而非文档注释：注释改写
// 不应让整套行为测试集体变红。锚点漂移时显式失败。
const SEAM_ANCHOR = '    snapshot: function () {';
const SEAM = [
  '    _liveEntry: function (sid) {',
  '      return currentBySession[sid || ""] || null;',
  '    },',
].join('\n') + '\n';

function buildSeamSource() {
  if (!source.includes(SEAM_ANCHOR)) {
    throw new Error('render-stage-probe snapshot anchor moved; the harness seam must be re-derived');
  }
  return source.replace(SEAM_ANCHOR, () => SEAM + SEAM_ANCHOR);
}

// 断言面（诚实版）：多数断言落在公开行为上——诊断流 recorded[]、snapshot()、
// rAF 句柄（rafCount/cancelled）与 document 可见性切换。但**时间戳模拟必须经
// _liveEntry 缝**直接改写/读取活条目：snapshot() 只给四舍五入后的段差，无法
// 表达「把接收时刻拨回 200ms 前」这类构造，也无法表达「条目已离开
// currentBySession」。因此本文件中所有 `entry.t_*` / `entry.finalized` /
// `entry.seq` 读取、`e.t_recv = e.t_dispatch - 120` 式手工对齐，以及
// `_liveEntry(sid) === null` 形式的收尾检查，都是有意为之的**白盒断言**（约
// 十余处），不是公开契约；其余断言是公开行为断言。
function harness({ stallRecorded = true, visibility = 'visible', record, clock = 'performance', nowMs = CLOCK_BASE_MS } = {}) {
  const recorded = [];
  // rAF 桩用「++序号发句柄 + Map 按句柄删除」的真实浏览器语义：
  // 句柄不复用、取消按身份删——按数组下标/位置删的桩会让「取消了错误回调」
  // 的实现假绿。**全文件唯一**的 loader 共用这个严格桩（早期第二个 loader 用
  // 的弱桩「push 到数组 + 空 cancel」会让取消语义假绿，已随 loader 合并移除）。
  const rafByHandle = new Map();
  let rafSeq = 0;
  const cancelled = new Set();
  let clockMs = nowMs;
  // 探针 now() 的调用计数（白盒）：finalize 在诊断可用性守卫**之后**才
  // `const t = now();` 记账节流窗口，守卫早退则不消耗这次调用。这是本文件
  // 唯一能区分「守卫在」与「守卫被删（TypeError 被 try/catch 吞掉）」的可观察
  // 面——公开行为上两者完全一致（见下方诊断不可用用例的注释）。
  let nowCalls = 0;
  const window = {
    requestAnimationFrame: fn => { const handle = ++rafSeq; rafByHandle.set(handle, fn); return handle; },
    cancelAnimationFrame: handle => { cancelled.add(handle); rafByHandle.delete(handle); },
    // 探针模块以 window 为 root（浏览器侧），诊断桩必须挂在同一对象上
    PinvouAuthoritySyncDiagnostics: stallRecorded
      ? { record: record || ((event, details) => recorded.push({ event, details })) }
      : undefined,
  };
  const listeners = {};
  const document = {
    visibilityState: visibility,
    addEventListener(name, fn) { (listeners[name] = listeners[name] || []).push(fn); },
    dispatchEvent(event) { (listeners[event.type] || []).forEach((fn) => fn(event)); },
  };
  const sandbox = { window, document, Event: class { constructor(type) { this.type = type; } } };
  if (clock === 'date') {
    // 只给 Date 桩、不给 performance：强制 now() 走回退分支。
    sandbox.Date = { now: () => { nowCalls += 1; return clockMs; } };
  } else {
    sandbox.performance = { now: () => { nowCalls += 1; return clockMs; } };
  }
  vm.createContext(sandbox);
  vm.runInContext(buildSeamSource(), sandbox, { filename: 'render-stage-probe.js' });
  return {
    probe: window.RenderStageProbe,
    recorded, cancelled, window, document: sandbox.document,
    nowCalls: () => nowCalls,
    clock: {
      now: () => clockMs,
      advance(ms) { clockMs += ms; return clockMs; },
    },
    rafCount: () => rafByHandle.size,
    rafCallbacks: () => [...rafByHandle.values()],
    takeRafs() { const fns = [...rafByHandle.values()]; rafByHandle.clear(); return fns; },
  };
}

function flushFrames(h) {
  for (const fn of h.takeRafs()) if (fn) fn();
}

test('正常速度的周期不上报', () => {
  const h = harness();
  h.probe.begin('s1');
  h.probe.markScheduled('s1');
  h.probe.markDispatched('s1');
  flushFrames(h);
  assert.equal(h.recorded.length, 0, '无卡顿不应产生诊断记录');
  assert.equal(h.probe.snapshot().length, 1);
});

test('接收→派发超阈值上报，且不含任何内容字段', () => {
  const h = harness();
  h.probe.begin('s2');
  const entry = h.probe._liveEntry('s2');
  // 手动把接收时间戳拨回 200ms 前，模拟事件到达后 JS 长时间未被调度
  entry.t_recv -= 200;
  h.probe.markScheduled('s2');
  h.probe.markDispatched('s2');
  flushFrames(h);
  assert.equal(h.recorded.length, 1);
  const { event, details } = h.recorded[0];
  assert.equal(event, 'render_stage_stall');
  assert.equal(details.session_id, 's2');
  assert.ok(details.recv_to_dispatch_ms >= 200);
  assert.ok(Number.isInteger(details.stage_seq));
  // 契约：只允许 id/序号/时间差——出现任何内容性字段即违约
  const allowed = new Set(['session_id', 'stage_seq', 'recv_to_dispatch_ms', 'dispatch_to_frame_ms']);
  for (const key of Object.keys(details)) assert.ok(allowed.has(key), `非法字段 ${key}`);
});

test('派发→帧超阈值上报（帧迟迟不来 = 呈现停滞的最强代理信号）', () => {
  const h = harness();
  h.probe.begin('s3');
  h.probe.markDispatched('s3');
  // 不 flush rAF 队列：下一帧没有发生
  const entry = h.probe._liveEntry('s3');
  entry.t_dispatch -= 300;
  flushFrames(h);
  assert.equal(h.recorded.length, 1);
  assert.ok(h.recorded[0].details.dispatch_to_frame_ms >= 300);
});

test('同 session 新周期会先收尾上一个未完结周期（缺段不误报也不静默吞）', () => {
  const h = harness();
  h.probe.begin('s4');           // 只 begin，没有 scheduled/dispatched（回调从未运行）
  h.probe.begin('s4');           // 下一周期到达
  const snap = h.probe.snapshot();
  assert.equal(snap.length, 2);
  assert.equal(snap[0].recv_to_dispatch_ms, null, '缺段记录为 null，不编造数值');
  assert.equal(h.recorded.length, 0, '缺段不算卡顿（可能只是直发路径已被取代）');
});

test('环形缓冲有界', () => {
  const h = harness();
  for (let i = 0; i < 200; i++) h.probe.begin('s5');
  assert.ok(h.probe.snapshot().length <= 64, '环形缓冲不得超过 64 条');
});

test('诊断模块不可用时探针不抛错、条目照常收尾，且在可用性守卫处早退', () => {
  // 原用例只断言 `recorded.length === 0`——而
  // stallRecorded:false 时 harness 根本没装 record 桩，recorded 永远不会被写，
  // 该断言恒真；「不抛错」又由 render-stage-probe.js:129-135 的 try/catch 保证。
  // 结果：把 :123 的可用性守卫整行删掉，30/30 照样全绿（undefined.record 抛的
  // TypeError 被 catch 吞掉）。用例名承诺的保护它一条都没验。
  //
  // 公开行为上守卫与 try/catch 确实冗余（两者都不记、不抛），所以这里补的是
  // (a) 真正会被观察到的结果：条目收尾、快照保留段值；以及
  // (b) 白盒断言：守卫必须在节流记账（`const t = now()`）之前早退。守卫被删
  //     时 finalize 会多走一次 now()，本断言变红。
  //
  // 白盒断言用**自校准**形式：同一序列在「诊断缺席」与「诊断可用」两个
  // harness 上各跑一遍，缺席那次必须恰好少一次 now()——差的正是 finalize 里
  // 节流记账的 `const t = now()`。用差值而不是绝对次数，markDispatched /
  // markFrame 将来增减 now() 调用也不会让本断言误报。
  const absent = harness({ stallRecorded: false });
  const present = harness();
  let entry = null;
  for (const h of [absent, present]) {
    h.probe.begin('s6');
    const live = h.probe._liveEntry('s6');
    live.t_recv -= 500;
    if (h === absent) entry = live;   // finalize 后 _liveEntry 返回 null，先留住引用
  }
  const absentBefore = absent.nowCalls();
  const presentBefore = present.nowCalls();
  for (const h of [absent, present]) {
    h.probe.markDispatched('s6');
    flushFrames(h);
  }
  assert.equal(absent.recorded.length, 0, '诊断不可用：无处可记');
  assert.equal(present.recorded.length, 1, '对照组：诊断可用时这条 stall 照常上报');
  assert.equal(entry.finalized, true, '条目仍须收尾');
  const snap = absent.probe.snapshot();
  assert.equal(snap[snap.length - 1].recv_to_dispatch_ms, 500,
    '收尾后段值仍留在快照里（诊断不可用只影响上报，不影响本地段量）');
  assert.equal(
    present.nowCalls() - presentBefore,
    (absent.nowCalls() - absentBefore) + 1,
    '诊断缺席时 finalize 必须早退于节流记账：少掉的那一次 now() 就是守卫拦下的',
  );
});

test('诊断模块缺席是不记录的原因：同一 stall 装上诊断后必须记录', () => {
  // 对照腿：证明上面的 0 条记录确实由「诊断模块不可用」导致，而不是
  // 这条 stall 本来就不该上报（否则上一条用例的 0 条记录同样可以是别的理由）。
  const h = harness({ stallRecorded: false });
  makeStall(h, 's6b');
  assert.equal(h.recorded.length, 0, '诊断缺席时不记录');
  const recorded = [];
  h.window.PinvouAuthoritySyncDiagnostics = { record: (event, details) => recorded.push({ event, details }) };
  makeStall(h, 's6b');
  assert.equal(recorded.length, 1, '同一条 stall 在诊断可用时必须上报');
  assert.equal(recorded[0].event, 'render_stage_stall');
});

// ── markScheduled 整段此前零行为覆盖 ──
// 把 render-stage-probe.js:235-238 的 markScheduled 整个函数体换成 no-op，30/30
// 仍全绿：t_sched 只被 :268 当作派发新鲜度参考点（freshRef）消费，而唯一碰过它
// 的用例是在 null 上做 `entry.t_sched -= 60000`——null 强制转成 -60000，同样
// 触发 5s 上界，于是「markScheduled 到底有没有跑过」在该用例里不可区分。
// 调度阶段一旦静默停章，后台条目的新鲜度参考点就从 t_sched 退化成 t_recv，
// 哪些条目被判陈旧随之改变——诊断质量回归且零信号。

test('markScheduled 盖章 t_sched，且首章有效', () => {
  const h = harness();
  h.probe.begin('sch1');
  const entry = h.probe._liveEntry('sch1');
  assert.equal(entry.t_sched, null, 'begin 不得预先盖章 t_sched');
  const tRecv = entry.t_recv;
  h.clock.advance(40);
  h.probe.markScheduled('sch1');
  assert.notEqual(entry.t_sched, null, 'markScheduled 必须盖上调度时刻');
  assert.equal(entry.t_sched, h.clock.now(), 't_sched 必须是当前时钟');
  assert.ok(entry.t_sched > tRecv, 't_sched 必须落在 t_recv 之后');
  // 首章有效：重复调用（合并帧被重新排上）不得覆盖已有调度章。
  const first = entry.t_sched;
  h.clock.advance(40);
  h.probe.markScheduled('sch1');
  assert.equal(entry.t_sched, first, 't_sched 首章有效');
  // 未知会话是 no-op，不得抛错。
  h.probe.markScheduled('no-such-session');
});

test('t_sched 兼作派发新鲜度参考点：新鲜的调度章让陈旧接收时刻的条目仍可盖章', () => {
  // 这一腿钉住 markScheduled 的**下游用途**：:268 的 freshRef 取 t_sched（缺失时
  // 才退回 t_recv）。若 markScheduled 不再盖章，freshRef 退化为 t_recv，下面这条
  // 「接收时刻已超 5s 上界、但调度章新鲜」的条目会被误判陈旧而静默收尾。
  const h = harness();
  h.probe.begin('sch2');
  const entry = h.probe._liveEntry('sch2');
  entry.t_recv -= 60000;              // 接收时刻拨回一分钟前（远超 5s 上界）
  h.probe.markScheduled('sch2');      // 但调度章是新鲜的
  assert.notEqual(entry.t_sched, null);
  h.probe.markDispatched('sch2');
  assert.notEqual(entry.t_dispatch, null,
    '新鲜的调度章必须让陈旧接收时刻的条目仍能盖章（freshRef 取 t_sched）');
});

// ── finalize 的隐藏豁免此前零覆盖 ──
// 把 :103-108 的 `document.visibilityState === "hidden" && !entry.transitionFinalized`
// 整块换成 false，30/30 全绿：隐藏期起源的条目已被 :114 的 hiddenOrigin 否决，
// 而经 visibilitychange 转变收尾的条目带 transitionFinalized、本就绕过该豁免。
// 唯一能区分的场景——**可见期起源、却在没有收到 visibilitychange 的情况下落进
// 隐藏窗口**——原先没有任何用例。下面构造这个形状。

test('可见期起源的条目在未收到 visibilitychange 的隐藏窗口内不上报（隐藏豁免腿）', () => {
  const h = harness();
  h.probe.begin('ex1');
  const entry = h.probe._liveEntry('ex1');
  assert.equal(entry.hiddenOrigin, false, '该条目必须可见期起源（否则会被 hiddenOrigin 提前否决）');
  entry.t_recv -= 500;                // recv→dispatch 超阈值
  // 窗口转为隐藏但**不派发** visibilitychange（事件在途/被合并掉）：
  // 此时没有 transitionFinalized，隐藏豁免是唯一的拦截者。
  h.document.visibilityState = 'hidden';
  h.probe.markDispatched('ex1');      // 隐藏臂：t_frame = t_dispatch，当场 finalize
  assert.equal(entry.finalized, true, '隐藏臂当场收尾');
  assert.equal(h.recorded.length, 0,
    '隐藏窗口内的时差不可信：未收到 visibilitychange 时也不得上报');
});

// ---- 隐藏窗口误报 / 上报节流 / rAF 句柄取消 ----

function makeStall(h, sid) {
  h.probe.begin(sid);
  const entry = h.probe._liveEntry(sid);
  entry.t_recv -= 500;
  h.probe.markDispatched(sid);
  flushFrames(h);
}

test('隐藏窗口不上报（定时器节流造成的假 stall 不挤占诊断队列）', () => {
  const h = harness({ visibility: 'hidden' });
  makeStall(h, 'hidden1');
  makeStall(h, 'hidden2');
  makeStall(h, 'hidden3');
  assert.equal(h.recorded.length, 0, '隐藏窗口的时差不可信，全部不上报');
  // 恢复可见后真实卡顿仍能上报
  h.document.visibilityState = 'visible';
  makeStall(h, 'hidden4');
  assert.equal(h.recorded.length, 1);
});

test('持续卡顿按会话节流：同一会话 10 秒内不重复，不同会话互不压制', () => {
  const h = harness();
  makeStall(h, 't1');
  makeStall(h, 't1');
  makeStall(h, 't1');
  assert.equal(h.recorded.length, 1, '同一会话的重复 stall 只记第一条');
  makeStall(h, 't2');
  assert.equal(h.recorded.length, 2, '另一会话的真实 stall 不被 t1 的节流压制');
});

test('节流窗口按时间戳年龄过期：环形淘汰或移出 currentBySession 均不释放未到期窗口', () => {
  const h = harness();
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '首条 stall 落账');
  assert.equal(h.probe._liveEntry('evicted'), null, 'stall 收尾后条目已移出 currentBySession');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '条目完成后同会话节流仍然有效');
  for (let i = 0; i < 64; i++) {
    h.probe.begin(`other-${i}`);
    h.probe.markDispatched(`other-${i}`);
    flushFrames(h);
  }
  assert.equal(h.probe.snapshot().length, 64, '64 个其它周期已挤掉原会话');
  assert.ok(!h.probe.snapshot().some((entry) => entry.sid === 'evicted'), '原会话确已不在环形缓冲');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '环形淘汰不释放未到期（<10s）的节流窗口');
  h.clock.advance(9999);
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '距首条落账 9999ms：即使经历环形淘汰仍处 10s 窗口内');
  h.clock.advance(1);
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 2, '距上次落账满 10000ms：窗口按时间戳到期后恢复上报');
});

test('跨会话 delta 突发淘汰环槽及活条目在 currentBySession 均不旁路 10s 节流', () => {
  const h = harness();
  makeStall(h, 'S');
  assert.equal(h.recorded.length, 1, 'S 首条 stall 落账');
  for (let i = 0; i < 65; i++) {
    h.clock.advance(2);
    h.probe.begin('B');
    h.probe.markDispatched('B');
    flushFrames(h);
  }
  assert.ok(!h.probe.snapshot().some((entry) => entry.sid === 'S'), 'B 的 65 个周期已把 S 挤出环槽');
  h.probe.begin('S');
  assert.ok(h.probe._liveEntry('S') && !h.probe._liveEntry('S').finalized, 'S 有新的未完结活条目在 currentBySession');
  h.probe._liveEntry('S').t_recv -= 500;
  h.probe.markDispatched('S');
  flushFrames(h);
  assert.equal(h.recorded.length, 1, '环槽被淘汰且 currentBySession 有活条目时，窗口内 stall 仍被压制');
  makeStall(h, 'S-other-check');
  assert.equal(h.recorded.length, 2, '跨会话对照：其它会话不受 S 节流窗口影响');
});

// 隐藏→恢复可见不再产生横跨隐藏期的假 stall——窗口隐藏瞬间收尾武装条目。
// 旧版此处的 `h.flushFrames && h.flushFrames()` 是 no-op（flushFrames
// 是模块函数而非 h 属性），「恢复可见补触发」分支从未真正执行。这里直接持有
// 武装回调并在恢复可见后手动触发——等价于无 cancelAnimationFrame 环境里仍会
// 进来的迟到回调，行为锁同时覆盖 markFrame 的 finalized 守卫。
test('窗口隐藏时收尾武装条目，恢复可见的补触发 rAF 不再量到隐藏期', () => {
  const h = harness();
  h.probe.begin('vis1');
  h.probe.markDispatched('vis1');          // rAF 已武装，尚未触发
  assert.equal(h.rafCount(), 1);
  const stale = h.rafCallbacks()[0];       // 收尾取消前先拿到回调引用
  // 窗口隐藏 → 收尾：此刻的时间差都落在可见期，未超阈值不上报
  h.document.visibilityState = 'hidden';
  h.document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(h.rafCount(), 0, '隐藏时收尾应取消武装的 rAF');
  // 恢复可见后旧 rAF 即使补触发也无效（已 finalize，不得改写段值/上报）
  h.document.visibilityState = 'visible';
  stale();
  assert.equal(h.recorded.length, 0, '正常速度周期的隐藏切换不产生假 stall');
  assert.equal(h.probe.snapshot()[0].dispatch_to_frame_ms, null,
    '迟到回调不得污染已收尾条目的段值');
});

// 流式中被下一条 begin 中止的超阈值帧等待要补报
test('supersede 中止的帧等待超阈值时补报（流式中冻结不再失测）', () => {
  const h = harness();
  h.probe.begin('sup1');
  const entry = h.probe._liveEntry('sup1');
  entry.t_recv -= 200;                      // recv→dispatch 也超
  h.probe.markDispatched('sup1');
  entry.t_dispatch -= 200;                  // 帧等待已 200ms（>120ms 阈值）
  h.probe.begin('sup1');                    // 下一 delta supersede
  assert.equal(h.recorded.length, 1, '被中止的帧等待必须上报');
  assert.ok(h.recorded[0].details.dispatch_to_frame_ms >= 200, JSON.stringify(h.recorded[0].details));
});

test('周期被下一事件收尾时，已武装的帧回调被取消（隐藏窗口 rAF 不堆积）', () => {
  const h = harness();
  h.probe.begin('leak');
  h.probe.markDispatched('leak'); // 武装了 rAF，还没触发
  assert.equal(h.rafCount(), 1);
  h.probe.begin('leak'); // 下一周期到达 → finalize 上一条 → 取消其 rAF
  assert.ok(h.cancelled.size >= 1, '收尾时调用了 cancelAnimationFrame');
  assert.equal(h.rafCount(), 0, '取消按句柄删除，无残留回调');
  const entry = h.probe._liveEntry('leak');
  assert.equal(entry.rafHandle, null, '新条目没有遗留句柄');
});


// 先章有效分支的收尾语义（多轮修订后的结论）。
// 等待**未**超阈值的二次 markDispatched（终态 notify 的正常 ~16ms
// 间隙）不 finalize、不取消刚武装的 rAF——帧腿保留，量终态提交 paint 的
// 真实呈现；等待超阈值才补章并收尾（下方补章臂测试覆盖）。
test('先章有效：等待未超阈值保留帧腿，帧回调自量 t_frame', () => {
  const h = harness();
  h.probe.begin('dbl');
  h.probe.markDispatched('dbl');
  assert.equal(h.rafCount(), 1);
  h.probe.markDispatched('dbl');          // 终态 notify 紧随（waited ≈ 0ms ≤ 120）
  assert.equal(h.rafCount(), 1, '帧腿保留：不取消刚武装的 rAF');
  assert.equal(h.cancelled.size, 0, '无取消');
  const entry = h.probe._liveEntry('dbl');
  assert.ok(entry && !entry.finalized, '条目未收尾，等帧回调落章');
  assert.equal(entry.t_frame, null, '未到补章阈值，不补 t_frame');
  flushFrames(h);                          // 终态提交 paint 的帧
  assert.equal(h.rafCount(), 0, '帧回调后清空');
  assert.ok(h.probe._liveEntry('dbl') === null || h.probe._liveEntry('dbl').finalized,
    '帧回调落章后 finalize');
  assert.equal(h.recorded.length, 0, '正常速度不上报');
  const snap = h.probe.snapshot();
  assert.ok(snap[snap.length - 1].dispatch_to_frame_ms != null,
    '帧腿保留后 dispatch→frame 有量值（原实现此段恒 null）');
});

// 行为锁：等待**超**阈值的二次 markDispatched 仍走补章+收尾臂
// （冻结中排队语义不变），补章收尾取消已武装的帧回调。
test('先章有效：等待超阈值仍补章收尾并取消 rAF', () => {
  const h = harness();
  h.probe.begin('frz');
  h.probe.markDispatched('frz');
  const fe = h.probe._liveEntry('frz');
  fe.t_recv -= 400;                        // 两章一起回拨：recv→dispatch 保持 ≈0（聚焦帧段）
  fe.t_dispatch -= 400;                    // 帧等待 400ms（>120）：解冻后的终态 notify
  h.probe.markDispatched('frz');
  assert.equal(h.rafCount(), 0, '补章臂收尾并取消 rAF');
  assert.ok(h.probe._liveEntry('frz') === null || h.probe._liveEntry('frz').finalized,
    '超阈值补章后收尾');
  assert.equal(h.recorded.length, 1, '真实冻结上报（dispatch→frame）');
});

// 打标未派发条目在其 sid 永不再 begin 时，由**其它会话**的后续
// 活动按 5s 新鲜度上界扫掉——currentBySession 不再无界滞留。先标后章窗口
// （打标后 ~16-32ms 的合法补章）不受影响（既有流式中止补报的测试覆盖）。
test('滞留打标条目经跨会话活动有界收口', () => {
  const h = harness();
  h.probe.begin('ghost');
  const ghost = h.probe._liveEntry('ghost');
  ghost.t_recv -= 60000;                   // 一分钟前（远超 5s 上界）
  h.probe.markThrottled('ghost');          // 后台终态收口：此后该 sid 不再 begin
  h.probe.begin('other');                  // 任何后续活动
  assert.ok(h.probe._liveEntry('ghost') === null || h.probe._liveEntry('ghost').finalized,
    '滞留打标条目被扫尾（原实现永远滞留到窗口隐藏）');
  // 5s 以内的打标条目不受扫尾影响（先标后章窗口）。
  h.probe.begin('fresh');
  h.probe.markThrottled('fresh');
  h.probe.begin('other2');
  const fresh = h.probe._liveEntry('fresh');
  assert.ok(fresh && !fresh.finalized, '新鲜打标条目不被误扫');
});

// 120ms 阈值的排他边界无行为锁——变异 `>` → `>=`
// 后全套件曾 21/21 假绿。两段各钉「恰 120 不上报、刚超即上报」。段差由
// **手工对齐时间戳**构造（不靠回拨+真实时钟的 ε），边界值逐毫秒精确；
// supersede 补章门读的是受控时钟（不自行前进），故也无 ε。
test('120ms 阈值边界锁：恰 120 不上报，>120 上报（两段）', () => {
  // recv→dispatch 段：盖章后把 t_recv 对齐到 t_dispatch−120（恰）/−121（超）。
  const a = harness();
  a.probe.begin('b1');
  a.probe.markDispatched('b1');
  const e1 = a.probe._liveEntry('b1');
  e1.t_recv = e1.t_dispatch - 120;
  flushFrames(a);
  assert.equal(a.recorded.length, 0, 'recv→dispatch 恰 120ms：排他语义不上报');
  const b = harness();
  b.probe.begin('b2');
  b.probe.markDispatched('b2');
  const e2 = b.probe._liveEntry('b2');
  e2.t_recv = e2.t_dispatch - 121;
  flushFrames(b);
  assert.equal(b.recorded.length, 1, 'recv→dispatch 121ms 必须上报');
  // dispatch→frame 段：armed 条目手工对齐 t_frame−t_dispatch 后经 begin-supersede
  // 收尾。supersede 的补章门读 now()−t_dispatch；受控时钟不自行前进，故
  // waited 恰为 100（无真实墙钟 ε），补章门确定不触发，段差用手工值。
  const c = harness();
  c.probe.begin('b3');
  c.probe.markDispatched('b3');
  const e3 = c.probe._liveEntry('b3');
  e3.t_dispatch -= 100;                    // waited 恰 100 < 120：supersede 不补章
  e3.t_frame = e3.t_dispatch + 120;        // dispatch→frame 恰 120
  c.probe.begin('b3');
  assert.equal(c.recorded.length, 0, 'dispatch→frame 恰 120ms：排他语义不上报');
  const d = harness();
  d.probe.begin('b4');
  d.probe.markDispatched('b4');
  const e4 = d.probe._liveEntry('b4');
  e4.t_dispatch -= 100;
  e4.t_frame = e4.t_dispatch + 121;        // 刚超
  d.probe.begin('b4');
  assert.equal(d.recorded.length, 1, 'dispatch→frame 121ms 必须上报');
  // supersede 补章门自身的边界：用受控时钟把等待精确拨到 120 / 121。
  const e = harness();
  e.probe.begin('b5');
  e.probe.markDispatched('b5');
  e.clock.advance(120);                    // 等待恰 120：排他，不补章
  e.probe.begin('b5');
  assert.equal(e.probe.snapshot().at(-2).dispatch_to_frame_ms, null,
    '等待恰 120ms 的 supersede 不得补 t_frame');
  assert.equal(e.recorded.length, 0, '等待恰 120ms 的 supersede 不上报');
  const f = harness();
  f.probe.begin('b6');
  f.probe.markDispatched('b6');
  f.clock.advance(121);                    // 等待 121：补章并上报
  f.probe.begin('b6');
  assert.equal(f.recorded.length, 1, '等待 121ms 的 supersede 必须补章并上报');
  assert.equal(f.recorded[0].details.dispatch_to_frame_ms, 121,
    '补章值等于中止时刻的等待时长（无墙钟 ε）');
});

// record 抛错不得烧掉 10s 节流窗口——诊断恢复后
// 同会话的下一条真实 stall 仍可上报。原实现只测「模块缺失」，未测「抛错」。
test('record 抛错不烧节流配额', () => {
  // 复用 harness()：同一严格 rAF 桩、同一缝构建器、同一受控时钟（早期这里
  // 另起了一个弱 rAF 桩 loader，已合并）。
  const recorded = [];
  let throwOnce = true;
  const h = harness({
    record: (event, details) => {
      if (throwOnce) { throwOnce = false; throw new Error('sink unavailable'); }
      recorded.push({ event, details });
    },
  });
  h.probe.begin('t1');
  h.probe._liveEntry('t1').t_recv -= 500;
  h.probe.markScheduled('t1');
  h.probe.markDispatched('t1');             // 第一次 stall：record 抛错
  flushFrames(h);
  assert.equal(recorded.length, 0, '抛错的那次未落账');
  h.probe.begin('t1');                      // 同会话紧接着第二条真实 stall（<10s）
  h.probe._liveEntry('t1').t_recv -= 500;
  h.probe.markScheduled('t1');
  h.probe.markDispatched('t1');
  flushFrames(h);
  assert.equal(recorded.length, 1, '抛错未烧节流配额：恢复后的 stall 照常上报');
});

// r2 P1-1 行为锁：窗口隐藏期间的 markDispatched 不武装 rAF（同步收尾），
// 恢复可见后无补触发。
test('隐藏期间的 markDispatched 不武装 rAF，恢复可见不补触发（P1-1）', () => {
  const h = harness({ visibility: 'hidden' });
  h.probe.begin('hid1');
  const entry = h.probe._liveEntry('hid1');
  entry.t_recv -= 200;
  h.probe.markDispatched('hid1');
  assert.equal(h.rafCount(), 0, '隐藏期不武装 rAF');
  h.document.visibilityState = 'visible';
  h.probe.begin('hid1');
  assert.equal(h.recorded.length, 0, '隐藏期收尾被豁免，不产假 stall');
});

// 行为锁：后台会话的陈旧条目（未派发存活数分钟）被任意 notify() 补盖
// 派发标记时，不得盖章成分钟级假 stall——静默收尾。
test('陈旧条目的 markDispatched 静默收尾，不盖章不上报', () => {
  const h = harness();
  h.probe.begin('stale1');
  h.probe.markScheduled('stale1');
  const entry = h.probe._liveEntry('stale1');
  entry.t_sched -= 60000;                 // 一分钟前武装的合并帧，publish 只标记活跃 sid
  h.probe.markDispatched('stale1');       // 数分钟后某事件路径的 notify() 补盖
  assert.equal(h.recorded.length, 0, '分钟级 recv→dispatch 是补盖伪差，不得上报');
  assert.equal(h.probe.snapshot()[0].recv_to_dispatch_ms, null, '未盖章，段差保持 null');
  assert.ok(h.probe._liveEntry('stale1') === null || h.probe._liveEntry('stale1').finalized !== false,
    '陈旧条目应已收尾');
});

// 行为锁：begin 发生在隐藏期、恢复可见后定时器腿才落地的条目，
// recv→dispatch 含浏览器 ~1s 节流伪差——豁免上报；可见期起源的同类时差仍正常上报。
test('隐藏期起源的条目恢复可见后不产节流假 stall', () => {
  const h = harness({ visibility: 'hidden' });
  h.probe.begin('hid2');                    // 隐藏期到达
  const entry = h.probe._liveEntry('hid2');
  entry.t_recv -= 1000;                     // 标准节流 ~1s 桶
  h.document.visibilityState = 'visible';   // 恢复可见，32ms 定时器腿此刻才 fire
  h.probe.markDispatched('hid2');           // 此刻可见：武装 rAF
  flushFrames(h);
  assert.equal(h.recorded.length, 0, '节流伪差不得进诊断流');
  // 对照组：可见期起源的同样时差是真实卡顿，必须照常上报
  h.probe.begin('vis2');
  h.probe._liveEntry('vis2').t_recv -= 1000;
  h.probe.markDispatched('vis2');
  flushFrames(h);
  assert.equal(h.recorded.length, 1, '可见起源不受豁免影响');
});

// 行为锁：→hidden 转变收尾的条目**必须能上报**（测量全在可见期，
// 隐藏豁免不应吞掉真 stall——用户对冻结的自然反应就是切走窗口）。
test('切走瞬间的真 stall 经转变收尾上报', () => {
  const h = harness();
  h.probe.begin('visStall');
  const entry = h.probe._liveEntry('visStall');
  entry.t_recv -= 200;                    // recv→dispatch 200ms（>120ms 阈值），全在可见期
  h.probe.markDispatched('visStall');     // 武装 rAF
  // 切走：转变收尾应补章 t_frame 并绕过隐藏豁免上报
  h.document.visibilityState = 'hidden';
  h.document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(h.recorded.length, 1, '切走时的真 stall 必须被记录');
  assert.ok(h.recorded[0].details.recv_to_dispatch_ms >= 200,
    JSON.stringify(h.recorded[0].details));
});

// 行为锁：已有 t_dispatch 的条目，主线程冻结期间排队的
// 终态 notify 解冻后二次 markDispatched——先章有效（t_dispatch 不被覆盖）+
// 补章 t_frame（dispatch→frame 段诚实覆盖冻结时长）。上一版依赖两次调用间的
// 真实墙钟差，同毫秒执行时 t_dispatch === firstDispatch 巧合为真（变异全绿的
// 空转锁）；本版把 t_recv/t_dispatch 同步回拨模拟确定性冻结，不依赖时钟。
test('冻结中排队的终态 notify：首章有效且 dispatch→frame 补章', () => {
  const h = harness();
  h.probe.begin('frozen');
  const entry = h.probe._liveEntry('frozen');
  entry.t_recv -= 100;                     // recv→dispatch ~100ms（<120，不因该段上报）
  h.probe.markDispatched('frozen');        // 首次派发章，武装 rAF
  const firstDispatch = entry.t_dispatch;
  // 主线程冻结 500ms：终态 notify 在解冻后先于迟到的 rAF 执行——等效于
  // 「此刻距首章已 500ms」（两个旧章同步回拨，两段关系不变）。
  entry.t_recv -= 500;
  entry.t_dispatch -= 500;
  h.probe.markDispatched('frozen');        // 二次（终态 notify 路径）
  assert.equal(entry.t_dispatch, firstDispatch - 500,
    't_dispatch 首章值不被重章覆盖');
  assert.equal(h.recorded.length, 1, '真实冻结必须产出记录（不补章则是零记录）');
  const details = h.recorded[0].details;
  assert.ok(details.recv_to_dispatch_ms < 200,
    `recv→dispatch 保持在首章量级（~100ms），不被重章拉长：${JSON.stringify(details)}`);
  assert.ok(details.dispatch_to_frame_ms >= 500,
    `dispatch→frame 覆盖冻结时长：${JSON.stringify(details)}`);
});

// 武装条目（已派发、帧未回）等待超阈值后切走——转变收尾的补章分支
// （waited>120ms 时 t_frame=now）此前无测试覆盖（既有 visStall 用例 waited≈0
// 触不到该分支）。
test('武装条目帧等待超阈值后切走：dispatch→frame 经转变收尾上报', () => {
  const h = harness();
  h.probe.begin('armed');
  const entry = h.probe._liveEntry('armed');
  h.probe.markDispatched('armed');         // 武装 rAF，帧未回
  entry.t_recv -= 490;                     // recv→dispatch 段保持 <120（聚焦帧段）
  entry.t_dispatch -= 490;                 // 帧等待 490ms（>120ms 阈值）
  h.document.visibilityState = 'hidden';
  h.document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(h.recorded.length, 1, '武装条目的帧等待必须经转变收尾上报');
  assert.ok(h.recorded[0].details.dispatch_to_frame_ms >= 490,
    JSON.stringify(h.recorded[0].details));
});

// markThrottled 只对**未盖章**条目生效——已盖章（publish 已跑、React
// 状态已更新）的条目处于「等下一帧」段，它的 dispatch→frame 量的是真实渲染/
// 冻结。迟到的节流标记（流中切走/冻结跨帧/多会话流三几何，受控时钟亲证）
// 若能打到已盖章条目，真实冻结被 finalize 的 veto 吞掉、零记录。删掉
// `entry.t_dispatch == null` 守卫此测试必红。
test('已盖章条目的真实冻结不得被迟到的 markThrottled 吞掉', () => {
  const h = harness();
  h.probe.begin('fg');
  const entry = h.probe._liveEntry('fg');
  h.probe.markScheduled('fg');
  h.probe.markDispatched('fg');           // publish 已跑，条目在等下一帧
  entry.t_recv -= 490;                    // recv→dispatch 段保持 <120（聚焦帧段）
  entry.t_dispatch -= 964;                // 帧等待 964ms 真实冻结（实测值）
  h.probe.markThrottled('fg');            // 迟到的节流标记不得否决已盖章条目
  flushFrames(h);
  assert.equal(h.recorded.length, 1,
    '已盖章条目的 dispatch→frame 真实冻结必须上报（无守卫时被 throttledOrigin veto 吞掉）');
  assert.ok(h.recorded[0].details.dispatch_to_frame_ms >= 490,
    JSON.stringify(h.recorded[0].details));
});

// 对照臂：未盖章条目打节流标记的既有语义不受守卫影响。
test('对照：未盖章条目的节流标记照常抑制上报', () => {
  const h = harness();
  h.probe.begin('bg');
  h.probe._liveEntry('bg').t_recv -= 1032;
  h.probe.markThrottled('bg');            // 此刻 t_dispatch 仍为 null → 照常生效
  h.probe.markScheduled('bg');
  h.probe.markDispatched('bg');
  flushFrames(h);
  assert.equal(h.recorded.length, 0, '未盖章条目的节流抑制语义不变');
});

// 后台预览腿（1s 合并节流）的条目打了 throttledOrigin 标记后
// finalize 不上报——节流不是冻结，节律性假信号（每会话每 10s 一条 ~1032ms）
// 会支配诊断流。snapshot 仍保留段差可查。
test('后台预览腿节流条目不上报但保留 snapshot', () => {
  const h = harness();
  h.probe.begin('bg');
  const entry = h.probe._liveEntry('bg');
  entry.t_recv -= 1032;                    // 后台 1s 预览腿量级（受控时钟实测 ~1032ms）
  h.probe.markThrottled('bg');
  h.probe.markScheduled('bg');
  h.probe.markDispatched('bg');
  flushFrames(h);
  assert.equal(h.recorded.length, 0, '应用自己的合并节流不是冻结，不进诊断流');
  const snap = h.probe.snapshot();
  assert.ok(snap.length > 0 && snap[snap.length - 1].recv_to_dispatch_ms >= 1032,
    'snapshot 仍可查段差（只拦上报，不拦观测）');
  // 对照组：同样时差、无节流标记 → 是真实卡顿，必须照常上报
  h.probe.begin('fg');
  h.probe._liveEntry('fg').t_recv -= 1032;
  h.probe.markScheduled('fg');
  h.probe.markDispatched('fg');
  flushFrames(h);
  assert.equal(h.recorded.length, 1, '无节流标记的同类时差是真实卡顿，必须上报');
});

// ── 变异空转补锁：以下四条此前无任何断言能翻红 ──────────────
// M-hidden-finalize：隐藏臂 markDispatched 删掉 finalize → 条目滞留
// M-hidden-tframe：  隐藏臂删掉 t_frame=t_dispatch → dispatch→frame 恒 null
// M-seq：            seq 从不递增 → 诊断 stage_seq 无法定位周期
// M-vis-direction：  visibilitychange 去掉 →hidden 方向守卫 → 恢复可见误收尾

test('隐藏臂 markDispatched 必须当场 finalize 并把 t_frame 盖成 t_dispatch', () => {
  const h = harness({ visibility: 'hidden' });
  h.probe.begin('hidFin');
  h.probe.markDispatched('hidFin');
  assert.equal(h.rafCount(), 0, '隐藏期不武装 rAF');
  // 白盒（缝）：隐藏臂必须同步收尾，条目移出 currentBySession——只删 finalize
  // 的话条目会一直滞留到该 sid 下次 begin 或窗口切换。
  assert.equal(h.probe._liveEntry('hidFin'), null,
    '隐藏臂的 markDispatched 必须当场 finalize（条目移出 currentBySession）');
  const snap = h.probe.snapshot();
  assert.equal(snap.at(-1).dispatch_to_frame_ms, 0,
    '隐藏臂必须把 t_frame 盖成 t_dispatch（段差 0，而不是 null）');
  assert.equal(snap.at(-1).recv_to_dispatch_ms, 0);
});

test('stage_seq 逐周期递增，且诊断记录的 stage_seq 与 snapshot 中该周期一致', () => {
  const h = harness();
  h.probe.begin('sqA');
  assert.equal(h.probe.snapshot().at(-1).seq, 1, '第一个周期的 stage_seq 从 1 起');
  h.probe.begin('sqB');
  assert.equal(h.probe.snapshot().at(-1).seq, 2, '跨会话新周期必须递增序号');
  h.probe.begin('sqA');
  assert.equal(h.probe.snapshot().at(-1).seq, 3, '同会话新周期继续递增（不复用旧序号）');
  // 上报的 stage_seq 必须就是该 stall 周期在 snapshot 里的序号——序号不递增时
  // 诊断流无法把一条记录对应回具体周期。
  const g = harness();
  g.probe.begin('sqC');
  g.probe._liveEntry('sqC').t_recv -= 500;
  g.probe.markDispatched('sqC');
  flushFrames(g);
  assert.equal(g.recorded.length, 1);
  assert.equal(g.recorded[0].details.stage_seq, g.probe.snapshot().at(-1).seq,
    '诊断记录的 stage_seq 必须与该周期在 snapshot 中的序号一致');
});

test('恢复可见的 visibilitychange 不得收尾武装条目（只有 →hidden 才收尾）', () => {
  const h = harness();
  h.probe.begin('dirGuard');
  h.probe.markDispatched('dirGuard');       // 武装 rAF，帧未回
  assert.equal(h.rafCount(), 1);
  h.document.visibilityState = 'visible';
  h.document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(h.rafCount(), 1, '→visible 转变不得取消武装的 rAF');
  const entry = h.probe._liveEntry('dirGuard');
  assert.ok(entry && !entry.finalized,
    '→visible 转变不得收尾条目（方向守卫：只有 →hidden 才收尾）');
  flushFrames(h);
  assert.equal(h.probe.snapshot().at(-1).dispatch_to_frame_ms, 0,
    '帧腿照常落章：→visible 不得影响 dispatch→frame 段');
});

// ── now() 回退分支覆盖 ────────────────────────────────────────────────
// 沙箱不给 performance、只给受控 Date 桩，强制走 Date.now() 分支（生产走
// performance 分支，由默认 harness 覆盖）。时间戳断言直接证明分支来源。
test('无 performance 全局时 now() 退回 Date.now()，阈值语义不变', () => {
  const h = harness({ clock: 'date', nowMs: 777000 });
  h.probe.begin('dt');
  // 白盒（缝）：沙箱内无 performance，t_recv 必须等于注入的 Date 桩值。
  assert.equal(h.probe._liveEntry('dt').t_recv, 777000,
    '无 performance 全局时 now() 必须退回注入的 Date.now()');
  h.probe.markDispatched('dt');
  assert.equal(h.probe._liveEntry('dt').t_dispatch, 777000);
  const a = harness({ clock: 'date' });
  a.probe.begin('dtA');
  a.probe.markDispatched('dtA');
  a.probe._liveEntry('dtA').t_recv = a.probe._liveEntry('dtA').t_dispatch - 120;
  flushFrames(a);
  assert.equal(a.recorded.length, 0, 'Date 分支：recv→dispatch 恰 120ms 不上报');
  const b = harness({ clock: 'date' });
  b.probe.begin('dtB');
  b.probe.markDispatched('dtB');
  b.probe._liveEntry('dtB').t_recv = b.probe._liveEntry('dtB').t_dispatch - 121;
  flushFrames(b);
  assert.equal(b.recorded.length, 1, 'Date 分支：recv→dispatch 121ms 必须上报');
});

// ── 10s 节流窗口的到期侧（受控时钟精确拨秒）────────────────────────────
// 既有节流用例只钉「窗口内不重复」，窗口到期后能否恢复上报无断言——把
// STALL_RECORD_MIN_INTERVAL_MS 改成 Infinity 也能全绿。
test('同会话节流窗口恰 10s：9999ms 内不重复，10000ms 到期恢复上报', () => {
  const h = harness();
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '首条 stall 落账');
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '10s 窗口内同会话不重复上报');
  h.clock.advance(9999);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '距上次落账 9999ms：仍在窗口内');
  h.clock.advance(1);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 2, '距上次落账 10000ms：窗口到期，同会话恢复上报');
});
