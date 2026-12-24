// Contract: a desktop bridge feature that writes bridge-state fields must be
// wired through the whole chain, or the feature is dead at runtime:
//
//   bridge/<feature>.js writes state.<field>
//     -> STATE_SLICE_FIELDS declares the domain with those fields
//        (snapshotStateSlice throws on unknown domains)
//     -> APP_BRIDGE_STATE_DOMAINS subscribes the domain in the app
//        (useBridgeState never surfaces unsubscribed domains)
//
// The projects feature shipped the feature file without either registration
// and every lane stayed green — this file locks the mapping so that cannot
// recur. Source-regex based on purpose: the constants live in classic scripts
// (bridge.js) and the app bundle (main.jsx) with no module boundary to import.
//
// Scope note: older features still write ephemeral fields that no slice
// declares (state.activeTurnTimelineId, state.modeLane, state.modeDefaults,
// state.pendingDraftMultiAgent, state.pinvouSceneEvents, state.steeredMessages,
// state.remoteControl in updater.js). None of them is consumed through
// state.getMany today; registering or removing them is its own cleanup, not
// silently bundled here.
import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

import { desktopOnlyBridgeDomains } from './bridge_domain_contract.mjs';
import { parseSliceFields } from './bridge_slice_fields.mjs';

const read = (relative) =>
  readFileSync(new URL(`../src/${relative}`, import.meta.url), 'utf8').replace(/\r\n/g, '\n');

function parseAppDomains(source) {
  const match = source.match(/const APP_BRIDGE_STATE_DOMAINS = \[([^\]]*)\]/);
  assert.ok(match, 'APP_BRIDGE_STATE_DOMAINS not found in main.jsx');
  return match[1]
    .split(',')
    .map((domain) => domain.trim().replace(/^'|'$/g, ''))
    .filter(Boolean);
}

// STATE_SLICE_FIELDS 收敛为 shared/bridge-shared-helpers.js 的单一
// 常量（root.PinvouBridgeShared.STATE_SLICE_FIELDS），两条 lane 都只消费它。
// 这里锁定：共享表与 app 订阅列表同步、两条 lane 确实消费共享表、且 lane 文件
// 不再各自维护会漂移的本地副本。
test('STATE_SLICE_FIELDS domains and app subscription domains match', () => {
  const shared = read('shared/bridge-shared-helpers.js');
  const tauriBridge = read('platform/tauri/bridge.js');
  const webAdapter = read('platform/web/bridge/domain-adapter.js');
  const sliceDomains = Object.keys(parseSliceFields(shared));
  const appDomains = parseAppDomains(read('app/main.jsx'));
  assert.ok(
    tauriBridge.includes('window.PinvouBridgeShared.STATE_SLICE_FIELDS') &&
      !/const STATE_SLICE_FIELDS = \{/.test(tauriBridge),
    'tauri bridge.js must consume the shared STATE_SLICE_FIELDS (no local copy)',
  );
  assert.ok(
    webAdapter.includes('window.PinvouBridgeShared.STATE_SLICE_FIELDS') &&
      !/const fields = \{/.test(webAdapter),
    'web domain-adapter.js must consume the shared STATE_SLICE_FIELDS (no local copy)',
  );
  assert.deepEqual(
    [...appDomains].sort((a, b) => a.localeCompare(b)),
    [...sliceDomains].sort((a, b) => a.localeCompare(b)),
    'every subscribed domain must be registered in STATE_SLICE_FIELDS and vice versa',
  );
});

test('parseSliceFields matches runtime under commented-out domains and single quotes', () => {
  const shared = read('shared/bridge-shared-helpers.js');
  const start = shared.indexOf('  const STATE_SLICE_FIELDS = {');
  const end = shared.indexOf('\n  };', start);
  assert.ok(start >= 0 && end > start, 'STATE_SLICE_FIELDS literal slice must be found');
  const literalBlock = shared.slice(start, end + '\n  };'.length);
  const evaluated = (source) =>
    JSON.parse(JSON.stringify(vm.runInNewContext(`${source}\nSTATE_SLICE_FIELDS`, {})));

  assert.deepEqual(parseSliceFields(literalBlock), evaluated(literalBlock));

  for (const [label, transform] of [
    ['line comment', (block) => block.replace(/^(\s*)projects: \[.*$/m, '$1// projects: ["projectsList"],')],
    ['block comment', (block) => block.replace(/^(\s*)projects: \[.*$/m, '$1/* projects: ["projectsList"], */')],
  ]) {
    const decoy = transform(literalBlock);
    const runtime = evaluated(decoy);
    const parsed = parseSliceFields(decoy);
    assert.equal(runtime.projects, undefined, `${label}: runtime must drop commented-out projects`);
    assert.deepEqual(parsed, runtime, `${label}: parser must match evaluated STATE_SLICE_FIELDS`);
    assert.ok(Object.keys(parsed).length > 5, `${label}: remaining domains must still parse`);
  }

  const quoted = [
    'const STATE_SLICE_FIELDS = {',
    "  'projects': ['projectsList', 'url//keep', \"quote\\\"inside\"], // trailing comment",
    '  /* knowledge: ["kb"], */',
    '  // chat: ["chatItems"],',
    '};',
  ].join('\n');
  assert.deepEqual(parseSliceFields(quoted), evaluated(quoted));
  assert.deepEqual(parseSliceFields(quoted).projects, ['projectsList', 'url//keep', 'quote"inside']);
});

test('projects domain is fully wired (feature -> slice -> app)', () => {
  const feature = read('platform/tauri/bridge/projects.js');
  const sliceFields = parseSliceFields(read('shared/bridge-shared-helpers.js'));
  const appDomains = parseAppDomains(read('app/main.jsx'));

  assert.ok(
    feature.includes('state.projectsList'),
    'projects feature must publish its snapshot on state.projectsList',
  );
  const featureWrites = [...feature.matchAll(/state\.(\w+)\s*=/g)].map((entry) => entry[1]);
  // The contract is "the feature writes only fields its domain DECLARES" —
  // judged against STATE_SLICE_FIELDS.projects (the declaration this test
  // itself verifies below), not a second hardcoded copy that would silently
  // drift from it (round-36: projectsAssignmentDegradedAt joined the
  // declared domain for the degraded create-channel notice).
  for (const written of new Set(featureWrites)) {
    assert.ok(
      sliceFields.projects.includes(written),
      `projects feature must only write the fields its domain declares (state.${written} is not declared)`,
    );
  }
  assert.ok(
    featureWrites.includes('projectsList'),
    'projects feature must publish its snapshot on state.projectsList',
  );
  assert.ok(
    sliceFields.projects.includes('projectsList'),
    'STATE_SLICE_FIELDS.projects must declare projectsList',
  );
  assert.ok(
    appDomains.includes('projects'),
    'APP_BRIDGE_STATE_DOMAINS must subscribe the projects domain',
  );
});

// Web 端的 fields 注册表与桌面订阅列表必须同步:否则 web 启动期
// getMany(APP_BRIDGE_STATE_DOMAINS) 抛 "Unknown Tauri bridge state slice",
// 整个 WebUI 冒烟超时(#448 的根因,栈内所有 PR 的 frontend-test 全红)。
//
// 注册表收敛之后 web 不再有本地 fields 表：两条 lane 都直接消费
// shared/bridge-shared-helpers.js 的同一份 STATE_SLICE_FIELDS（上面的
// "STATE_SLICE_FIELDS domains and app subscription domains match" 用例已钉住
// 两条 lane 都引用共享常量、且都不保留本地副本）。
//
// 因此本用例**不再**自带一份 parseWebFields：它曾是 parseSliceFields 的逐字节
// 副本，两边对同一份源码解析出的结果必然相同，于是 "web 桩字段必须与桌面切片
// 逐键一致" 的 deepEqual 是在拿同一个对象和自己比——一个恒真的断言，解析逻辑
// 漂移时也不会翻红。单一真相源是 tests/bridge_slice_fields.mjs；web 的覆盖面
// 由「订阅域必须在共享表里」+「web 桥必须真的播种每个字段」两条真断言锁定。

test('web domain-adapter fields registry covers every subscribed domain', () => {
  const appDomains = parseAppDomains(read('app/main.jsx'));
  const sliceFields = parseSliceFields(read('shared/bridge-shared-helpers.js'));
  const webBridge = read('platform/web/bridge.js');
  const missing = appDomains.filter((domain) => !sliceFields[domain]);
  assert.deepEqual(
    missing,
    [],
    `web fields registry must cover every APP_BRIDGE_STATE_DOMAINS entry: ${missing.join(', ')}`,
  );
  // 桌面专属域(projects)在 Web 上挂空桩。桩字段必须与桌面切片逐键一致——
  // 少一个键,该字段读取就是静默 undefined(只能靠消费侧防御兜底,finding 23);
  // 字段集取自契约模块而非手维护清单,避免与 bridge_domain_contract 漂移
  // (finding 21)。multiAgent 这类无状态切片的桌面专属域不在此约束内。
  // 其它双端域允许字段差异(web 刻意省略桌面专属字段),播种由
  // web_bridge_domain_contract 另行覆盖,不重复。
  const stubbed = desktopOnlyBridgeDomains.filter((domain) => appDomains.includes(domain));
  assert.ok(stubbed.length > 0, 'expected at least one subscribed desktop-only domain to lock');
  for (const domain of stubbed) {
    const declared = sliceFields[domain] || [];
    assert.ok(
      declared.length > 0,
      `web stub for desktop-only domain "${domain}" must declare its fields (empty list vacuates the seed check)`,
    );
    for (const field of declared) {
      // 行首锚定,避免子串匹配命中注释。
      assert.ok(
        new RegExp(`^\\s+${field}:`, 'm').test(webBridge),
        `web bridge state must seed field "${field}" for desktop-only domain "${domain}"`,
      );
    }
  }
  // projects 桩必须与桌面快照同形 { projects, assignments, loadedAt }
  // (tauri/bridge/projects.js),分组直接读 .projects/.assignments。
  // Brace-counting extraction (a regex would stop at the inner closing brace
  // of assignments: {}, finding 43).
  const seedAt = webBridge.indexOf('projectsList:');
  assert.ok(seedAt >= 0, 'web bridge must seed projectsList');
  const seedOpen = webBridge.indexOf('{', seedAt);
  assert.ok(seedOpen > seedAt, 'projectsList must seed an object (desktop snapshot shape)');
  let depth = 0;
  let seedEnd = seedOpen;
  for (; seedEnd < webBridge.length; seedEnd += 1) {
    if (webBridge[seedEnd] === '{') depth += 1;
    if (webBridge[seedEnd] === '}') {
      depth -= 1;
      if (depth === 0) break;
    }
  }
  const projectsSeed = webBridge.slice(seedOpen, seedEnd);
  for (const key of ['projects', 'assignments', 'loadedAt']) {
    assert.ok(
      new RegExp(`${key}:`).test(projectsSeed),
      `projectsList stub must carry "${key}" like the desktop snapshot`,
    );
  }
});
