/**
 * 同类竞态回归测试（PR #250 审计 → #260 settings 域）：
 * 陈旧读取覆盖 / await 后写入漂移——修复后的行为快照。
 * Covers model-list loading in the tauri settings feature.
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const readUtf8Lf = (file, encoding) => fs.readFileSync(file, encoding).replace(/\r\n/g, '\n');
const bridgeDir = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge');

/** 通用 feature 装载器：vm 加载 IIFE(window) 形态的桥 feature 文件。 */
function loadFeature(fileName, state, contextOverrides) {
  const root = {};
  const src = readUtf8Lf(path.join(bridgeDir, fileName), 'utf8');
  vm.runInNewContext(readUtf8Lf(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8') + '\n' + src, {
    window: root,
    globalThis: root,
    setTimeout,
    clearTimeout,
  });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__[fileName.replace('.js', '')];
  const deferreds = {};
  const calls = { invoke: [] };
  const api = factory(Object.assign({
    state,
    notify() { calls.notify = (calls.notify || 0) + 1; },
    bt(key) { return key; },
    addSystemItem() {},
    addChatItem() {},
    timeStr() { return ''; },
    // eslint-disable-next-line no-unused-vars -- test stub / deferred assignment kept
    invoke(name, args) {
      calls.invoke.push(name);
      if (deferreds[name] && deferreds[name].promise) return deferreds[name].promise;
      return Promise.resolve({});
    },
  }, contextOverrides || {}));
  return {
    api,
    state,
    calls,
    defer(name) {
      // 每次创建全新对象：同一 invoke 名的第二次 defer 不得覆盖第一次的
      // resolve（否则旧 promise 永远无人 resolve → 测试挂起）。
      const d = {};
      d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
      deferreds[name] = d;
      return d;
    },
  };
}

// ── settings.js: loadModels ─────────────────────────────────────────

function loadSettingsFeature() {
  const state = { settings: {} };
  return loadFeature('settings.js', state, { listen() {} });
}

test('loadModels 后发者胜（旧列表不得覆盖新列表）', async () => {
  const rt = loadSettingsFeature();
  const d1 = rt.defer('list_models');
  const p1 = rt.api.loadModels();                    // 加载 1（序号 1）
  const d2 = rt.defer('list_models');
  const p2 = rt.api.loadModels();                    // 加载 2（序号 2）
  d1.resolve({ models: [{ id: 'old' }], active_model_id: 'old' }); // 旧响应
  await p1;
  assert.equal(rt.state.savedModels, undefined, '陈旧列表不得写入');
  assert.equal(rt.state.activeModelId, undefined, '陈旧 activeModelId 不得写入');
  d2.resolve({ models: [{ id: 'new' }], active_model_id: 'new' }); // 新响应
  await p2;
  assert.equal(rt.state.savedModels[0].id, 'new', '新列表正常写入');
  assert.equal(rt.state.activeModelId, 'new', '新 activeModelId 正常写入');
});

test('loadModels 陈旧失败不覆盖（后发者胜同样适用于 catch 分支）', async () => {
  const rt = loadSettingsFeature();
  const d1 = rt.defer('list_models');
  const p1 = rt.api.loadModels();                    // 加载 1（序号 1）
  const d2 = rt.defer('list_models');
  const p2 = rt.api.loadModels();                    // 加载 2（序号 2）
  d2.resolve({ models: [{ id: 'new' }], active_model_id: 'new' }); // 新响应先落地
  await p2;
  assert.equal(rt.state.savedModels[0].id, 'new', '新列表正常写入');
  d1.reject(new Error('stale network failure'));     // 旧请求后失败
  await p1.catch(function () { /* 已知 reject */ });
  assert.equal(rt.state.savedModels[0].id, 'new', '陈旧失败不得清空新列表');
  assert.equal(rt.state.activeModelId, 'new', '陈旧失败不得覆盖 activeModelId');
  assert.notEqual(rt.state.modelsListLoadFailed, true, '陈旧失败不得置失败标记');
});

// Failure marker (review P2, Edge reproduced one identity under two ids):
// the catch arm sets modelsListLoadFailed while clearing the list, so the
// SettingsView saved-identity guards can tell the empty list handed over by
// a failed read from a genuinely empty one; the next successful read clears
// it and a real deletion's refresh thaws the guards as usual.
test('loadModels sets the failure marker, the next successful read clears it', async () => {
  const rt = loadSettingsFeature();
  assert.notEqual(rt.state.modelsListLoadFailed, true, '初始无失败标记');
  const d1 = rt.defer('list_models');
  const p1 = rt.api.loadModels();
  d1.reject(new Error('fresh read failure'));        // 当次失败(序号仍最新)
  await p1.catch(function () { /* 已知 reject */ });
  assert.equal(rt.state.savedModels.length, 0, '失败清空列表(展示语义不变)');
  assert.equal(rt.state.modelsListLoadFailed, true, '当次失败置失败标记');
  const d2 = rt.defer('list_models');
  const p2 = rt.api.loadModels();
  d2.resolve({ models: [{ id: 'back' }], active_model_id: 'back' });
  await p2;
  assert.equal(rt.state.modelsListLoadFailed, false, '成功读取清零失败标记');
});

// Pre-mount boundary (review P2, two independent reviewer reproductions):
// the shared loader owns the last successful read. A failed read empties
// the displayed list but must retain lastConfirmedModels — the SettingsView
// mirror seeds its freeze from this snapshot when the failure lands before
// the consumer's first mount (a component-owned freeze alone would start
// from a never-populated mirror and re-open a confirmed identity for a
// second record id). The next successful read — a real deletion's refresh
// included — replaces the snapshot, which is what keeps a genuinely deleted
// model re-addable.
test('loadModels retains lastConfirmedModels across a failed read and replaces it on success', async () => {
  const rt = loadSettingsFeature();
  const d1 = rt.defer('list_models');
  const p1 = rt.api.loadModels();
  d1.resolve({ models: [{ id: 'a' }], active_model_id: 'a' });
  await p1;
  // Element-wise asserts (not deepEqual): the vm harness normalizes the
  // state array into the bridge realm, so a cross-realm deepStrictEqual
  // would misfire on the different Array prototype.
  assert.equal(rt.state.lastConfirmedModels.length, 1, '成功读取写入末次确认快照');
  assert.equal(rt.state.lastConfirmedModels[0].id, 'a', '快照元素与成功读取一致');
  const d2 = rt.defer('list_models');
  const p2 = rt.api.loadModels();
  d2.reject(new Error('pre-mount refresh failure')); // 当次失败(序号仍最新)
  await p2.catch(function () { /* 已知 reject */ });
  assert.equal(rt.state.savedModels.length, 0, '失败清空展示列表(展示语义不变)');
  assert.equal(rt.state.modelsListLoadFailed, true, '失败置失败标记');
  assert.equal(rt.state.lastConfirmedModels.length, 1, '失败保留末次确认快照(pre-mount 首挂载播种源)');
  assert.equal(rt.state.lastConfirmedModels[0].id, 'a', '快照元素在失败后不变');
  const d3 = rt.defer('list_models');
  const p3 = rt.api.loadModels();
  d3.resolve({ models: [{ id: 'b' }], active_model_id: 'b' });
  await p3;
  assert.equal(rt.state.lastConfirmedModels.length, 1, '成功读取(含真实删除后的刷新)替换快照');
  assert.equal(rt.state.lastConfirmedModels[0].id, 'b', '快照元素替换为新读取');
  assert.equal(rt.state.modelsListLoadFailed, false, '成功读取清零失败标记');
});

test('stale loadModels failure keeps both the newer list and the newer snapshot', async () => {
  const rt = loadSettingsFeature();
  const d1 = rt.defer('list_models');
  const p1 = rt.api.loadModels();                    // 加载 1(序号 1,后失败)
  const d2 = rt.defer('list_models');
  const p2 = rt.api.loadModels();                    // 加载 2(序号 2,先成功)
  d2.resolve({ models: [{ id: 'new' }], active_model_id: 'new' });
  await p2;
  d1.reject(new Error('stale failure'));
  await p1.catch(function () { /* 已知 reject */ });
  assert.equal(rt.state.lastConfirmedModels.length, 1, '陈旧失败不得回退快照');
  assert.equal(rt.state.lastConfirmedModels[0].id, 'new', '快照仍指向较新的成功读取');
  assert.notEqual(rt.state.modelsListLoadFailed, true, '陈旧失败不得置失败标记');
});

// ── SettingsView / endpoint picker behavioural pins (round-37 follow-up) ──
// The five follow-up fixes live in JSX node cannot import, so each pin
// EXTRACTS the shipped source of the unit under test and EXECUTES it in a vm
// realm against the real identity logic (same strip-ESM vm loading as
// tests/endpoint_model_picker.test.mjs). Reverting a fix changes what the
// extracted code DOES, not merely what a source regex matches. Everything
// runs inside the vm realm so Set/Map identity checks (keysHit) stay in-realm.

const settingsViewSource = readUtf8Lf(path.join(here, '..', 'src', 'features', 'settings', 'SettingsView.jsx'), 'utf8');
const composerSharedSource = readUtf8Lf(path.join(here, '..', 'src', 'features', 'settings', 'composer-shared.jsx'), 'utf8');
const endpointPickerSource = readUtf8Lf(path.join(here, '..', 'src', 'features', 'settings', 'endpoint-model-picker.jsx'), 'utf8');
const pickerLogicSource = readUtf8Lf(path.join(here, '..', 'src', 'features', 'settings', 'endpoint-model-picker-logic.js'), 'utf8');
const pickerLogicCode = pickerLogicSource.replace(/\bexport\s+\{[^}]+\};?/g, '').replace(/\bexport\s+/g, '');
// The model-save refusal helpers live in their own shared module (SettingsView
// and the composer both consume it); the harness executes it the same way.
const refusalLogicSource = fs.readFileSync(path.join(here, '..', 'src', 'features', 'settings', 'save-refusal-logic.js'), 'utf8');
const REFUSAL_LOGIC_SRC = refusalLogicSource.replace(/\bexport\s+\{[^}]+\};?/g, '').replace(/\bexport\s+/g, '');

/** Run a program in a fresh realm that already has the identity logic loaded. */
function runWithPickerLogic(program) {
  const ctx = { console };
  vm.createContext(ctx);
  vm.runInContext(`${pickerLogicCode}\n${program}`, ctx);
  return ctx.result;
}

// Extract a function/arrow declaration verbatim from shipped source and run it
// against a stub scope so mutations in the shipped body change the outcome.
function extractFunctionBlock(source, startMarker, endMarker) {
  const start = source.indexOf(startMarker);
  assert.ok(start >= 0, `${startMarker} must stay extractable`);
  const endBoundary = source.indexOf(endMarker, start + startMarker.length);
  assert.ok(endBoundary > start, `${endMarker} must follow ${startMarker}`);
  const end = source.lastIndexOf('}', endBoundary);
  assert.ok(end > start, `${startMarker} must close before ${endMarker}`);
  return source.slice(start, end + 1);
}

const normalizeSaveErrorSrc = (() => {
  const start = settingsViewSource.indexOf('const normalizeSaveError = (');
  assert.ok(start >= 0, 'normalizeSaveError declaration must stay extractable');
  const end = settingsViewSource.indexOf('\n};', start);
  assert.ok(end > start, 'normalizeSaveError body must terminate');
  return settingsViewSource.slice(start, end + 3);
})();

function runExtractedWithStubs(fnSrc, fnName, env) {
  const noop = () => {};
  const passThrough = new Set(['Object', 'Array', 'Number', 'String', 'Boolean', 'Symbol', 'Math', 'JSON', 'Promise', 'Set', 'Map', 'undefined', 'NaN', 'Infinity']);
  const scope = new Proxy(env, {
    has: (_target, key) => key !== '__scope' && !passThrough.has(key),
    get: (target, key) => (key === Symbol.unscopables ? undefined : (key in target ? target[key] : noop)),
    set: (target, key, value) => { target[key] = value; return true; },
  });
  return new Function('__scope', `with (__scope) {\n${fnSrc}\nreturn ${fnName};\n}`)(scope);
}

const REGISTRY_SRC = `
function makeRegistry() {
  const registry = new Set();
  registry.committed = new Set();
  registry.absentRetirable = new Set();
  registry.listed = new Set();
  registry.listedGenuine = new Set();
  registry.listedPairs = [];
  registry.requestSeqByKey = new Map();
  registry.requestGenByKey = new Map();
  registry.committedExact = new Set();
  registry.exactByKey = new Map();
  registry.acceptedAbsence = new Set();
  return registry;
}`;

const MIRROR_EFFECT_PARAMS = [
  'bs', 'userModels', 'savedModelKeys', 'savedIdentityPairs', 'inFlightModelCreates', 'bridge',
  'reconcileFailedReadAgainstRetainedSuccess', 'bumpInFlightRegistryVersion', 'setJustSavedVersion',
  'renderModelsEvidence',
];

/** Body of the mirror effect (the one publishing inFlightModelCreates.listed). */
function extractMirrorEffectBody() {
  const anchor = settingsViewSource.indexOf('inFlightModelCreates.listed = listed;');
  assert.ok(anchor > 0, 'the mirror effect must still publish the live listed mirror');
  const open = 'useEffect(() => {';
  const start = settingsViewSource.lastIndexOf(open, anchor);
  const end = settingsViewSource.indexOf('\n      });\n', anchor);
  assert.ok(start > 0 && end > start, 'the mirror effect body must stay extractable');
  const body = settingsViewSource.slice(start + open.length, end);
  // Round-8 hardening: `lastIndexOf` picks whatever `useEffect(() => {`
  // sits closest above the anchor, so an inserted earlier effect between
  // the true open and the anchor would be sliced instead — the fragment
  // then carries an unbalanced `}` and dies as a raw vm SyntaxError. The
  // containment asserts localize that failure to THIS extraction instead
  // of a confusing parser error (and can never pass vacuously: the anchor
  // line itself is required to sit inside the sliced body).
  assert.ok(body.includes('inFlightModelCreates.listed = listed;'), 'the extracted body must contain its own anchor line');
  assert.ok(body.includes('const failed ='), 'the extracted body must be the mirror effect (reads the failed flag), not an earlier effect');
  assert.ok(body.includes('const evidenceModels ='), 'the extracted body must be the round-37 mirror effect (walks the evidence list), not an earlier effect');
  return body;
}

test('mirror effect: a floor-less booking survives a pass pairing a pre-write list with post-write evidence (round-37)', () => {
  const body = extractMirrorEffectBody();
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const preWriteList = [{ id: 'other', model: 'other', base_url: 'https://x/v1' }];
const keys = modelDuplicationKeys('demo', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'demo', 'http://127.0.0.1:8000/v1', ''), 'local_vllm');
const primary = [...keys][0];
function runPass(pairedEvidence) {
  const registry = makeRegistry();
  registry.committed.add(primary);
  // Deferred batch booking: no absence floor, so only evidence can retire it.
  registry.requestSeqByKey.set(primary, 2);
  registry.requestGenByKey.set(primary, 2);
  let retiredBumps = 0;
  effect(
    { modelsListLoadFailed: false },
    preWriteList,
    savedModelKeys,
    savedIdentityPairs,
    registry,
    // The LIVE published evidence at effect time already names a post-write
    // read (seq 5 > the booking boundary).
    { models: { readPublishedModelsEvidence: () => ({ seq: 5, models: [], failed: false }) } },
    () => false,
    () => {},
    () => { retiredBumps += 1; },
    pairedEvidence,
  );
  return { survived: registry.committed.has(primary), retiredBumps };
}
this.result = {
  stalePairing: runPass({ seq: 1, models: preWriteList, failed: false }),
  freshPairing: runPass({ seq: 5, models: [], failed: false }),
};
`);
  assert.equal(result.stalePairing.survived, true, 'a pre-write list paired with post-write evidence must NOT retire the booking (the absence belongs to the older read)');
  assert.equal(result.stalePairing.retiredBumps, 0, 'the stale pairing must not even flush a retirement re-render');
  assert.equal(result.freshPairing.survived, false, 'positive control: a post-write paired read that lacks the identity still retires it');
});

test('mirror effect: the walk reads the paired evidence list, not the lagging props (round-8)', () => {
  // Round-8 behavioral twin (the list-source revert was previously pinned
  // only by the smoke source regex at settings_ui_smoke.js): the props lag
  // the publication by up to one commit, so the published read can already
  // CONTAIN a just-committed identity while `userModels` still lacks it.
  // The observable is what the pass PUBLISHES into the module mirrors:
  // shipped, `listed`/`listedGenuine` describe the paired evidence read
  // (the identity present); the revert (walk the props under the captured
  // seq) publishes a mirror built from the STALE props — the identity
  // vanishes from the live mirror and a later false-absence pass can
  // retire a booking for a record the newest read confirms.
  const body = extractMirrorEffectBody();
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const demoRow = { id: 'demo', model: 'demo', base_url: 'http://127.0.0.1:8000/v1' };
const keys = modelDuplicationKeys('demo', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'demo', 'http://127.0.0.1:8000/v1', ''), 'local_vllm');
const primary = [...keys][0];
const registry = makeRegistry();
registry.committed.add(primary);
registry.requestSeqByKey.set(primary, 2);
registry.requestGenByKey.set(primary, 2);
effect(
  { modelsListLoadFailed: false },
  [], // stale props: the publication has not committed into them yet
  savedModelKeys,
  savedIdentityPairs,
  registry,
  { models: { readPublishedModelsEvidence: () => ({ seq: 5, models: [demoRow], failed: false }) } },
  () => false,
  () => {},
  () => {},
  // The paired evidence (same read as the walk's list): CONTAINS the identity.
  { seq: 5, models: [demoRow], failed: false },
);
this.result = {
  listedHasIdentity: registry.listed.has(primary),
  genuineHasIdentity: registry.listedGenuine.has(primary),
};
`);
  assert.equal(result.listedHasIdentity, true, 'the published raw mirror must describe the PAIRED evidence read (identity present), not the lagging props list');
  assert.equal(result.genuineHasIdentity, true, 'the published genuine mirror must describe the PAIRED evidence read too — a props-walk revert publishes a stale mirror and red here');
});

test('mirror effect: a failed evidence read must not walk its empty list as absence (round-4)', () => {
  // The props flag lags the publication by up to one commit. A failed read
  // EMPTIES models and ADVANCES seq, so in that window the effect used to
  // walk a ∅ list under a not-yet-failed props flag: floor-backed bookings
  // retired unconditionally and floor-less ones via the advanced seq — the
  // wrong-retire direction the failed path exists to prevent. The failure
  // decision now reads the evidence's own failed flag (the same read the
  // walk's list comes from), so this pairing takes the failed path.
  const body = extractMirrorEffectBody();
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const keys = modelDuplicationKeys('demo', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'demo', 'http://127.0.0.1:8000/v1', ''), 'local_vllm');
const primary = [...keys][0];
function runPass(deps) {
  const registry = makeRegistry();
  registry.committed.add(primary);
  registry.requestSeqByKey.set(primary, 2);
  registry.requestGenByKey.set(primary, 2);
  let reconciled = 0;
  let retiredBumps = 0;
  effect(
    deps.bs,
    [],
    savedModelKeys,
    savedIdentityPairs,
    registry,
    { models: { readPublishedModelsEvidence: () => deps.evidence } },
    () => { reconciled += 1; return false; },
    () => {},
    () => { retiredBumps += 1; },
    deps.evidence,
  );
  return { survived: registry.committed.has(primary), reconciled, retiredBumps };
}
this.result = {
  lagWindow: runPass({
    bs: { modelsListLoadFailed: false },
    evidence: { seq: 5, models: [], failed: true },
  }),
  honestEmpty: runPass({
    bs: { modelsListLoadFailed: false },
    evidence: { seq: 5, models: [], failed: false },
  }),
};
`);
  assert.equal(result.lagWindow.survived, true, 'a failed read observed nothing: its empty list must not retire the booking');
  assert.equal(result.lagWindow.reconciled, 1, 'the lag window must take the failed-read reconcile path, not the retirement walk');
  assert.equal(result.lagWindow.retiredBumps, 0, 'no retirement flush may run for a failed read');
  assert.equal(result.honestEmpty.survived, false, 'positive control: an honest empty list at a newer seq still retires the floor-less booking');
});

test('mirror effect: the provenance-filtered twin is computed once per pass (round-37)', () => {
  const body = extractMirrorEffectBody();
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const source = [
  { id: 's1', model: 'stock', base_url: 'https://x/v1', first_run_synthesized: true },
  { id: 'o1', model: 'other', base_url: 'https://x/v1' },
];
const calls = [];
const spy = models => { calls.push(models.map(m => m.id).join(',')); return savedModelKeys(models); };
effect(
  { modelsListLoadFailed: false },
  source,
  spy,
  savedIdentityPairs,
  makeRegistry(),
  { models: {} },
  () => false,
  () => {},
  () => {},
  { seq: 1, models: source, failed: false },
);
this.result = { calls };
`);
  // Exact id-membership, not a substring probe: ids join with ',' so a
  // hypothetical id CONTAINING "s1" (e.g. "res1") must not classify a
  // genuine call as synthesized.
  const genuineCalls = result.calls.filter(ids => ids.split(',').every(id => id !== 's1'));
  assert.equal(genuineCalls.length, 1, `the genuine twin must be derived once per pass (saw ${genuineCalls.length} provenance-filtered derivations)`);
});

test('local row add: the sibling committed/listed guards block the dispatch before the re-render (round-37)', async () => {
  const start = settingsViewSource.indexOf('async function handleLocalModelAdd(row) {');
  assert.ok(start > 0, 'handleLocalModelAdd must still exist');
  const end = settingsViewSource.indexOf('\n      }\n', start) + '\n      }'.length;
  const src = settingsViewSource.slice(start, end);
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const row = { key: 'r1', model: 'demo', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' };
const keys = modelDuplicationKeys(row.model, row.base_url, undefined, row.preset);
const primary = [...keys][0];
const companion = [...keys][1];
function runCase(seed) {
  const registry = makeRegistry();
  seed(registry);
  let saves = 0;
  const handleLocalModelAdd = new Function(
    'localAddInFlightRef', 'savingModel', 'pickInFlightRef', 'addingAllModels', 'addAllModelsConfirm',
    'modelDuplicationKeys', 'inFlightHits', 'keysHit', 'inFlightModelCreates', 'registerInFlightKeys',
    'setLocalAddBusyKey', 'setLocalAddError', 'onSave', 'buildLocalModelPayload', 'bookSaveOutcome',
    'onInFlightRelease', 'releaseInFlightKeys',
    'return (' + ${JSON.stringify(src)} + ');',
  )(
    { current: false }, false, { current: false }, false, null,
    modelDuplicationKeys,
    candidate => keysHit(candidate, registry),
    keysHit,
    registry,
    booked => { for (const k of booked) registry.add(k); },
    () => {}, () => {},
    async () => { saves += 1; return { refresh: 'deferred' }; },
    candidate => ({ id: 'new-id', model: candidate.model, base_url: candidate.base_url, preset: candidate.preset }),
    () => {},
    () => {},
    booked => { for (const k of booked) registry.delete(k); },
  );
  return handleLocalModelAdd(row).then(() => ({ saves, registry }));
}
this.result = {
  committed: runCase(r => { r.committed.add(primary); }),
  committedExact: runCase(r => { r.committedExact.add(companion); }),
  listedGenuine: runCase(r => { r.listedGenuine.add(primary); }),
  clear: runCase(() => {}),
};
`);
  const settled = {
    committed: await result.committed,
    committedExact: await result.committedExact,
    listedGenuine: await result.listedGenuine,
    clear: await result.clear,
  };
  assert.equal(settled.committed.saves, 0, 'a surviving committed booking must block the local row add');
  assert.equal(settled.committedExact.saves, 0, 'the exact companion of a committed booking must block the local row add');
  assert.equal(settled.listedGenuine.saves, 0, 'a confirmed genuine identity in the mirror must block the local row add');
  assert.equal(settled.clear.saves, 1, 'positive control: an unbooked identity still dispatches exactly one save');
});

test('add-all loop: the reservation keys are the identity the save actually persists (round-37)', () => {
  const helperStart = settingsViewSource.indexOf('async function saveBatchRows({');
  assert.ok(helperStart > 0, 'the saveBatchRows helper must still exist');
  const rowKeysMatch = settingsViewSource.slice(helperStart).match(/const rowKeys = [^\n]*;/);
  assert.ok(rowKeysMatch, 'the batch loop must still derive rowKeys');
  const payloadStart = settingsViewSource.indexOf('function buildEndpointModelPayload(row, overrides) {');
  const payloadEnd = settingsViewSource.indexOf('\n      }\n', payloadStart) + '\n      }'.length;
  const payloadSrc = settingsViewSource.slice(payloadStart, payloadEnd);
  const result = runWithPickerLogic(`
const settingsCopy = {};
const makeModelId = () => 'generated-id';
const isLocalPreset = false; const isCodingPlan = false; const noAuth = false; const noAuthActive = false;
const localKeyEnabled = false; const apiKey = ''; const endpointListing = null;
const providerKind = ''; const imageCapability = '';
const cloudCredentialAction = () => 'keep_existing';
// The form moved on while the confirmation dialog was open: the live draft
// values differ from the frozen snapshot the loop saves with.
const preset = 'local_vllm';
const baseUrl = 'http://127.0.0.1:9999/v1';
const endpointMode = ''; const vendor = '';
const confirmBaseUrl = 'http://127.0.0.1:8000/v1';
const confirmPreset = 'custom';
${payloadSrc}
const row = { id: 'demo', title: 'Demo', contextWindowTokens: 1, maxOutputTokens: 2 };
const rowKeys = (() => {
  ${rowKeysMatch[0]}
  return rowKeys;
})();
const payload = buildEndpointModelPayload(row, { baseUrl: confirmBaseUrl, preset: confirmPreset });
const persisted = modelDuplicationKeys(
  payload.model,
  payload.base_url,
  draftEffectiveRoute(payload.endpoint_mode || '', payload.preset || '', payload.model, payload.base_url, payload.vendor || ''),
  payload.preset || '',
);
const liveDraft = modelDuplicationKeys(row.id, confirmBaseUrl, draftEffectiveRoute(endpointMode, preset, row.id, confirmBaseUrl, vendor), preset);
this.result = {
  booked: [...rowKeys].sort(),
  persisted: [...persisted].sort(),
  liveDraft: [...liveDraft].sort(),
};
`);
  assert.deepEqual(result.booked, result.persisted, 'the reservation must key exactly the identity the persisted record carries');
  assert.notDeepEqual(result.booked, result.liveDraft, 'the reservation must not key the live-draft identity the save never writes');
});

test('bookSaveOutcome books EVERY identity key, including the Ollama channel (review follow-up)', () => {
  const start = settingsViewSource.indexOf('const bookSaveOutcome = (keys, outcome) => {');
  assert.ok(start > 0, 'bookSaveOutcome must still exist');
  const end = settingsViewSource.indexOf('\n      };\n', start);
  assert.ok(end > start, 'bookSaveOutcome must stay extractable');
  const src = settingsViewSource.slice(start, end + '\n      };'.length);
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const registry = makeRegistry();
const booked = [];
const onSaveCommitted = (key, opts) => {
  booked.push({
    key,
    exactKey: opts ? opts.exactKey : null,
    absentRetirable: !!(opts && opts.absentRetirable),
    requestSeq: opts ? opts.requestSeq : null,
  });
  // Mirror markSaveCommitted's book writes so the registry assertion below
  // reads the same state the real call site would leave behind: committed /
  // committedExact / exactByKey, the absence floor, the per-key request-seq
  // fence (set-or-delete), and the ack-generation boundary recorded for
  // EVERY booking (the harness has no bridge, so the ack read is a fixed
  // non-null generation — the real impl deletes the book when it is null).
  registry.committed.add(key);
  if (opts && opts.exactKey) {
    registry.committedExact.add(opts.exactKey);
    registry.exactByKey.set(key, opts.exactKey);
  }
  if (opts && opts.absentRetirable) registry.absentRetirable.add(key);
  if (opts && opts.requestSeq != null) registry.requestSeqByKey.set(key, opts.requestSeq);
  else registry.requestSeqByKey.delete(key);
  const ackGen = 4;
  if (ackGen == null) registry.requestGenByKey.delete(key);
  else registry.requestGenByKey.set(key, ackGen);
};
const bookSaveOutcome = new Function(
  'savedModelKeys', 'keysHit', 'inFlightModelCreates', 'onSaveCommitted',
  ${JSON.stringify(src)} + String.fromCharCode(10) + 'return bookSaveOutcome;',
)(savedModelKeys, keysHit, registry, onSaveCommitted);
// A local-family record on an Ollama endpoint carries all three channels
// (exact E:, local lane L:, Ollama alias O:).
const keys = modelDuplicationKeys('llama3', 'http://127.0.0.1:11434', '', 'local_vllm');
bookSaveOutcome(keys, { refresh: 'failed', requestedSeq: 7 });
this.result = {
  keys: [...keys].sort(),
  booked: booked.map(entry => entry.key).sort(),
  committed: [...registry.committed].sort(),
  companions: booked.filter(entry => entry.exactKey != null).length,
  everyKeyFloor: booked.every(entry => entry.absentRetirable === true),
  everyKeySeq: booked.every(entry => entry.requestSeq === 7),
  primary: [...keys][0],
  companionOfPrimary: booked.find(entry => entry.key === [...keys][0]).exactKey,
  everyKeyAckGen: booked.every(entry => registry.requestGenByKey.get(entry.key) === 4),
  everyKeySeqBook: booked.every(entry => registry.requestSeqByKey.get(entry.key) === 7),
  everyKeyFloorBook: booked.every(entry => registry.absentRetirable.has(entry.key)),
};
`);
  assert.equal(result.keys.length, 3, 'the fixture must exercise all three identity channels');
  assert.deepEqual(result.booked, result.keys, 'every identity key must be booked — dropping the O: channel let a colliding custom row dispatch a save the backend then refuses');
  assert.deepEqual(result.committed, result.keys, 'the committed book must carry every channel');
  assert.equal(result.companions, 1, 'the exact companion still travels with the primary booking only');
  assert.equal(result.everyKeyFloor, true, 'each booked key carries its own absence floor when the chain ran ok/failed');
  assert.equal(result.everyKeySeq, true, 'each booked key carries the chain requestSeq fence');
  assert.notEqual(result.companionOfPrimary, result.primary, 'the companion is the companion key, not the primary key');
  assert.equal(result.everyKeyAckGen, true, 'the ack-generation boundary must be booked for EVERY key (post-write fence input, round-36 zhuowp P2)');
  assert.equal(result.everyKeySeqBook, true, 'the requestSeq fence must land in the registry book for every key');
  assert.equal(result.everyKeyFloorBook, true, 'the absence floor must land in the registry book for every key');
});

test('picker addableCount: the count IS the plan splitBatchAdd builds (round-37)', () => {
  const memo = endpointPickerSource.match(/const addableCount = useMemo\(\(\) => \{([\s\S]*?)\n {2}\}, \[[^\]]*\]\);/);
  assert.ok(memo, 'the addable count must stay a single memo');
  const result = runWithPickerLogic(`
const countFn = new Function(
  'rows', 'savedSet', 'baseUrl', 'endpointMode', 'preset', 'vendor', 'splitBatchAdd', 'ADD_ALL_BATCH_LIMIT',
  'modelDuplicationKeys', 'draftEffectiveRoute', 'keysHit', 'normalizeDiscoveredRows',
  ${JSON.stringify(memo[1])},
);
const baseUrl = 'http://127.0.0.1:8000/v1'; const preset = 'local_vllm';
const endpointMode = ''; const vendor = '';
const rows = normalizeDiscoveredRows({ models: [{ id: 'demo:latest' }, { id: 'demo' }] });
// Only the exact key of the first row is taken: the saved-hitting row must
// not register its other key into a seen-set the plan does not use.
const savedKeys = modelDuplicationKeys('demo:latest', baseUrl, draftEffectiveRoute(endpointMode, preset, 'demo:latest', baseUrl, vendor), preset);
const savedSet = new Set([[...savedKeys][0]]);
const plan = splitBatchAdd(rows, savedSet, baseUrl, endpointMode, preset, ADD_ALL_BATCH_LIMIT, vendor);
this.result = {
  count: countFn(rows, savedSet, baseUrl, endpointMode, preset, vendor, splitBatchAdd, ADD_ALL_BATCH_LIMIT, modelDuplicationKeys, draftEffectiveRoute, keysHit, normalizeDiscoveredRows),
  plan: plan.addable.length,
  planIds: plan.addable.map(r => r.id),
};
`);
  assert.equal(result.plan, 1, 'the plan would save exactly one legal row');
  assert.equal(result.count, result.plan, 'the Add All button count must equal what splitBatchAdd would actually return');
  assert.deepEqual([...result.planIds].map(String), ['demo'], 'the plan must carry exactly the non-saved row — a same-length wrong-row-set divergence (e.g. keying the plan on the saved row) must red here, not only the count agreement');
});

test('add-all loop: a refused row must not abort the batch, and the partial result keeps the picker open (round-4)', async () => {
  // REVIEW round-4: the per-row catch partial-add fix was pinned only by two
  // smoke source regexes, while this file's own convention (commit b124a45d2)
  // is to execute the shipped source. The batch loop is extracted the same
  // way as handleLocalModelAdd above and driven with a mid-batch refusal: the
  // batch must CONTINUE (a later row still saves and counts), the partial
  // text must carry the refusal, the picker must stay open, and the full
  // success must still close it.
  // Round-38 review P1: the loop now lives in the module-level saveBatchRows
  // helper (confirm-entry cognitive-complexity lint), so the pin drives the
  // helper's shipped source plus the confirm entry's tail — the
  // saveBatchRows call, the closing-reload handling and the result branches —
  // exactly as shipped.
  const rowsStart = settingsViewSource.indexOf('async function saveBatchRows({');
  assert.ok(rowsStart > 0, 'saveBatchRows must stay extractable');
  const rowsReturnMarker = 'return { added, rowFailures };';
  const rowsReturnAt = settingsViewSource.indexOf(rowsReturnMarker, rowsStart);
  assert.ok(rowsReturnAt > rowsStart, 'the saveBatchRows aggregate must stay extractable');
  const rowsSrc = settingsViewSource.slice(rowsStart, rowsReturnAt + rowsReturnMarker.length + '\n}'.length);
  const tailStartMarker = 'const { added, rowFailures } = await saveBatchRows({';
  const tailStart = settingsViewSource.indexOf(tailStartMarker, rowsReturnAt);
  assert.ok(tailStart > rowsReturnAt, 'the batch tail must consume the saveBatchRows aggregate');
  // The reload-only branch (round-38 finding 9) also closes the picker, so
  // the success branch's close is anchored by its catch boundary, not by
  // the first picker-close occurrence.
  const endMarker = 'setEndpointPickerOpen(false);\n        } catch (e) {';
  const end = settingsViewSource.indexOf(endMarker, tailStart);
  assert.ok(end > tailStart, 'the batch tail must stay extractable');
  const tailSrc = settingsViewSource.slice(tailStart, end + 'setEndpointPickerOpen(false);'.length);
  // The loop localizes each refusal through the shipped helpers before the
  // distinct-reason aggregation, so the harness executes the real shared
  // module (not a stub): a tokened refusal must surface the localized copy
  // while a plain error keeps its raw message.
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
${REFUSAL_LOGIC_SRC}
const settingsCopy = {
  addedCount: (n) => 'all-' + n,
  addedCountPartial: (n, reason) => 'partial-' + n + ':' + reason,
  addedCountReloadFailed: (n, reason) => 'reloadfailed-' + n + ':' + reason,
  modelsListRefreshDegraded: 'list-degraded',
  saveModelUnknownError: 'save-unknown',
  modelSaveRefusals: { duplicate_identity: '该身份已存在' },
};
const normalizeSaveError = new Function(${JSON.stringify(normalizeSaveErrorSrc)} + '; return normalizeSaveError;')();
const saveBatchRowsSrc = ${JSON.stringify(rowsSrc)};
const tailSrc = ${JSON.stringify(tailSrc)};
function runBatch(mode) {
  const calls = { saves: [], addResults: [], pickerCloses: 0, floors: 0 };
  const registry = makeRegistry();
  const rows = [
    { id: 'a', model: 'alpha', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
    { id: 'b', model: 'beta', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
    { id: 'c', model: 'gamma', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
    { id: 'd', model: 'delta', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
  ];
  const args = {
    addable: rows,
    confirmBaseUrl: 'http://127.0.0.1:8000/v1',
    confirmPreset: 'local_vllm',
    endpointMode: '',
    vendor: '',
    inFlightModelCreates: registry,
    endpointGenuineSavedKeys: new Set(),
    pendingSavedKeys: new Set(),
    registerInFlightKeys: (keys) => { for (const k of keys) registry.add(k); },
    batchBookings: [],
    onSave: async (payload) => {
      calls.saves.push(payload.model);
      if (mode === 'failBeta' && payload.model === 'beta') {
        throw new Error('occupied identity refusal');
      }
      if (mode === 'failBetaAndGamma') {
        if (payload.model === 'beta') throw new Error('[refusal:duplicate_identity] model identity already exists');
        if (payload.model === 'gamma') throw new Error('gamma refusal R2');
        // Same CLASS as beta but a different English detail: localizing
        // BEFORE the distinct-reason dedupe must collapse the two into one
        // localized entry; deduping the raw messages first would print the
        // localized copy twice. This pins the localize-then-dedupe order.
        if (payload.model === 'delta') throw new Error('[refusal:duplicate_identity] identity occupied by another record at this endpoint');
      }
      if (mode === 'failNull' && payload.model === 'beta') {
        throw null; // a bridge rejection carrying no error object at all
      }
      return { refresh: 'deferred' };
    },
    buildEndpointModelPayload: (row) => ({ id: row.id, model: row.model, base_url: row.base_url, preset: row.preset }),
    batchReloadAvailable: !['failBeta', 'failBetaAndGamma', 'failNull', 'allOk'].includes(mode),
    bridge: {
      models: {
        reloadSavedModels: async () => {
          if (mode === 'reloadOnlyFailure') throw new Error('reload boom');
          // Shipped-wrapper shape: loadModels resolves a degraded read as
          // { failed: true } (review P2 — previously discarded, the batch
          // reached the ordinary success notice with the rows missing from
          // view). A superseded read (accepted:false) is not a failure when
          // the published list it reflects is healthy; a superseded receipt
          // carrying publishedFailed:true means the newest read FAILED and
          // cleared the displayed list (review P2 @551c017b5).
          if (mode === 'reloadDegraded') return { accepted: true, failed: true, requestedSeq: 1 };
          if (mode === 'reloadStale') return { accepted: false, requestedSeq: 1, publishedSeq: 0, publishedModels: [], publishedFailed: false };
          if (mode === 'reloadStalePublishedFailed') return { accepted: false, requestedSeq: 1, publishedSeq: 0, publishedModels: [], publishedFailed: true };
          if (mode === 'recoverAfterSupersededFailed') return { accepted: false, requestedSeq: 1, publishedSeq: 2, publishedModels: [], publishedFailed: true };
          if (mode === 'recoverAfterOwnFailed') return { accepted: true, failed: true, requestedSeq: 2 };
          if (mode === 'recoverAfterFailedLiveFailed') return { accepted: true, failed: true, requestedSeq: 2 };
          return { accepted: true, models: [], requestedSeq: 1 };
        },
        // Live display evidence (review P2 follow-up @4789b5310): the wrapper
        // receipt can go stale during the await window of other trailing
        // settings reads — when a newer model-list read from another save fails
        // in that window and clears the displayed list, the receipt still has a
        // success shape, so the verdict must read the shared closure's current
        // value. reloadOkLiveFailed pins this exact timing.
        readPublishedModelsEvidence:
          mode === 'reloadOkLiveFailed' || mode === 'recoverAfterFailedLiveFailed'
            ? () => ({ seq: 3, models: [], failed: true })
            : mode === 'reloadOk' || mode === 'reloadStale'
              ? () => ({ seq: 2, models: [], failed: false })
              : mode === 'recoverAfterSupersededFailed' || mode === 'recoverAfterOwnFailed' || mode === 'healthy'
                ? () => ({ seq: 3, models: [{ id: 'fresh-row' }], failed: false })
                : undefined,
      },
    },
    bookSaveOutcome: () => {},
    readPublishedEvidence: () => null,
    readModelsReadGeneration: () => null,
    closing: { seq: 0, gen: 0 },
    grantBatchClosingFloor: () => { calls.floors += 1; },
    settingsCopy,
    setEndpointAddResult: (r) => calls.addResults.push(r),
    setEndpointPickerOpen: (open) => { if (open === false) calls.pickerCloses += 1; },
  };
  const saveBatchRows = new Function('return ' + saveBatchRowsSrc + ';')();
  const TAIL_PARAMS = [
    'saveBatchRows', 'addable', 'confirmBaseUrl', 'confirmPreset', 'endpointMode', 'vendor',
    'inFlightModelCreates', 'endpointGenuineSavedKeys', 'pendingSavedKeys',
    'registerInFlightKeys', 'batchBookings', 'onSave', 'buildEndpointModelPayload',
    'batchReloadAvailable', 'bridge', 'bookSaveOutcome', 'readPublishedEvidence',
    'readModelsReadGeneration', 'closing', 'grantBatchClosingFloor', 'settingsCopy',
    'setEndpointAddResult', 'setEndpointPickerOpen', 'saveFailureBody',
  ];
  const loopFn = new Function(TAIL_PARAMS.join(','), 'return (async () => {\\n' + tailSrc + '\\n})();');
  return loopFn(...TAIL_PARAMS.map((name) => (name === 'saveBatchRows' ? saveBatchRows
    : name === 'saveFailureBody' ? saveFailureBody : args[name]))).then(() => calls);
}
this.result = {
  partial: runBatch('failBeta'),
  dual: runBatch('failBetaAndGamma'),
  nullRejection: runBatch('failNull'),
  allOk: runBatch('allOk'),
  reloadOnlyFailure: runBatch('reloadOnlyFailure'),
  reloadOk: runBatch('reloadOk'),
  reloadDegraded: runBatch('reloadDegraded'),
  reloadStale: runBatch('reloadStale'),
  reloadStalePublishedFailed: runBatch('reloadStalePublishedFailed'),
  reloadOkLiveFailed: runBatch('reloadOkLiveFailed'),
  recoverAfterSupersededFailed: runBatch('recoverAfterSupersededFailed'),
  recoverAfterOwnFailed: runBatch('recoverAfterOwnFailed'),
  recoverAfterFailedLiveFailed: runBatch('recoverAfterFailedLiveFailed'),
  healthy: runBatch('healthy'),
};
`);
  const partial = await result.partial;
  const dual = await result.dual;
  const allOk = await result.allOk;
  assert.deepEqual(
    [...partial.saves],
    ['alpha', 'beta', 'gamma', 'delta'],
    'a refused row must not abort the batch: the rows AFTER the refusal still save',
  );
  assert.equal(
    partial.addResults[0].text,
    'partial-3:occupied identity refusal',
    'the partial result must count only real successes and surface the refusal',
  );
  assert.equal(partial.pickerCloses, 0, 'the picker must stay open on the partial path');
  assert.equal(partial.floors, 1, 'the closing floor must still be granted on the partial path');
  assert.deepEqual(
    [...dual.saves],
    ['alpha', 'beta', 'gamma', 'delta'],
    'the dual-refusal batch must still run to its end',
  );
  assert.equal(
    dual.addResults[0].text,
    'partial-1:该身份已存在 · gamma refusal R2',
    'EVERY distinct refusal reason must be surfaced ONCE: a classified one localized and the token stripped, and two same-code refusals with different raw details collapse into one localized entry (localize-then-dedupe; raw-dedupe-first would print the copy twice)',
  );
  assert.equal(dual.pickerCloses, 0, 'the picker stays open with two refusals too');
  // Round-6 review (updated in round-11): a null rejection has no usable
  // message, so it falls back to the localized generic reason instead of
  // rendering "null"/"undefined"/"[object Object]" — and must not throw
  // inside the formatting and lose the landed count. Under the refusal
  // helpers the same floor rides on saveFailureBody: the parse degrades the
  // rejection to the empty message and the body twin applies the
  // normalizeSaveError fallback, so the notice keeps the landed count AND a
  // readable reason instead of a dangling template colon (round-4-4 review).
  const nullRejection = await result.nullRejection;
  assert.deepEqual([...nullRejection.saves], ['alpha', 'beta', 'gamma', 'delta'], 'a null rejection must not abort the batch either');
  assert.equal(
    nullRejection.addResults[0].text,
    'partial-3:save-unknown',
    'a null rejection falls back to the localized generic reason; the landed count still surfaces',
  );
  assert.equal(nullRejection.pickerCloses, 0, 'the picker stays open on the null-rejection path');
  assert.equal(allOk.saves.length, 4, 'positive control: every row saves when none refuses');
  assert.equal(allOk.addResults[0].text, 'all-4', 'positive control: the full count is reported');
  assert.equal(allOk.pickerCloses, 1, 'positive control: the picker closes on full success');
  // Round-38 review (finding 9): with every row landed, a FAILED closing
  // reload must not rethrow into the generic catch — that discarded `added`
  // behind a false generic "Save failed". The landed count stays visible
  // and the refresh problem surfaces as its own distinct message.
  const reloadOnlyFailure = await result.reloadOnlyFailure;
  assert.deepEqual(
    [...reloadOnlyFailure.saves],
    ['alpha', 'beta', 'gamma', 'delta'],
    'the reload-only failure path still runs the full batch (all rows land)',
  );
  assert.equal(
    reloadOnlyFailure.addResults[0].text,
    'reloadfailed-4:reload boom',
    'a reload-only failure keeps the landed count and reports the refresh problem as its own distinct message',
  );
  assert.equal(reloadOnlyFailure.addResults[0].ok, false, 'the mixed outcome (rows landed, refresh failed) renders red like the partial path');
  assert.equal(reloadOnlyFailure.pickerCloses, 1, 'the picker closes: nothing is left to save (re-adds stay blocked by the committed book)');
  assert.equal(reloadOnlyFailure.floors, 0, 'no absence floor is granted when the closing reload failed (like the partial path)');
  // Control: a SUCCESSFUL closing reload on the same available-reload path
  // must keep the full-success result and grant the floor.
  const reloadOk = await result.reloadOk;
  assert.equal(reloadOk.addResults[0].text, 'all-4', 'a successful closing reload keeps the full-success result');
  assert.equal(reloadOk.pickerCloses, 1, 'the picker closes on the reload-ok success path');
  assert.equal(reloadOk.floors, 1, 'the closing floor is granted through the evidence gate when the reload succeeded');
  // Review P2: the shipped wrappers resolve — never reject — a degraded
  // list read as { failed: true } after clearing the displayed list. The
  // batch must route that outcome into the reload-failure message instead
  // of the ordinary success notice.
  const reloadDegraded = await result.reloadDegraded;
  assert.equal(
    reloadDegraded.addResults[0].text,
    'reloadfailed-4:list-degraded',
    'a degraded (failed-flag) list refresh must surface as the reload failure, not ordinary success',
  );
  assert.equal(reloadDegraded.addResults[0].ok, false, 'the degraded refresh renders red like a rejected reload');
  assert.equal(reloadDegraded.pickerCloses, 1, 'the picker closes on the degraded-refresh path');
  assert.equal(reloadDegraded.floors, 0, 'no absence floor is granted when the closing read was degraded');
  // A superseded read (accepted:false) is not a failure: the list reflects a
  // newer world, so the ordinary success notice stays.
  const reloadStale = await result.reloadStale;
  assert.equal(reloadStale.addResults[0].text, 'all-4', 'a superseded reload is not a refresh failure');
  assert.equal(reloadStale.floors, 1, 'the closing floor is granted on a superseded (not failed) reload');
  // Review P2 @551c017b5: a superseded receipt whose publishedFailed is
  // true means the NEWEST read failed and cleared the displayed list — the
  // refresh warning must fire exactly like the failed-flag path.
  const reloadStalePublishedFailed = await result.reloadStalePublishedFailed;
  assert.equal(
    reloadStalePublishedFailed.addResults[0].text,
    'reloadfailed-4:list-degraded',
    'a superseded receipt over a failed published list must surface as the reload failure',
  );
  assert.equal(reloadStalePublishedFailed.addResults[0].ok, false, 'the failed-published supersession renders red');
  assert.equal(reloadStalePublishedFailed.pickerCloses, 1, 'the picker closes on the failed-published supersession path');
  assert.equal(reloadStalePublishedFailed.floors, 0, 'no absence floor is granted when the published list failed');
  // Review P2 @4789b5310: the wrapper's receipt goes stale during the tail's
  // auxiliary awaits — a NEWER save's failed list read can clear the display
  // inside that window while the receipt still says success. The final notice
  // decision reads the live published evidence, so the green notice must not
  // print over a cleared list.
  const reloadOkLiveFailed = await result.reloadOkLiveFailed;
  assert.equal(
    reloadOkLiveFailed.addResults[0].text,
    'reloadfailed-3:list-degraded',
    'a live published failure must surface as the reload failure even when the receipt says success',
  );
  assert.equal(reloadOkLiveFailed.addResults[0].ok, false, 'the live-failure path renders red');
  assert.equal(reloadOkLiveFailed.pickerCloses, 1, 'the picker closes on the live-failure path');
  assert.equal(reloadOkLiveFailed.floors, 0, 'no absence floor is granted when the live published list failed');

  // Review P3 (round-12 reviewer 206 sequences): a failed receipt (`failed:true`
  // or superseded `publishedFailed:true`) is stale once a NEWER healthy read
  // lands during the auxiliary awaits. When live published evidence is
  // available and healthy (`failed:false`), base refreshFailed on the live
  // snapshot rather than OR-ing the stale receipt: no red reload-failure
  // notice, closing floor granted, picker closes.
  for (const [label, promise] of [
    ['recoverAfterSupersededFailed', result.recoverAfterSupersededFailed],
    ['recoverAfterOwnFailed', result.recoverAfterOwnFailed],
    ['healthy', result.healthy],
  ]) {
    const outcome = await promise;
    assert.equal(outcome.addResults[0].text, 'all-3', `${label}: stale failed receipt superseded by healthy live snapshot must not show red reload notice`);
    assert.equal(outcome.addResults[0].ok, true, `${label}: result renders as healthy success`);
    assert.equal(outcome.floors, 1, `${label}: closing absence floor is granted when live list is healthy`);
    assert.equal(outcome.pickerCloses, 1, `${label}: picker closes on healthy closing state`);
  }
  // Conversely a REAL live failure during auxiliary awaits is still caught
  // even when the closing receipt ALSO failed (not masked, still red, no floor).
  const recoverFailedLive = await result.recoverAfterFailedLiveFailed;
  assert.equal(recoverFailedLive.addResults[0].text, 'reloadfailed-3:list-degraded', 'live failed evidence keeps the red reload failure notice');
  assert.equal(recoverFailedLive.floors, 0, 'live failed evidence grants no absence floor');
});

test('add-all planner: committedExact joins the snapshot, so a committedExact-only hit is not advertised addable (round-5)', () => {
  // The confirm dialog's count is built from the batchSavedKeys snapshot;
  // the committedExact join (the exact-channel companion of `committed`) is
  // the one snapshot input with no executing test before this pin — only a
  // smoke source regex watched it. The shipped snapshot block is extracted
  // and driven against the shipped key functions: a row whose keys sit in
  // the committedExact book must not read back as addable, or Add All
  // advertises a row the executor then skips.
  const start = settingsViewSource.indexOf('const batchSavedKeys = new Set(endpointGenuineSavedKeys);');
  assert.ok(start > 0, 'the planner snapshot must still start at batchSavedKeys');
  const endMarker = 'if (addable.length === 0) return;';
  const end = settingsViewSource.indexOf(endMarker, start);
  assert.ok(end > start, 'the planner snapshot must stay extractable');
  const slice = settingsViewSource.slice(start, end);
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const endpointGenuineSavedKeys = new Set();
const pendingSavedKeys = new Set();
const baseUrl = 'http://127.0.0.1:8000/v1';
const endpointMode = '';
const vendor = '';
const preset = 'local_vllm';
const endpointListing = { models: [{ id: 'fresh' }, { id: 'demo' }] };
function runPlanner(withCommittedExactHit) {
  const registry = makeRegistry();
  if (withCommittedExactHit) {
    const keys = modelDuplicationKeys('demo', baseUrl, draftEffectiveRoute(endpointMode, preset, 'demo', baseUrl, vendor), preset);
    for (const key of keys) registry.committedExact.add(key);
  }
  const inFlightModelCreates = registry;
  ${slice}
  return addable.map((row) => row.id);
}
this.result = {
  joined: runPlanner(true),
  bare: runPlanner(false),
};
`);
  assert.deepEqual(
    [...result.joined],
    ['fresh'],
    'a row whose keys sit in the committedExact book must not be advertised addable by the confirm dialog',
  );
  assert.deepEqual(
    [...result.bare],
    ['fresh', 'demo'],
    'positive control: without the committedExact hit both rows stay addable',
  );
});

test('manual-edit handlers renormalize with the same complete descriptor (review P2 @a087b1fe2)', () => {
  // The rendered reasoning tier table already receives the explicit
  // endpoint_mode; handleModelIdChange and handleBaseUrlChange renormalize
  // against the SAME descriptor or an explicitly selected Responses route
  // normalizes against the implicit chat route and clears a valid effort.
  // "Same" also means the same JS-TRIMMED draft (late review): the tier hook
  // (FEFF parity test below) and doSave resolve/persist model.trim()/
  // baseUrl.trim(), and JS trim strips an edge U+FEFF BOM that the route
  // predicates' rustTrim twin deliberately keeps (backend parity) — raw
  // draft text normalized a DIFFERENT route, so an invisible leading paste
  // character wiped or changed the stored tier while the saved address
  // stayed the same.
  for (const handler of ['function handleModelIdChange(value) {', 'function handleBaseUrlChange(value) {']) {
    const start = settingsViewSource.indexOf(handler);
    assert.ok(start >= 0, `${handler} must stay extractable`);
    const nextFn = settingsViewSource.indexOf('\n      function ', start + handler.length);
    const body = settingsViewSource.slice(start, nextFn > start ? nextFn : start + 2000);
    assert.match(
      body,
      /renormalizeReasoningEffort\(\{[^}]*endpoint_mode: endpointMode/,
      `${handler} must pass endpoint_mode in its renormalizeReasoningEffort descriptor (same complete descriptor as the rendered tier table)`,
    );
    assert.match(
      body,
      /renormalizeReasoningEffort\(\{[^}]*model: (?:value|model)\.trim\(\),/,
      `${handler} must normalize on the JS-trimmed model draft (same caliber as the tier hook and doSave)`,
    );
    if (handler.startsWith('function handleModelIdChange')) {
      assert.match(
        body,
        /renormalizeReasoningEffort\(\{[^}]*base_url: baseUrl\.trim\(\),/,
        'handleModelIdChange must normalize on the JS-trimmed base_url draft (the tier hook receives baseUrl.trim())',
      );
    }
    if (handler.startsWith('function handleBaseUrlChange')) {
      assert.match(
        body,
        /renormalizeReasoningEffort\(\{[^}]*base_url: value\.trim\(\),\s*endpoint_mode: endpointMode/,
        'handleBaseUrlChange must pass the new JS-trimmed base_url value (not stale closure baseUrl) — kills M22',
      );
    }
  }

  // Behavioral M22 pin: execute the real handler and inspect the descriptor —
  // the cross-field state joins the descriptor JS-trimmed as well.
  const handleBaseUrlSrc = extractFunctionBlock(settingsViewSource, 'function handleBaseUrlChange(value) {', 'function parseHttpUrl(');
  const baseUrlCalls = [];
  runExtractedWithStubs(handleBaseUrlSrc, 'handleBaseUrlChange', {
    preset: 'openai',
    model: ' gpt-6.1-sol ',
    vendor: 'openai',
    endpointMode: 'responses',
    renormalizeReasoningEffort: (descriptor) => { baseUrlCalls.push(descriptor); },
  })('  new-base  ');
  assert.equal(baseUrlCalls.length, 1, 'handleBaseUrlChange renormalizes once per edit');
  assert.equal(baseUrlCalls[0].base_url, 'new-base', 'M22: renormalizeReasoningEffort must receive the new base_url value, JS-trimmed');
  assert.equal(baseUrlCalls[0].model, 'gpt-6.1-sol', 'the cross-field model draft joins the descriptor JS-trimmed too');
  assert.equal(baseUrlCalls[0].endpoint_mode, 'responses');

  // Behavioral late-review pin (BOM): an edge U+FEFF on a pasted value must
  // never reach the route descriptor — the trimmed draft is what the tier
  // table renders and what doSave persists.
  const handleModelIdSrc = extractFunctionBlock(settingsViewSource, 'function handleModelIdChange(value) {', 'function handleBaseUrlChange(value) {');
  const modelCalls = [];
  runExtractedWithStubs(handleModelIdSrc, 'handleModelIdChange', {
    preset: 'openai_compatible',
    baseUrl: '\uFEFFhttps://api.deepseek.com',
    vendor: '',
    endpointMode: '',
    renormalizeReasoningEffort: (descriptor) => { modelCalls.push(descriptor); },
  })('\uFEFFdeepseek-chat');
  assert.equal(modelCalls.length, 1, 'handleModelIdChange renormalizes once per edit');
  assert.equal(modelCalls[0].model, 'deepseek-chat', 'the model draft is normalized JS-trimmed — the BOM never reaches the route');
  assert.equal(modelCalls[0].base_url, 'https://api.deepseek.com', 'the cross-field base_url draft joins the descriptor JS-trimmed too');
});

test('normalizeSaveError executes the shipped SettingsView declaration (kills M19/M20)', () => {
  const normalizeSaveError = new Function(`${normalizeSaveErrorSrc}\nreturn normalizeSaveError;`)();
  const fallback = 'saveModelUnknownError';
  assert.equal(normalizeSaveError('backend refusal text', fallback), 'backend refusal text', 'M19: plain string rejection arm');
  assert.equal(normalizeSaveError('   ', fallback), fallback, 'M20: whitespace-only rejection floors to fallback after trim');
  assert.equal(normalizeSaveError('  backend padded  ', fallback), 'backend padded', 'string rejection is trimmed');
  assert.equal(normalizeSaveError({ message: '  plain msg  ' }, fallback), 'plain msg', 'object .message is trimmed');
  assert.equal(normalizeSaveError(null, fallback), fallback, 'null rejection floors to fallback');
  assert.equal(normalizeSaveError({ message: 42 }, fallback), fallback, 'non-string message floors to fallback');
  assert.match(
    settingsViewSource,
    /setSaveError\(normalizeSaveError\(e, settingsCopy\.saveModelUnknownError\)\);/,
    'doSave catch passes settingsCopy.saveModelUnknownError as the fallback reason',
  );
});

test('composer effort-save catch surfaces plain strings and floors blank rejections (kills M24/M25)', () => {
  const fnStart = composerSharedSource.indexOf('function setReasoningEffortForCurrent(tier) {');
  assert.ok(fnStart > 0, 'setReasoningEffortForCurrent must exist in composer-shared.jsx');
  const catchStart = composerSharedSource.indexOf('.catch(', fnStart);
  const closeParenAt = composerSharedSource.indexOf('});', catchStart);
  const closeBraceAt = composerSharedSource.lastIndexOf('}', closeParenAt);
  assert.ok(catchStart > fnStart && closeParenAt > catchStart && closeBraceAt > catchStart, 'effort-save catch arrow must stay extractable');
  const catchArrowSrc = composerSharedSource.slice(catchStart + '.catch('.length, closeBraceAt + 1);
  assert.ok(catchArrowSrc.trimStart().startsWith('(error) => {'), 'extracted fragment must be the real catch arrow');

  const fallbackCopy = 'localized-save-failed';
  const t = { saveModelFailed: fallbackCopy };
  const runCatch = (rejection) => {
    let lastState = 'unset';
    const setEffortSaveError = (next) => { lastState = next; };
    const handler = new Function('setEffortSaveError', 't', `return (${catchArrowSrc});`)(setEffortSaveError, t);
    handler(rejection);
    return lastState;
  };

  const cases = [
    ['backend refusal text', 'backend refusal text'],
    ['   ', fallbackCopy],
    [new Error(''), fallbackCopy],
    [new Error('specific failure'), 'specific failure'],
    [{ message: 42 }, fallbackCopy],
    [null, fallbackCopy],
  ];
  for (const [rejection, expected] of cases) {
    const state = runCatch(rejection);
    assert.equal(state, expected, `rejection ${String(rejection && rejection.message || rejection)} must set expected banner copy`);
    assert.ok(state && state.length > 0, 'non-empty error state passes the effortSaveError && (...) banner render gate');
  }
  assert.match(composerSharedSource, /\{effortSaveError && \(/, 'banner renders when effortSaveError is non-empty');
});

test('manual-local and catalog-switch handlers call setVendor with the cleared/new vendor (kills M15/M16)', () => {
  const manualSrc = extractFunctionBlock(settingsViewSource, 'function startManualLocalModel() {', 'const catalogSectionTitleClass');
  const manualVendorCalls = [];
  const startManual = runExtractedWithStubs(manualSrc, 'startManualLocalModel', {
    MODEL_PRESET_DEFS: { local_vllm: { baseUrl: 'http://127.0.0.1:8000/v1' } },
    settingsCopy: { localModelName: (name) => (name || 'local') },
    imageCapabilityTouched: true,
    reasoningEffortForModelSwitch: () => null,
    setVendor: (value) => { manualVendorCalls.push(value); },
  });
  startManual();
  assert.deepEqual(manualVendorCalls, [''], 'startManualLocalModel must actually call setVendor(\'\') — if (false) leaves this empty');

  const catalogSrc = extractFunctionBlock(settingsViewSource, 'function applyCatalogItem(group, item) {', 'function handleModelIdChange(value)');
  for (const groupVendor of ['', 'deepseek']) {
    const catalogVendorCalls = [];
    const applyCatalog = runExtractedWithStubs(catalogSrc, 'applyCatalogItem', {
      MODEL_PRESET_DEFS: { openai_compatible: { model: 'def-model', baseUrl: 'https://relay.example/v1' } },
      localVllmSupported: true,
      PROVIDER_KIND_CUSTOM: 'custom',
      PROVIDER_KIND_OFFICIAL_API: 'official_api',
      normalizedProviderBaseUrl: (group) => group.baseUrl || '',
      nameTouched: true,
      imageCapabilityTouched: true,
      t: {},
      initial: { __new: true },
      settingsCopy: { localModelName: () => 'local' },
      presetProviderLabel: () => 'preset',
      reasoningEffortForModelSwitch: () => null,
      setVendor: (value) => { catalogVendorCalls.push(value); },
    });
    applyCatalog(
      { key: 'openai_compatible', preset: 'openai_compatible', vendor: groupVendor, baseUrl: 'https://relay.example/v1', providerKind: 'custom' },
      { model: 'my-model' },
    );
    assert.deepEqual(
      catalogVendorCalls,
      [groupVendor],
      `applyCatalogItem must call setVendor(group.vendor || '') with ${JSON.stringify(groupVendor)} — if (false) leaves this empty (M16)`,
    );
  }
});

test('form tier state hook receives the same JS-trimmed model/base URL that doSave persists (FEFF parity)', () => {
  const hookCallStart = settingsViewSource.indexOf('useModelReasoningTierState({', settingsViewSource.indexOf('function ModelFormModal'));
  const anchor = hookCallStart > 0 ? hookCallStart : settingsViewSource.indexOf('useModelReasoningTierState({');
  assert.ok(anchor >= 0, 'form useModelReasoningTierState call must exist');
  const hookCallEnd = settingsViewSource.indexOf('});', anchor);
  const callSrc = settingsViewSource.slice(anchor, hookCallEnd + 3);
  assert.match(callSrc, /model: model\.trim\(\)/, 'form tier hook model descriptor must use model.trim()');
  assert.match(callSrc, /base_url: baseUrl\.trim\(\)/, 'form tier hook model descriptor must use base_url: baseUrl.trim()');
  assert.match(callSrc, /baseUrl: baseUrl\.trim\(\)/, 'form tier hook baseUrl prop must use baseUrl.trim()');
  assert.match(
    settingsViewSource,
    /reasoning_effort: reasoningEffortTiers\.length > 0 \? \(reasoningEffort \|\| null\) : null,\s*\n\s*model: model\.trim\(\), base_url: baseUrl\.trim\(\),/,
    'doSave must gate reasoning_effort on the trimmed-input tiers and persist model.trim()/baseUrl.trim()',
  );
  assert.match(
    settingsViewSource,
    /reasoningEffortForModelSwitch\(\{ preset, model: nextModel, vendor, base_url: baseUrl\.trim\(\), endpoint_mode: endpointMode \}\)/,
    'chooseModel (in-form provider switch) must reset the effort on the same JS-trimmed base_url the tier hook and doSave see',
  );
});

test('a success notice degrades with its saved count when a late list refresh lands failed (late-refresh review)', () => {
  // The batch/single-row close inspects the published evidence ONCE; a newer
  // seq-fenced read still pending at that instant can resolve FAILED after
  // the green notice — loadModels then empties the roster under it. The
  // render-derived notice must keep the saved count and surface the refresh
  // warning for as long as the read stays degraded (the next healthy read
  // flips the line back to green); failure notices and count-less notices
  // pass through untouched.
  const start = settingsViewSource.indexOf('const liveModelsEvidence = typeof bridge.models?.readPublishedModelsEvidence');
  assert.ok(start >= 0, 'the late-refresh derivation must stay extractable');
  const endMarker = ': endpointAddResult;';
  const end = settingsViewSource.indexOf(endMarker, start);
  assert.ok(end > start, 'the derivation must end at the endpointAddNotice ternary');
  const blockSrc = settingsViewSource.slice(start, end + endMarker.length);
  const runDerivation = (env) => new Function(
    'bridge', 'bs', 'endpointAddResult', 'settingsCopy',
    `${blockSrc}\nreturn endpointAddNotice;`,
  )(env.bridge, env.bs, env.endpointAddResult, env.settingsCopy);
  const copy = {
    addedCountReloadFailed: (n, error) => `Added ${n} models; refresh failed: ${error}`,
    modelsListRefreshDegraded: 'degraded-copy',
  };
  const success = { ok: true, text: 'Added 2 models', addedCount: 2 };
  const liveFailedBridge = { models: { readPublishedModelsEvidence: () => ({ failed: true, seq: 9, models: [] }) } };
  const liveHealthyBridge = { models: { readPublishedModelsEvidence: () => ({ failed: false, seq: 9, models: [{ id: 'x' }] }) } };

  const degraded = runDerivation({ bridge: liveFailedBridge, bs: {}, endpointAddResult: success, settingsCopy: copy });
  assert.deepEqual(
    degraded,
    { ok: false, text: 'Added 2 models; refresh failed: degraded-copy' },
    'a degraded read swaps the green notice for the reload-failed form KEEPING the saved count',
  );
  assert.strictEqual(
    runDerivation({ bridge: liveHealthyBridge, bs: {}, endpointAddResult: success, settingsCopy: copy }),
    success,
    'a healthy read passes the success notice through untouched',
  );
  assert.deepEqual(
    runDerivation({ bridge: { models: {} }, bs: { modelsListLoadFailed: true }, endpointAddResult: success, settingsCopy: copy }),
    { ok: false, text: 'Added 2 models; refresh failed: degraded-copy' },
    'the props failure flag drives the swap when the bridge has no live-evidence reader',
  );
  assert.strictEqual(
    runDerivation({ bridge: { models: {} }, bs: { modelsListLoadFailed: false }, endpointAddResult: success, settingsCopy: copy }),
    success,
    'healthy props with no live reader keep the green notice',
  );
  const failureNotice = { ok: false, text: 'partial failure' };
  assert.strictEqual(
    runDerivation({ bridge: liveFailedBridge, bs: {}, endpointAddResult: failureNotice, settingsCopy: copy }),
    failureNotice,
    'an already-failing notice passes through (no double formatting)',
  );
  const countLessSuccess = { ok: true, text: 'Added some models' };
  assert.strictEqual(
    runDerivation({ bridge: liveFailedBridge, bs: {}, endpointAddResult: countLessSuccess, settingsCopy: copy }),
    countLessSuccess,
    'a success notice without a saved count cannot fabricate one — it passes through',
  );

  // Source pins: both success sites carry the count, and the status line (plus
  // the picker's addNotice) render the derived notice, not the raw state.
  assert.match(
    settingsViewSource,
    /setEndpointAddResult\(\{ ok: true, text: settingsCopy\.addedCount\(added\), addedCount: added \}\);/,
    'the batch success must keep the saved count on the notice',
  );
  assert.match(
    settingsViewSource,
    /setEndpointAddResult\(\{ ok: true, text: settingsCopy\.addedCount\(1\), addedCount: 1 \}\);/,
    'the single-row success must keep its count on the notice too (same late-refresh arm)',
  );
  assert.match(
    settingsViewSource,
    /endpointAddNotice\.ok \? 'text-\[#137333\] dark:text-\[#93D5A6\]' : 'text-\[#FF3B30\]'/,
    'the status line must color from the derived notice',
  );
  assert.match(
    settingsViewSource,
    /fetchModelsMessage \? fetchModelsMessage\.message : endpointAddNotice\.text/,
    'the status line must render the derived notice text',
  );
  assert.match(
    settingsViewSource,
    /addNotice=\{endpointAddNotice\}/,
    'the picker must receive the derived notice so its inline line cannot stay green either',
  );
});

test('batch closing floor: the discarded-read max fence and every-key present floor execute (round-8/14)', () => {
  const fenceStart = settingsViewSource.indexOf('const grantBatchClosingFloor = before => {');
  assert.ok(fenceStart > 0, 'grantBatchClosingFloor must stay extractable');
  const fenceEnd = settingsViewSource.indexOf('\n        };\n        try {', fenceStart);
  assert.ok(fenceEnd > fenceStart, 'grantBatchClosingFloor must end before the batch try block');
  const fenceSrc = settingsViewSource.slice(fenceStart, fenceEnd + '\n        };'.length);
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const fenceSrc = ${JSON.stringify(fenceSrc)};
const baseUrl = 'http://127.0.0.1:11434/v1';
const keys = [...modelDuplicationKeys('llama3', baseUrl, '', 'local_vllm')];
const primary = keys[0];
// A booking's companion identity keys (exact E: / local L: / Ollama O:) are
// booked and fenced per key, exactly like bookSaveOutcome books them.
const companion = keys[1];
const third = keys[2];
function makeGrant(readPublishedEvidence, closingGenBefore, batchBookings, registry) {
  const factory = new Function(
    'readPublishedEvidence', 'closing', 'batchBookings', 'inFlightModelCreates', 'savedIdentityPairs',
    fenceSrc + '; return grantBatchClosingFloor;',
  );
  // The ack-generation boundary moved into the shared closing box
  // (saveBatchRows back-fills it per write); the drive keeps passing the
  // bare gen value and wraps it here.
  return factory(readPublishedEvidence, { gen: closingGenBefore }, batchBookings, registry, savedIdentityPairs);
}
function runDiscarded(existing, afterSeq, ackGen, closingGenBefore, before, companionExisting, companionAckGen, thirdExisting, thirdAckGen) {
  const registry = makeRegistry();
  // bookSaveOutcome books EVERY identity key of the row, so the whole
  // booking's keys sit in committed when the closing read is discarded.
  for (const key of keys) registry.committed.add(key);
  if (existing != null) registry.requestSeqByKey.set(primary, existing);
  if (ackGen != null) registry.requestGenByKey.set(primary, ackGen);
  if (companionExisting != null) registry.requestSeqByKey.set(companion, companionExisting);
  if (companionAckGen != null) registry.requestGenByKey.set(companion, companionAckGen);
  if (thirdExisting != null) registry.requestSeqByKey.set(third, thirdExisting);
  if (thirdAckGen != null) registry.requestGenByKey.set(third, thirdAckGen);
  const booking = { keys: new Set(keys), primary };
  const after = afterSeq == null ? null : { seq: afterSeq, models: [], failed: false };
  makeGrant(() => after, closingGenBefore, [booking], registry)(before);
  return {
    primary: registry.requestSeqByKey.get(primary),
    companion: registry.requestSeqByKey.get(companion),
    third: registry.requestSeqByKey.get(third),
  };
}
function runPresent() {
  const registry = makeRegistry();
  for (const key of keys) registry.committed.add(key);
  const booking = { keys: new Set(keys), primary };
  const after = {
    seq: 5,
    failed: false,
    models: [{ id: 'saved', model: 'llama3', base_url: baseUrl, preset: 'local_vllm' }],
  };
  makeGrant(() => after, 0, [booking], registry)(0);
  return keys.filter((key) => registry.absentRetirable.has(key));
}
this.result = {
  staleKeepsHigherExisting: runDiscarded(10, 5, 7, 10, 4, null, null, 3, 9),
  companionKeepsOwnBooks: runDiscarded(1, 5, 1, 10, 4, 20, 2, 30, 2),
  neverBelowAckGen: runDiscarded(null, 5, 7, 10, 4, null, null, null, 11),
  allNull: runDiscarded(null, null, null, 5, 4),
  zeroSeqWithAckGen: runDiscarded(null, 0, 3, 1, 0, null, null, 4, null),
  presentFloor: runPresent(),
  keys,
};
`);
  assert.equal(result.keys.length, 3, 'the booking carries all three channels (E:/L:/O:) — a future channel addition must extend this fence coverage, not silently skip');
  assert.ok(result.keys[0].startsWith('E:'), 'the primary is the exact channel');
  assert.ok(result.keys[1].startsWith('L:'), 'the first companion is the local lane');
  assert.ok(result.keys[2].startsWith('O:'), 'the third booked channel is the Ollama alias');
  assert.equal(result.staleKeepsHigherExisting.primary, 10, 'max(existing, after, ackGen) keeps a higher prior fence');
  assert.equal(
    result.staleKeepsHigherExisting.companion, 5,
    'the discarded arm fences the companion identity key too (round-38 finding 8)',
  );
  assert.equal(
    result.staleKeepsHigherExisting.third, 9,
    'the discarded arm fences the third booked channel (O:) too, from its own ack generation',
  );
  assert.equal(result.companionKeepsOwnBooks.primary, 5, 'the primary fence still derives from the primary books');
  assert.equal(
    result.companionKeepsOwnBooks.companion, 20,
    'a companion key fences from its OWN books: its higher existing seq survives',
  );
  assert.equal(
    result.companionKeepsOwnBooks.third, 30,
    'the third channel fences from its OWN books the same way (per-key max, not the primary books)',
  );
  assert.equal(result.neverBelowAckGen.primary, 7, 'the discarded arm never installs a fence below the ack generation');
  assert.equal(result.neverBelowAckGen.companion, 5, 'the companion floor falls back to the accepted seq like the primary');
  assert.equal(result.neverBelowAckGen.third, 11, 'the third channel never fences below its own ack generation');
  assert.strictEqual(result.allNull.primary, null, 'with no fence inputs the discarded arm writes null (not undefined/NaN)');
  assert.strictEqual(
    result.allNull.companion, null,
    'the null fence reaches every booked key (a dropped companion fence would read undefined)',
  );
  assert.strictEqual(
    result.allNull.third, null,
    'the null fence reaches the third booked channel too (a sliced key loop would leave it undefined)',
  );
  assert.equal(result.zeroSeqWithAckGen.primary, 3, 'seq 0 is a real candidate; ackGen still wins when higher');
  assert.equal(result.zeroSeqWithAckGen.companion, 0, 'a bare after.seq of 0 still fences the companion key');
  assert.equal(result.zeroSeqWithAckGen.third, 4, 'a bare after.seq of 0 still fences the third channel (its higher existing book survives the per-key max)');
  assert.deepEqual(
    [...result.presentFloor].sort((left, right) => left.localeCompare(right)),
    [...result.keys].sort((left, right) => left.localeCompare(right)),
    'a present booking grants the absence floor to every identity key of the booking',
  );
});

test('form guard exempts stock firstRun rows only on fresh Add, never edit-mode collisions (review P3)', () => {
  const startMarker = '\n      const formKeys = modelDuplicationKeys(';
  const endMarker = '      const saveBlockedInFlight = inFlightHits(formKeys)';
  const start = settingsViewSource.indexOf(startMarker);
  const end = settingsViewSource.indexOf(endMarker, start);
  assert.ok(start > 0 && end > start, 'form identity guard block must stay extractable');
  const guardSlice = settingsViewSource.slice(start + 1, end);

  const runGuard = (opts) => runWithPickerLogic(`
${REGISTRY_SRC}
const inFlightModelCreates = makeRegistry();
inFlightModelCreates.committed = new Set();
inFlightModelCreates.committedExact = new Set();
inFlightModelCreates.listedPairs = ${JSON.stringify(opts.mirrorListedPairs || [])};
const {
  model, baseUrl, endpointMode, preset, vendor, initial, models, pendingSavedKeys,
} = ${JSON.stringify(opts)};
${guardSlice}
this.result = { duplicateSaved, introducedSaved, introducedMirror };
`);

  const stockRow = {
    id: 'default',
    model: 'gpt-6.1-sol',
    base_url: 'https://api.openai.com/v1',
    preset: 'openai',
    endpoint_mode: null,
    vendor: 'openai',
    first_run_synthesized: true,
  };
  const otherRow = {
    id: 'row-b',
    model: 'deepseek-flash',
    base_url: 'https://api.deepseek.com',
    preset: 'deepseek',
    endpoint_mode: null,
    vendor: 'deepseek',
    first_run_synthesized: false,
  };
  const baseOpts = {
    model: stockRow.model,
    baseUrl: stockRow.base_url,
    endpointMode: '',
    preset: 'openai',
    vendor: 'openai',
    pendingSavedKeys: [],
  };

  // Fresh Add (initial has no persisted id -> editingPair === null): colliding
  // with the stock firstRun row is exempt so native conversion can proceed.
  const freshAdd = runGuard({
    ...baseOpts,
    initial: { model: stockRow.model, base_url: stockRow.base_url, preset: 'openai' },
    models: [stockRow, otherRow],
  });
  assert.equal(freshAdd.introducedSaved, false, 'fresh Add collision with stock firstRun row stays exempt');
  assert.equal(freshAdd.duplicateSaved, false, 'fresh Add stock conversion keeps Save enabled');

  // Edit mode of ANOTHER row (initial.id = 'row-b', editingPair !== null)
  // colliding with the stock firstRun row must NOT be exempted: native
  // destination_conflicts refuses edit collisions with stock rows.
  const editOther = runGuard({
    ...baseOpts,
    initial: otherRow,
    models: [stockRow, otherRow],
  });
  assert.equal(editOther.introducedSaved, true, 'edit-mode collision with stock firstRun row is NOT exempted in saved list');
  assert.equal(editOther.duplicateSaved, true, 'edit-mode collision with stock row disables Save');

  // Edit mode's frozen mirror arm applies the identical rule.
  const stockPair = runWithPickerLogic(`
const row = ${JSON.stringify(stockRow)};
const p = identityPair(row.model, row.base_url, savedModelEffectiveRoute(row), row.preset);
p.firstRun = true;
p.id = row.id;
this.result = p;
`);
  const editMirror = runGuard({
    ...baseOpts,
    initial: otherRow,
    models: [otherRow],
    mirrorListedPairs: [stockPair],
  });
  assert.equal(editMirror.introducedMirror, true, 'edit-mode frozen mirror collision with stock row is NOT exempted');
  assert.equal(editMirror.duplicateSaved, true, 'edit-mode mirror collision blocks Save too');
  const freshMirror = runGuard({
    ...baseOpts,
    initial: { model: stockRow.model, base_url: stockRow.base_url, preset: 'openai' },
    models: [],
    mirrorListedPairs: [stockPair],
  });
  assert.equal(freshMirror.introducedMirror, false, 'fresh Add frozen mirror collision with stock row stays exempt');
  assert.equal(freshMirror.duplicateSaved, false, 'fresh Add mirror-only stock collision keeps Save enabled');
});

test('save refusal helpers: the full renderer localizes and falls back correctly', () => {
  const result = runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
const copy = {
  imageCapabilitySaveFailed: (m) => 'wrapped:' + m,
  modelSaveRefusals: { duplicate_identity: '已存在副本' },
  saveModelUnknownError: 'floored',
};
this.result = {
  classified: saveFailureText(copy, 'save_model: [refusal:duplicate_identity] model identity already exists'),
  unknownCode: saveFailureText(copy, 'save_model: [refusal:future_code] raw detail'),
  plainError: saveFailureText(copy, new Error('boom')),
  emptyError: saveFailureText(copy, new Error('')),
  whitespaceText: saveFailureText(copy, '   '),
  nonError: saveFailureText(copy, 'plain string failure'),
  bodyTwin: saveFailureBody(copy, 'save_model: [refusal:duplicate_identity] body text'),
  prototypeCode: refusalCopyFor(copy, 'constructor'),
  functionValueCode: refusalCopyFor({ modelSaveRefusals: { trap: () => 'no' } }, 'trap'),
  unknownCodeBody: saveFailureBody(copy, 'save_model: [refusal:future_code] raw detail'),
  nullBody: saveFailureBody(copy, null),
  emptyBody: saveFailureBody(copy, new Error('')),
  whitespaceBody: saveFailureBody(copy, '   '),
  containerShape: refusalCopyFor({ modelSaveRefusals: { duplicate_identity: '容器形状' } }, 'duplicate_identity'),
  mapShape: refusalCopyFor({ duplicate_identity: '裸映射' }, 'duplicate_identity'),
  noRendererCopy: saveFailureText({}, 'save_model: [refusal:future_code] raw detail'),
};
`);
  assert.equal(result.classified, '已存在副本', 'a classified refusal must render the localized copy verbatim');
  assert.equal(result.unknownCode, 'wrapped:save_model: raw detail', 'an unknown code must strip the token and keep the generic renderer (the command prefix stays, as today)');
  assert.equal(result.plainError, 'wrapped:boom', 'a plain Error must keep the generic renderer with its message');
  assert.equal(result.emptyError, 'wrapped:floored', 'an Error with an empty message must FLOOR to the generic unknown-failure copy under the banner wrapper too — the pre-stringifying setters turn an Error(\'\') into the empty string, and rendering "Save failed: " with a dangling colon or the literal "Error" is the exact degradation the floor exists to prevent (round-5 review)');
  assert.equal(result.whitespaceText, 'wrapped:floored', 'a whitespace-only detail must floor the same way under the banner wrapper (a blank suffix is not a readable fallback)');
  assert.equal(result.nonError, 'wrapped:plain string failure', 'a thrown string must render through the generic renderer');
  assert.equal(result.bodyTwin, '已存在副本', 'the body-only twin must localize a classified refusal');
  assert.equal(result.unknownCodeBody, 'save_model: raw detail', 'the body-only twin must strip an unknown token');
  assert.equal(result.nullBody, 'floored', 'a rejection carrying null must floor to the generic unknown-failure copy — the localized partial template renders the reason after a trailing colon, so an empty body would show a dangling colon (round-4-4 review)');
  assert.equal(result.emptyBody, 'floored', "an Error('') must floor the same way instead of rendering an empty detail under the generic wrapper");
  assert.equal(result.whitespaceBody, 'floored', 'a whitespace-only body must floor instead of rendering a blank reason in the batch join');
  assert.equal(result.prototypeCode, null, 'a prototype key like constructor must not resolve as refusal copy');
  assert.equal(result.functionValueCode, null, 'a function-valued dictionary entry must not resolve as refusal copy — the same typeof guard the shared lookup copies carry (round-5 review drift fix)');
  assert.equal(result.containerShape, '容器形状', 'refusalCopyFor takes the uiSettingsDetail CONTAINER (it reads .modelSaveRefusals off its argument)');
  assert.equal(result.mapShape, null, 'passing the bare modelSaveRefusals map resolves nothing — the composer regression this pins (round-37)');
  assert.equal(result.noRendererCopy, 'save_model: raw detail', 'a copy object without the generic renderer must fall through to the raw detail instead of throwing — the defensive typeof branch in saveFailureText (round-38 review)');
});
