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
const bridgeDir = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge');

/** 通用 feature 装载器：vm 加载 IIFE(window) 形态的桥 feature 文件。 */
function loadFeature(fileName, state, contextOverrides) {
  const root = {};
  const src = fs.readFileSync(path.join(bridgeDir, fileName), 'utf8');
  vm.runInNewContext(fs.readFileSync(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8') + '\n' + src, {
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

const settingsViewSource = fs.readFileSync(path.join(here, '..', 'src', 'features', 'settings', 'SettingsView.jsx'), 'utf8');
const endpointPickerSource = fs.readFileSync(path.join(here, '..', 'src', 'features', 'settings', 'endpoint-model-picker.jsx'), 'utf8');
const pickerLogicSource = fs.readFileSync(path.join(here, '..', 'src', 'features', 'settings', 'endpoint-model-picker-logic.js'), 'utf8');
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
  const genuineCalls = result.calls.filter(ids => !ids.includes('s1'));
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
  const confirmStart = settingsViewSource.indexOf('async function confirmAddAllEndpointModels() {');
  assert.ok(confirmStart > 0, 'confirmAddAllEndpointModels must still exist');
  const rowKeysMatch = settingsViewSource.slice(confirmStart).match(/const rowKeys = [^\n]*;/);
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
  // reads the same state the real call site would leave behind.
  registry.committed.add(key);
  if (opts && opts.exactKey) {
    registry.committedExact.add(opts.exactKey);
    registry.exactByKey.set(key, opts.exactKey);
  }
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
};
`);
  assert.equal(result.keys.length, 3, 'the fixture must exercise all three identity channels');
  assert.deepEqual(result.booked, result.keys, 'every identity key must be booked — dropping the O: channel let a colliding custom row dispatch a save the backend then refuses');
  assert.deepEqual(result.committed, result.keys, 'the committed book must carry every channel');
  assert.equal(result.companions, 1, 'the exact companion still travels with the primary booking only');
  assert.equal(result.everyKeyFloor, true, 'each booked key carries its own absence floor when the chain ran ok/failed');
  assert.equal(result.everyKeySeq, true, 'each booked key carries the chain requestSeq fence');
  assert.notEqual(result.companionOfPrimary, result.primary, 'the companion is the companion key, not the primary key');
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
});

test('add-all loop: a refused row must not abort the batch, and the partial result keeps the picker open (round-4)', async () => {
  // REVIEW round-4: the per-row catch partial-add fix was pinned only by two
  // smoke source regexes, while this file's own convention (commit b124a45d2)
  // is to execute the shipped source. The batch loop is extracted the same
  // way as handleLocalModelAdd above and driven with a mid-batch refusal: the
  // batch must CONTINUE (a later row still saves and counts), the partial
  // text must carry the refusal, the picker must stay open, and the full
  // success must still close it.
  const start = settingsViewSource.indexOf('const rowFailures = [];');
  assert.ok(start > 0, 'the batch loop must still latch rowFailures');
  const successTextAt = settingsViewSource.indexOf('settingsCopy.addedCount(added)', start);
  assert.ok(successTextAt > 0, 'the all-success branch must follow the loop');
  const endMarker = 'setEndpointPickerOpen(false);';
  const end = settingsViewSource.indexOf(endMarker, successTextAt);
  assert.ok(end > successTextAt, 'the batch tail must stay extractable');
  const slice = settingsViewSource.slice(start, end + endMarker.length);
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
  modelSaveRefusals: { duplicate_identity: '该身份已存在' },
  unknownSaveFailure: 'an unknown row failure',
};
const BATCH_LOOP_PARAMS = [
  'addable', 'confirmBaseUrl', 'confirmPreset', 'endpointMode', 'vendor',
  'inFlightHits', 'keysHit', 'inFlightModelCreates', 'endpointGenuineSavedKeys',
  'pendingSavedKeys', 'registerInFlightKeys', 'batchBookings', 'onSave',
  'buildEndpointModelPayload', 'batchReloadAvailable', 'bridge', 'bookSaveOutcome',
  'readPublishedEvidence', 'readModelsReadGeneration', 'closingSeqBefore',
  'closingGenBefore', 'grantBatchClosingFloor', 'settingsCopy',
  'setEndpointAddResult', 'setEndpointPickerOpen', 'added',
];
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
    inFlightHits: () => false,
    keysHit,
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
    batchReloadAvailable: false,
    bridge: {},
    bookSaveOutcome: () => {},
    readPublishedEvidence: () => null,
    readModelsReadGeneration: () => null,
    closingSeqBefore: 0,
    closingGenBefore: 0,
    grantBatchClosingFloor: () => { calls.floors += 1; },
    settingsCopy,
    setEndpointAddResult: (r) => calls.addResults.push(r),
    setEndpointPickerOpen: (open) => { if (open === false) calls.pickerCloses += 1; },
    added: 0,
  };
  const loopFn = new Function(BATCH_LOOP_PARAMS.join(','), 'return (async () => {\\n' + ${JSON.stringify(slice)} + '\\n})();');
  return loopFn(...BATCH_LOOP_PARAMS.map((name) => args[name])).then(() => calls);
}
this.result = { partial: runBatch('failBeta'), dual: runBatch('failBetaAndGamma'), nullRejection: runBatch('failNull'), allOk: runBatch('allOk') };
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
  // Round-6 review: the null-safe reason map must degrade a rejection
  // carrying null (no message to read) instead of throwing inside the
  // formatting — a `String(e.message)` revert throws here and loses both
  // the refusal reasons and the landed count. Under the shared helper the
  // degradation floors to the generic unknown-failure copy
  // (parseSaveRefusal String()-es its fallback with ?? '', and
  // saveFailureBody floors the empty result), so the notice keeps the
  // landed count AND a readable reason instead of a dangling template
  // colon (round-4-4 review).
  const nullRejection = await result.nullRejection;
  assert.deepEqual([...nullRejection.saves], ['alpha', 'beta', 'gamma', 'delta'], 'a null rejection must not abort the batch either');
  assert.equal(
    nullRejection.addResults[0].text,
    'partial-3:an unknown row failure',
    'a null rejection floors to the generic unknown-failure copy without throwing; the landed count still surfaces',
  );
  assert.equal(nullRejection.pickerCloses, 0, 'the picker stays open on the null-rejection path');
  assert.equal(allOk.saves.length, 4, 'positive control: every row saves when none refuses');
  assert.equal(allOk.addResults[0].text, 'all-4', 'positive control: the full count is reported');
  assert.equal(allOk.pickerCloses, 1, 'positive control: the picker closes on full success');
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
function makeGrant(readPublishedEvidence, closingGenBefore, batchBookings, registry) {
  const factory = new Function(
    'readPublishedEvidence', 'closingGenBefore', 'batchBookings', 'inFlightModelCreates', 'savedIdentityPairs',
    fenceSrc + '; return grantBatchClosingFloor;',
  );
  return factory(readPublishedEvidence, closingGenBefore, batchBookings, registry, savedIdentityPairs);
}
function runDiscarded(existing, afterSeq, ackGen, closingGenBefore, before) {
  const registry = makeRegistry();
  registry.committed.add(primary);
  if (existing != null) registry.requestSeqByKey.set(primary, existing);
  if (ackGen != null) registry.requestGenByKey.set(primary, ackGen);
  const booking = { keys: new Set(keys), primary };
  const after = afterSeq == null ? null : { seq: afterSeq, models: [], failed: false };
  makeGrant(() => after, closingGenBefore, [booking], registry)(before);
  return registry.requestSeqByKey.get(primary);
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
  staleKeepsHigherExisting: runDiscarded(10, 5, 7, 10, 4),
  neverBelowAckGen: runDiscarded(null, 5, 7, 10, 4),
  allNull: runDiscarded(null, null, null, 5, 4),
  zeroSeqWithAckGen: runDiscarded(null, 0, 3, 1, 0),
  presentFloor: runPresent(),
  keys,
};
`);
  assert.equal(result.staleKeepsHigherExisting, 10, 'max(existing, after, ackGen) keeps a higher prior fence');
  assert.equal(result.neverBelowAckGen, 7, 'the discarded arm never installs a fence below the ack generation');
  assert.strictEqual(result.allNull, null, 'with no fence inputs the discarded arm writes null (not undefined/NaN)');
  assert.equal(result.zeroSeqWithAckGen, 3, 'seq 0 is a real candidate; ackGen still wins when higher');
  assert.deepEqual(
    [...result.presentFloor].sort((left, right) => left.localeCompare(right)),
    [...result.keys].sort((left, right) => left.localeCompare(right)),
    'a present booking grants the absence floor to every identity key of the booking',
  );
});

test('save refusal helpers: the full renderer localizes and falls back correctly', () => {
  const result = runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
const copy = {
  imageCapabilitySaveFailed: (m) => 'wrapped:' + m,
  modelSaveRefusals: { duplicate_identity: '已存在副本' },
  unknownSaveFailure: 'floored',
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
  emptyRejection: rejectionMessage(new Error('')),
  nullRejection: rejectionMessage(null),
  undefRejection: rejectionMessage(undefined),
  blankMessageError: rejectionMessage({ message: '' }),
  plainStringRejection: rejectionMessage('plain'),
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
  // Round-6 review R1: the shared extraction collapses the degraded
  // shapes to the empty string so the floored copy is what the live banner
  // renders (the SettingsView gates test `!== null`, pinned in the census).
  assert.equal(result.emptyRejection, '', 'Error(\'\') must degrade to the empty message string, not "Error"');
  assert.equal(result.nullRejection, '', 'null must degrade to the empty message string, not "null"');
  assert.equal(result.undefRejection, '', 'undefined must degrade to the empty message string');
  assert.equal(result.blankMessageError, '', 'a message field that IS the empty string must degrade to empty');
  assert.equal(result.plainStringRejection, 'plain', 'a thrown string stays the message itself');
});
