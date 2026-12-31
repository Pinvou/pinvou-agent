import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const read = (...parts) => fs.readFileSync(path.join(root, ...parts), 'utf8').replace(/\r\n/g, '\n');

// Same AST function slicing and literal-preserving comment stripping as pr940_bridge_review_fixes /
// web_bridge_pr940_review_fixes (module-private and unexported there): brace boundaries are unaffected by
// strings or comments, and early-return guards inside comments are not matched as live code.
function functionSlice(source, name) {
  const file = ts.createSourceFile('lane.js', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  const found = [];
  const visit = (node) => {
    if (ts.isFunctionDeclaration(node) && node.name && node.name.text === name) {
      found.push(source.slice(node.getStart(file), node.getEnd()));
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  assert.equal(found.length, 1, `${name} must be declared exactly once`);
  return found[0];
}

function stripSourceComments(source) {
  let out = '';
  let i = 0;
  while (i < source.length) {
    const ch = source[i];
    const next = source[i + 1];
    if (ch === '/' && next === '/') {
      while (i < source.length && source[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      i += 2;
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) i += 1;
      i += 2;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      const quote = ch;
      out += ch;
      i += 1;
      while (i < source.length) {
        out += source[i];
        if (source[i] === '\\') {
          i += 1;
          out += source[i];
        } else if (source[i] === quote) {
          i += 1;
          break;
        }
        i += 1;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

// 两份 bridge(tauri 桌面 / web)的 TTFT/TPS 无数据回退必须统一为「—」,
// 与 MonitorView.jsx 的 MonitorMetricCard(值为 — 时不渲染 unit)配套。
// 防止某一侧单独回退成字面 "0 s"/"0 tok/s" 造成桌面/网页显示漂移。
// 桌面壳化与 web 大 C 面改造后：两侧 pollMonitor 均已委托
// helpers（格式化本体在共享基座），两 lane 都钉共享基座（上游同形）——
// 单次读取即可覆盖两 lane。
const sharedBridgeSource = read('src', 'shared', 'bridge-shared-helpers.js');
// web pollMonitor 壳必须保留（转发面结构钉）。
assert.match(
  read('src', 'platform', 'web', 'bridge.js'),
  /async function pollMonitor\(\) \{ return pinvouSharedweb\(\)\.pollMonitor\(\); \}/,
  'web pollMonitor must forward to the shared cluster',
);

// pollBackendStatus 仍是两条 lane 各自声明的手抄体(round-9 review R2:仅
// 对齐语义,未单源)。钉住在飞守卫必须同时存在于两侧 —— get_backend_status
// 挂起时,10 秒间隔的重入会在慢响应上叠轮次;守卫缺失曾只发生在桌面侧。
// 仅钉赋值不够：删掉早退会退回慢响应上的叠轮询（原 bug），删掉 finally 重置
// permanently latches after the first round (live dot freezes, worse than the original bug). Match all three
// fragments only against the pollBackendStatus function-body slice with comments stripped; pin early return
// and guard assignment as the first statements, rejecting if (false) / if (false && ...) or reordered mutations.
function pollBackendStatusPinMatches(source) {
  let body;
  try {
    body = stripSourceComments(functionSlice(source, 'pollBackendStatus'));
  } catch {
    return false;
  }
  return /^\s*async function pollBackendStatus\(\)\s*\{\s*if \(backendStatusPollInFlight\) return;\s*backendStatusPollInFlight = true;/.test(body)
    && /finally\s*\{\s*backendStatusPollInFlight = false;/.test(body);
}

for (const lane of [
  ['src', 'platform', 'tauri', 'bridge', 'monitor.js'],
  ['src', 'platform', 'web', 'bridge.js'],
]) {
  const source = read(...lane);
  assert.ok(
    pollBackendStatusPinMatches(source),
    'pollBackendStatus must keep the live in-flight early return, guard assignment and finally reset (' + lane.join('/') + ')',
  );
  // Negative-control self-check: commenting out the guard (line/block), if (false), or finally reset must fail.
  const mutants = [
    source.replace('if (backendStatusPollInFlight) return;', '// if (backendStatusPollInFlight) return;'),
    source.replace('if (backendStatusPollInFlight) return;', '/* if (backendStatusPollInFlight) return; */'),
    source.replace('if (backendStatusPollInFlight) return;', 'if (false) if (backendStatusPollInFlight) return;'),
    source.replace('if (backendStatusPollInFlight) return;', 'if (false) { if (backendStatusPollInFlight) return; }'),
    source.replace('if (backendStatusPollInFlight) return;', 'if (false && backendStatusPollInFlight) return;'),
    source.replace('backendStatusPollInFlight = false;\n    }', '// backendStatusPollInFlight = false;\n    }'),
  ];
  assert.ok(mutants.every(m => m !== source), 'every self-check mutant must actually alter the lane source');
  assert.ok(
    mutants.every(m => !pollBackendStatusPinMatches(m)),
    'commented-out or if(false)-neutered guards must fail the pollBackendStatus pin',
  );
}

const TTFT_FALLBACK_PATTERN =
  /vllmTtft: sadj && sadj\.ttft_count > 0\s*\?\s*\(sadj\.ttft_sum_s \/ sadj\.ttft_count\)\.toFixed\(2\) \+ " s" : "—"/;
const TPS_FALLBACK_PATTERN =
  /vllmTps: sadj && sadj\.tps_time_s > 0\s*\?\s*\(sadj\.tps_tokens \/ sadj\.tps_time_s\)\.toFixed\(1\) \+ " tok\/s" : "—"/;

assert.match(
  sharedBridgeSource,
  TTFT_FALLBACK_PATTERN,
  'bridge TTFT 无数据必须回退为 —',
);
assert.match(
  sharedBridgeSource,
  TPS_FALLBACK_PATTERN,
  'bridge TPS 无数据必须回退为 —',
);
assert.doesNotMatch(
  sharedBridgeSource,
  /vllmTtft:[\s\S]*?toFixed\(2\) \+ " s" : "0 s"/,
  'bridge TTFT 无数据不得回退为字面 "0 s"',
);
assert.doesNotMatch(
  sharedBridgeSource,
  /vllmTps:[\s\S]*?toFixed\(1\) \+ " tok\/s" : "0 tok\/s"/,
  'bridge TPS 无数据不得回退为字面 "0 tok/s"',
);

// Exercise the shipped shared poller through both lane factories. Even a
// stale/contradictory backend snapshot must not paint an invalid target online.
const bridgeWindow = {};
vm.runInNewContext(sharedBridgeSource, { window: bridgeWindow, console });
for (const lane of ['tauriMonitor', 'web']) {
  for (const kind of ['local', 'remote', 'invalid', 'unknown', undefined]) {
    for (const status of ['ready', 'busy', 'offline', 'mismatch']) {
      for (const health of ['verified', 'unverified', 'auth_failed', undefined]) {
        const state = { settings: {}, tokens: {}, monitor: null, monitorError: null };
        const inFlight = { value: false };
        // 只断言「跑完之后守卫是 false」区分不了三种坏法：守卫根本没被置位、
        // 重置被挪出 finally、或者早退没了。所以这里同时采样 invoke 期间的守卫值。
        let guardDuringInvoke = null;
        const poller = bridgeWindow.PinvouBridgeShared.create(lane, {
          state,
          sessionStates: {},
          invoke: async () => {
            guardDuringInvoke = inFlight.value;
            return { vllm: { target_kind: kind, status, health_status: health, metrics_applicable: false } };
          },
          notify() {},
          bt: (key) => key,
          monitorBaseline: { value: null },
          clearMonitorBaseline() {},
          monitorIntervalId: { value: null },
          gpuUtilHistory: { value: [] },
          monitorPollInFlight: inFlight,
        });
        const label = `${lane}: ${kind}/${status}/${health}`;
        assert.equal(inFlight.value, false, `${label}: guard starts released`);
        await poller.pollMonitor();
        assert.equal(state.monitorError, null, `${label}: shared poller succeeds`);
        assert.equal(guardDuringInvoke, true, `${label}: the in-flight guard must be set before the invoke`);
        assert.equal(inFlight.value, false, `${label}: in-flight guard resets`);
        assert.equal(
          state.monitor._fmt.vllmOnline,
          (kind === 'local' || kind === 'remote')
            && (status === 'ready' || status === 'busy')
            && (health === 'verified' || health === undefined),
          `${label}: online needs a valid target and the existing verified ready/busy contract`,
        );
      }
    }
  }
}

// 上面那圈矩阵只覆盖成功路径，且只看得到「跑完之后守卫是 false」。下面两条补上
// 它区分不了的两件事：守卫必须真的拦住重入（置位缺失或早退缺失时第二轮会再发
// 一次 invoke），以及失败路径也必须复位（重置一旦被挪出 finally，首轮失败后守卫
// 会永久闩死，live dot 冻结）。
for (const lane of ['tauriMonitor', 'web']) {
  const makePoller = (inFlight, invoke) => bridgeWindow.PinvouBridgeShared.create(lane, {
    state: { settings: {}, tokens: {}, monitor: null, monitorError: null },
    sessionStates: {},
    invoke,
    notify() {},
    bt: (key) => key,
    monitorBaseline: { value: null },
    clearMonitorBaseline() {},
    monitorIntervalId: { value: null },
    gpuUtilHistory: { value: [] },
    monitorPollInFlight: inFlight,
  });

  {
    const inFlight = { value: false };
    let invocations = 0;
    let release;
    const gate = new Promise((resolve) => { release = resolve; });
    const poller = makePoller(inFlight, async () => {
      invocations += 1;
      await gate;
      return { vllm: { target_kind: 'local', status: 'ready', health_status: 'verified', metrics_applicable: false } };
    });
    const first = poller.pollMonitor();
    assert.equal(invocations, 1, `${lane}: the first poll must issue the invoke`);
    assert.equal(inFlight.value, true, `${lane}: the guard must be held while the poll is in flight`);
    const second = poller.pollMonitor();
    assert.equal(invocations, 1, `${lane}: a poll started while one is in flight must early-return without invoking`);
    release();
    await Promise.all([first, second]);
    assert.equal(inFlight.value, false, `${lane}: the guard must release after the in-flight poll settles`);
  }

  {
    const inFlight = { value: false };
    let guardDuringInvoke = null;
    const poller = makePoller(inFlight, async () => {
      guardDuringInvoke = inFlight.value;
      throw new Error('monitor snapshot unavailable');
    });
    await poller.pollMonitor();
    assert.equal(guardDuringInvoke, true, `${lane}: the failed poll must still take the in-flight guard`);
    assert.equal(
      inFlight.value,
      false,
      `${lane}: a failed poll must reset the guard, so the reset must live in finally`,
    );
  }
}

console.log('monitor bridge 无数据 TTFT/TPS fallback 断言通过(共享 bridge 源单次读取)');
