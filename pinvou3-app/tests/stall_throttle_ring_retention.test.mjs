// 10s 卡顿节流窗口的保留口径（sweepStaleThrottled）。
//
// 节流窗口 lastStallRecordAt 的清理曾挂在 currentBySession 上：条目 finalize
// 时即从 currentBySession 删除，于是同一会话的下一次 begin 会在 finalize 之后
// 立刻清掉节流窗口，持续卡顿的会话按每个流周期重复落账，挤占有界诊断流——
// 正是节流要阻止的正反馈。现口径：窗口保留到 sid 被环形缓冲淘汰为止。
//
// 沙箱以不自行前进的可注入时钟驱动、window 为根、诊断桩挂同一对象；
// 活条目缝仅本沙箱持有，被测产物保持无缝。
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const source = fs.readFileSync(path.join(root, 'src/shared/render-stage-probe.js'), 'utf8');

const CLOCK_BASE_MS = 1000;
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

function harness({ nowMs = CLOCK_BASE_MS } = {}) {
  const recorded = [];
  const rafByHandle = new Map();
  let rafSeq = 0;
  let clockMs = nowMs;
  const window = {
    requestAnimationFrame: fn => { const handle = ++rafSeq; rafByHandle.set(handle, fn); return handle; },
    cancelAnimationFrame: handle => { rafByHandle.delete(handle); },
    PinvouAuthoritySyncDiagnostics: { record: (event, details) => recorded.push({ event, details }) },
  };
  const document = {
    visibilityState: 'visible',
    addEventListener() {},
    dispatchEvent() {},
  };
  const sandbox = { window, document, Event: class { constructor(type) { this.type = type; } } };
  sandbox.performance = { now: () => clockMs };
  vm.createContext(sandbox);
  vm.runInContext(buildSeamSource(), sandbox, { filename: 'render-stage-probe.js' });
  return {
    probe: window.RenderStageProbe,
    recorded,
    clock: {
      now: () => clockMs,
      advance(ms) { clockMs += ms; return clockMs; },
    },
    rafCallbacks: () => [...rafByHandle.values()],
    takeRafs() { const fns = [...rafByHandle.values()]; rafByHandle.clear(); return fns; },
  };
}

function flushFrames(h) {
  for (const fn of h.takeRafs()) if (fn) fn();
}

function makeStall(h, sid) {
  h.probe.begin(sid);
  const entry = h.probe._liveEntry(sid);
  entry.t_recv -= 500;
  h.probe.markDispatched(sid);
  flushFrames(h);
}

test('条目完成后同会话 10s 节流仍然有效', () => {
  const h = harness();
  makeStall(h, 'retained');
  assert.equal(h.recorded.length, 1, '首条 stall 落账');
  makeStall(h, 'retained');
  assert.equal(h.recorded.length, 1, '条目已离开 currentBySession，节流窗口必须保留');
});

test('会话被环形缓冲淘汰后节流记录一并释放', () => {
  const h = harness();
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '首条 stall 落账');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '完成后窗口保留');
  for (let i = 0; i < 64; i++) {
    h.probe.begin(`other-${i}`);
    h.probe.markDispatched(`other-${i}`);
    flushFrames(h);
  }
  assert.equal(h.probe.snapshot().length, 64, '64 个其它周期已挤掉原会话');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 2, '环形淘汰后窗口释放，恢复上报');
});

test('同会话节流窗口恰 10s：9999ms 内不重复，10000ms 到期恢复上报', () => {
  const h = harness();
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '首条 stall 落账');
  h.clock.advance(9999);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '距上次落账 9999ms：仍在窗口内');
  h.clock.advance(1);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 2, '距上次落账 10000ms：窗口到期，恢复上报');
});

test('不同 sid 的节流窗口互不清除，且不按最新或最老单个槽位裁剪', () => {
  const h = harness();
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, 'A、B 各自独立首条落账');
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, 'A、B 在各自 10s 窗口内均被抑制');

  // 非卡顿会话 C 反复 begin：B 的窗口不能因 A 的 begin 被清（A 也不是环首或最新槽位）。
  for (let i = 0; i < 10; i++) {
    h.probe.begin(`C-${i}`);
    h.probe.markDispatched(`C-${i}`);
    flushFrames(h);
  }
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, '非卡顿会话活动不清除仍在环内的 A/B 节流窗口');
  assert.deepEqual(h.recorded.map(r => r.details.session_id), ['A', 'B'], '落账记录保持按会话归属');
});

test('环形满 64 且原会话仍占槽位时节流保留，全部槽位淘汰后才释放', () => {
  const h = harness();
  makeStall(h, 'evicted');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'evicted 首条落账、第二条窗口内抑制');

  // 2 个 evicted + 62 个其它 sid = 恰好 64 槽：evicted 仍在环首位置，尚未被淘汰。
  for (let i = 0; i < 62; i++) {
    h.probe.begin(`o-${i}`);
    h.probe.markDispatched(`o-${i}`);
    flushFrames(h);
  }
  assert.equal(h.probe.snapshot().length, 64, '环形恰满 64 槽');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, '满 64 槽但 evicted 未出环时窗口仍保留（不得因环满清空）');

  // 上一步又推入 1 个 evicted；再推 64 个全新 sid 后所有 evicted 条目均已出环。
  for (let i = 0; i < 64; i++) {
    h.probe.begin(`p-${i}`);
    h.probe.markDispatched(`p-${i}`);
    flushFrames(h);
  }
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 2, '全部槽位被淘汰后窗口释放，恢复上报');
});
