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
import { dict } from './helpers/i18n-all.js';
import { parseSaveRefusal, refusalCopyFor, saveFailureBody, saveFailureText } from '../src/features/settings/save-refusal-logic.js';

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

// Quarantine recovery (PR #1014 round-2): the localized quarantine copy tells
// the user to reopen Settings and re-add from the model list, but the stale
// in-memory list still shows the removed record. The bridge saveModel must
// best-effort refresh models + settings on that exact refusal before
// rethrowing the original error (and must not touch the list for other
// refusals).
test('saveModel refreshes models and settings after a quarantine refusal, then rethrows', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('save_model: [refusal:settings_read_quarantined] settings file quarantined');
  const dSave = rt.defer('save_model');
  const pending = rt.api.saveModel({ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' });
  dSave.reject(rejection);
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must be rethrown unchanged');
    return true;
  });
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model', 'list_models', 'get_settings'],
    'a settings_read_quarantined refusal must refresh the model list and settings before rethrowing so the copy reopen/re-add instructions actually work',
  );
});

// Removed-record recovery (PR #1014 round-6 review P2): the
// record_removed_during_edit refusal has the same stale-list shape — another
// writer removed the selected record mid-edit, the display list still shows
// the removed row, so the copy's "reopen the model list / edit the current
// record" instruction would offer the same failing edit and the duplicate
// check would block re-adding the same identity. The bridge must refresh on
// that token too, so the authoritative list (which omits the removed record)
// backs the copy's edit/re-add instructions — and the successful
// authoritative read must actually publish that list (the stale row leaves
// the display and the duplicate protection mirror) so re-adding works.
test('saveModel refreshes models and settings after a removed-record refusal, then rethrows', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('save_model: [refusal:record_removed_during_edit] the selected model was removed while this editor was open; reopen the model list and edit the current record');
  // The stale pre-removal world: the display list still shows the record a
  // concurrent writer already removed.
  const removedRow = { id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' };
  const survivorRow = { id: 'm2', model: 'm2', base_url: 'http://127.0.0.1:8001/v1' };
  rt.state.savedModels = [removedRow, survivorRow];
  rt.state.lastConfirmedModels = [removedRow, survivorRow];
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel({ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' }, { editIntent: true });
  dSave.reject(rejection);
  // The authoritative read (started by the refusal-triggered refresh) omits
  // the removed record — the same world a later re-add of the identity sees.
  dList.resolve({ models: [survivorRow], active_model_id: 'm2' });
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must be rethrown unchanged');
    return true;
  });
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model', 'list_models', 'get_settings'],
    'a record_removed_during_edit refusal must refresh the model list and settings before rethrowing so the copy edit/re-add instructions actually work',
  );
  assert.deepEqual(
    rt.state.savedModels,
    [survivorRow],
    'the successful authoritative read must publish the current list — the removed row must leave the display list so re-adding its identity is not blocked by the duplicate check',
  );
  assert.deepEqual(
    [...rt.state.lastConfirmedModels],
    [survivorRow],
    'the confirmed mirror must be replaced by the authoritative list too (a stale retained row would keep the identity frozen for the form guard)',
  );
});

// Replaced-source recovery (PR #1014 round-7 review P2): the
// settings_read_source_replaced copy tells the user to "reload the app (or
// close and reopen Settings) and check the current settings.json and the
// model list" — but no read ever FAILED here (the stale in-memory list was
// loaded successfully before another writer replaced the file), so the
// degraded banner/retry path never arms and reopening Settings remounts the
// SAME cached list. The stale row also keeps the editor's seeds stale: with
// the file's record now carrying a different output limit, a name-only edit
// would write the cached value back. The bridge must refresh models +
// settings on that token too, so the authoritative list backs the copy's
// check-the-list instruction and the reopen actually shows fresh records.
test('saveModel refreshes models and settings after a replaced-source refusal, then rethrows', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('save_model: [refusal:settings_read_source_replaced] settings read degraded: settings.json could not be parsed; different live bytes now answer at settings.json');
  // The stale pre-replacement world: the cached display list still shows the
  // record as the editor seeded it (max_output_tokens 2048), while the file
  // that replaced the unparseable bytes carries the same identity with a
  // different limit.
  const staleRow = { id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1', max_output_tokens: 2048 };
  const freshRow = { id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1', max_output_tokens: 4096 };
  rt.state.savedModels = [staleRow];
  rt.state.lastConfirmedModels = [staleRow];
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel({ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' }, { editIntent: true });
  dSave.reject(rejection);
  // The authoritative read (started by the refusal-triggered refresh) sees
  // the replaced file's record.
  dList.resolve({ models: [freshRow], active_model_id: 'm1' });
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must be rethrown unchanged');
    return true;
  });
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model', 'list_models', 'get_settings'],
    'a settings_read_source_replaced refusal must refresh the model list and settings before rethrowing — the copy sends the user to check a list that reopening alone would render from the stale cache',
  );
  assert.deepEqual(
    rt.state.savedModels,
    [freshRow],
    'the refresh must publish the replaced file\'s record — a later reopen renders it and a name-only edit can no longer write the cached 2048 output limit back',
  );
  assert.deepEqual(
    [...rt.state.lastConfirmedModels],
    [freshRow],
    'the confirmed mirror must be replaced by the authoritative list so the duplicate guard judges against the file\'s truth',
  );
});

// The refresh must handle a failed read explicitly without masking the
// refusal: the shared loader degrades (clears the displayed list, sets the
// failed marker that arms the degraded banner + retry button) and the
// original refusal still reaches the editor.
test('a failed refresh after a replaced-source refusal arms the degraded state, the refusal still surfaces', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('save_model: [refusal:settings_read_source_replaced] settings read degraded: settings.json could not be parsed; different live bytes now answer at settings.json');
  rt.state.savedModels = [{ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' }];
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel({ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' }, { editIntent: true });
  dSave.reject(rejection);
  dList.reject(new Error('refresh read failure'));
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must surface even when the refresh read fails');
    return true;
  });
  assert.equal(
    rt.state.modelsListLoadFailed,
    true,
    'the failed refresh read must arm the explicit degraded marker (banner + retry) instead of leaving a stale list silently',
  );
  assert.equal(
    rt.state.savedModels.length,
    0,
    'the failed read clears the displayed list per the shared loader contract',
  );
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model', 'list_models', 'get_settings'],
    'the settings refresh still runs after the failed list read',
  );
});

// Reopen + duplicate guard proof (PR #1014 round-7 review item 1, zhuowp):
// drives the REAL shipped saveModel + REAL SettingsView mirror effect on the
// reviewer's exact scenario — start with M loaded, hit a single-save
// settings_read_source_replaced refusal after another writer replaced
// settings.json without M, then reopen Settings (remount). The displayed
// list must omit M and the duplicate guard (inFlightModelCreates.listedGenuine)
// must release M so M can be re-added.
test('single replaced-source refusal -> reopen clears removed model M from display and duplicate guard', async () => {
  const rt = loadSettingsFeature();
  const mirrorBody = extractMirrorEffectBody();
  const modelM = { id: 'm1', model: 'm-removed', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm', max_output_tokens: 2048 };
  rt.state.savedModels = [modelM];
  rt.state.lastConfirmedModels = [modelM];
  rt.state.modelsListLoadFailed = false;
  // Before refusal: mount SettingsView mirror effect — M is in listedGenuine.
  const before = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(mirrorBody)});
const registry = makeRegistry();
const live = { seq: 1, models: ${JSON.stringify([modelM])}, failed: false };
effect(
  ${JSON.stringify({ modelsListLoadFailed: false, lastConfirmedModels: [modelM] })},
  ${JSON.stringify([modelM])},
  savedModelKeys,
  savedIdentityPairs,
  registry,
  { models: { readPublishedModelsEvidence: () => live } },
  () => false,
  () => {},
  () => {},
  live,
);
const mKeys = [...modelDuplicationKeys('m-removed', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'm-removed', 'http://127.0.0.1:8000/v1', ''), 'local_vllm')];
this.result = {
  mKeys,
  listedGenuine: [...registry.listedGenuine],
};
`);
  assert.ok(before.mKeys.length > 0, 'precondition: modelDuplicationKeys yields identity keys');
  assert.ok(
    before.mKeys.some((k) => before.listedGenuine.includes(k)),
    'precondition: M starts in the duplicate guard',
  );

  // Single save hits settings_read_source_replaced; another writer wrote valid
  // settings without M.
  const rejection = new Error('save_model: [refusal:settings_read_source_replaced] settings read degraded: settings.json could not be parsed; different live bytes now answer at settings.json');
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel(modelM, { editIntent: true });
  dSave.reject(rejection);
  dList.resolve({ models: [], active_model_id: null });
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => error === rejection);

  // Reopen Settings: mount reads the refreshed bridge state + live published
  // evidence (seq 2, models [], failed false).
  const reopened = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(mirrorBody)});
const registry = makeRegistry();
const bs = ${JSON.stringify({ modelsListLoadFailed: rt.state.modelsListLoadFailed, lastConfirmedModels: [...rt.state.lastConfirmedModels] })};
const savedModels = ${JSON.stringify([...rt.state.savedModels])};
const live = { seq: 2, models: savedModels, failed: bs.modelsListLoadFailed };
effect(
  bs,
  savedModels,
  savedModelKeys,
  savedIdentityPairs,
  registry,
  { models: { readPublishedModelsEvidence: () => live } },
  () => false,
  () => {},
  () => {},
  live,
);
const mKeys = [...modelDuplicationKeys('m-removed', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'm-removed', 'http://127.0.0.1:8000/v1', ''), 'local_vllm')];
this.result = {
  displayed: savedModels,
  degradedBanner: bs.modelsListLoadFailed || live.failed,
  stillBlocked: mKeys.some((k) => registry.listedGenuine.has(k)),
};
`);
  assert.equal(
    reopened.displayed.length,
    0,
    'after single refusal + reopen, displayed records must reflect the authoritative empty list (no stale M)',
  );
  assert.equal(
    reopened.degradedBanner,
    false,
    'authoritative refresh succeeded, so no failed-read banner should appear',
  );
  assert.equal(
    reopened.stillBlocked,
    false,
    'duplicate guard must release M after the authoritative refresh proved M is gone, allowing re-add',
  );
});

// Degraded fallback refresh proof (PR #1014 round-7 review item 1): if
// list_models returns the backend fallback payload ({ fallback: true, models: [] })
// during the refusal-triggered refresh, the bridge must still run loadSettings,
// rethrow the original refusal, clear displayed rows, arm the degraded banner
// + retry button, and keep the duplicate guard frozen via lastConfirmedModels.
test('fallback-degraded refresh after a replaced-source refusal arms degraded banner and keeps duplicate guard frozen', async () => {
  const rt = loadSettingsFeature();
  const mirrorBody = extractMirrorEffectBody();
  const modelM = { id: 'm1', model: 'm-frozen', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' };
  rt.state.savedModels = [modelM];
  rt.state.lastConfirmedModels = [modelM];
  rt.state.modelsListLoadFailed = false;
  const rejection = new Error('save_model: [refusal:settings_read_source_replaced] settings read degraded');
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel(modelM, { editIntent: true });
  dSave.reject(rejection);
  dList.resolve({ fallback: true, models: [] });
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => error === rejection);

  assert.equal(rt.state.modelsListLoadFailed, true, 'fallback response must arm modelsListLoadFailed (banner + retry)');
  assert.deepEqual([...rt.state.savedModels], [], 'fallback response clears displayed rows');
  assert.deepEqual([...rt.state.lastConfirmedModels], [modelM], 'fallback response retains lastConfirmedModels');
  assert.deepEqual([...rt.calls.invoke], ['save_model', 'list_models', 'get_settings']);

  const reopened = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(mirrorBody)});
const registry = makeRegistry();
const bs = ${JSON.stringify({ modelsListLoadFailed: rt.state.modelsListLoadFailed, lastConfirmedModels: [...rt.state.lastConfirmedModels] })};
const savedModels = ${JSON.stringify([...rt.state.savedModels])};
const live = { seq: 1, models: savedModels, failed: bs.modelsListLoadFailed };
effect(
  bs,
  savedModels,
  savedModelKeys,
  savedIdentityPairs,
  registry,
  { models: { readPublishedModelsEvidence: () => live } },
  () => false,
  () => {},
  () => {},
  live,
);
const mKeys = [...modelDuplicationKeys('m-frozen', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'm-frozen', 'http://127.0.0.1:8000/v1', ''), 'local_vllm')];
this.result = {
  degradedBanner: bs.modelsListLoadFailed || live.failed,
  stillBlocked: mKeys.some((k) => registry.listedGenuine.has(k)),
};
`);
  assert.equal(reopened.degradedBanner, true, 'reopen must display the degraded banner + retry button');
  assert.equal(
    reopened.stillBlocked,
    true,
    'duplicate guard must stay frozen from lastConfirmedModels when the refresh degrades',
  );
});

test('saveModel does not refresh the model list on a non-quarantine refusal', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('[refusal:duplicate_identity] duplicate model identity');
  const dSave = rt.defer('save_model');
  const pending = rt.api.saveModel({ id: 'm1' });
  dSave.reject(rejection);
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must be rethrown unchanged');
    return true;
  });
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model'],
    'only the quarantine, removed-record, replaced-source and source-changed refusals trigger the recovery refresh; other refusals leave the list alone',
  );
});

// Source-changed recovery (PR #1014 round-7 review item 2): when the byte
// recheck diverges BEFORE any backup copy is taken, the refusal rides its own
// wire code `settings_read_source_changed` with conservative reload-and-check
// guidance (no removal advice, no backup promise). The bridge must refresh
// models and settings on that token too so reopening Settings shows the live
// file's list rather than the stale cache.
test('saveModel refreshes models and settings after a source-changed refusal, then rethrows', async () => {
  const rt = loadSettingsFeature();
  const rejection = new Error('save_model: [refusal:settings_read_source_changed] settings read degraded: settings.json could not be parsed when this load read it, but the file changed on disk while it was being parsed');
  const staleRow = { id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1', max_output_tokens: 2048 };
  const freshRow = { id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1', max_output_tokens: 4096 };
  rt.state.savedModels = [staleRow];
  rt.state.lastConfirmedModels = [staleRow];
  const dSave = rt.defer('save_model');
  const dList = rt.defer('list_models');
  const dSettings = rt.defer('get_settings');
  const pending = rt.api.saveModel({ id: 'm1', model: 'm1', base_url: 'http://127.0.0.1:8000/v1' }, { editIntent: true });
  dSave.reject(rejection);
  dList.resolve({ models: [freshRow], active_model_id: 'm1' });
  dSettings.resolve({ settings: {} });
  await assert.rejects(pending, (error) => {
    assert.equal(error, rejection, 'the original refusal must be rethrown unchanged');
    return true;
  });
  assert.deepEqual(
    [...rt.calls.invoke],
    ['save_model', 'list_models', 'get_settings'],
    'a settings_read_source_changed refusal must refresh models and settings before rethrowing',
  );
  assert.deepEqual(
    [...rt.state.savedModels],
    [freshRow],
    'the refresh must publish the live file\'s record',
  );
});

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
  assert.equal(rt.state.activeModelId, null, 'a failed read must clear the previously seeded activeModelId');
  const d3 = rt.defer('list_models');
  const p3 = rt.api.loadModels();
  d3.resolve({ models: [{ id: 'b' }], active_model_id: 'b' });
  await p3;
  assert.equal(rt.state.lastConfirmedModels.length, 1, '成功读取(含真实删除后的刷新)替换快照');
  assert.equal(rt.state.lastConfirmedModels[0].id, 'b', '快照元素替换为新读取');
  assert.equal(rt.state.modelsListLoadFailed, false, '成功读取清零失败标记');
});

test('loadModels clears a seeded activeModelId on both failed and degraded fallback reads', async () => {
  const rt = loadSettingsFeature();
  const seedActive = async (id) => {
    const d = rt.defer('list_models');
    const p = rt.api.loadModels();
    d.resolve({ models: [{ id }], active_model_id: id });
    await p;
    assert.equal(rt.state.activeModelId, id, 'preceding successful load seeds a non-null activeModelId');
  };
  await seedActive('seeded-before-catch');
  const dCatch = rt.defer('list_models');
  const pCatch = rt.api.loadModels();
  dCatch.reject(new Error('current read failure'));
  await pCatch.catch(() => {});
  assert.equal(rt.state.activeModelId, null, 'catch arm must clear a previously non-null activeModelId');
  assert.equal(rt.state.modelsListLoadFailed, true, 'catch arm marks the read failed');

  await seedActive('seeded-before-fallback');
  const dFallback = rt.defer('list_models');
  const pFallback = rt.api.loadModels();
  dFallback.resolve({ models: [{ id: 'degraded-default' }], active_model_id: 'degraded-default', fallback: true });
  await pFallback;
  assert.equal(rt.state.activeModelId, null, 'fallback:true degraded arm must clear activeModelId too');
  assert.equal(rt.state.savedModels.length, 0, 'fallback arm clears the displayed list');
  assert.equal(rt.state.modelsListLoadFailed, true, 'fallback arm marks the read failed');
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

test('the shipped in-flight registry construction is executed, not merely re-declared (round-1014)', () => {
  // REGISTRY_SRC above RE-DECLARES the module-level registry shape for the
  // other realms; drift between that re-declaration and the SHIPPED
  // construction was invisible: deleting a shipped initializer
  // (committedExact/exactByKey were the live risk — markSaveCommitted
  // dereferences both on first booking) passed every suite while production
  // crashed with a TypeError. Extract the shipped construction block and
  // EXECUTE it, then require every initialized field and its Set/Map type
  // at runtime — no source-substring gate, so a deleted initializer fails
  // on the missing runtime field itself.
  const startMark = 'const inFlightModelCreates = new Set();';
  const start = settingsViewSource.indexOf(startMark);
  assert.ok(start > 0, 'the shipped registry declaration must stay extractable');
  const endMark = 'inFlightModelCreates.acceptedAbsence = new Set();';
  const endAt = settingsViewSource.indexOf(endMark, start);
  assert.ok(endAt > start, 'the shipped registry attachments must stay extractable');
  const block = settingsViewSource.slice(start, endAt + endMark.length);
  const result = JSON.parse(JSON.stringify(runWithPickerLogic(`
${REGISTRY_SRC}
${block}
// The complete set of 8 fields the shipped construction block attaches
// (booking, retirement, tombstones, seq/generation fences, exact companion
// books). listedGenuine/listedPairs are attached by the mirror effect at
// runtime, NOT by this construction, so they stay outside the parity list.
const REQUIRED = ['committed', 'absentRetirable', 'listed', 'requestSeqByKey', 'requestGenByKey', 'committedExact', 'exactByKey', 'acceptedAbsence'];
const MAP_KEYS = ['requestSeqByKey', 'requestGenByKey', 'exactByKey'];
const missing = REQUIRED.filter((key) => {
  const expectedType = MAP_KEYS.includes(key) ? Map : Set;
  return !(inFlightModelCreates[key] instanceof expectedType);
});
this.result = { missing, isSet: inFlightModelCreates instanceof Set };
`)));
  assert.equal(result.isSet, true, 'the shipped registry must still be a Set at its core');
  assert.deepEqual(
    result.missing,
    [],
    'executing the shipped construction must produce every required Set/Map field — a deleted initializer (committedExact/exactByKey were the audited risk) fails this runtime parity check (round-1014 review)',
  );
});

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

test('mirror effect: bookedGen fallback arm (no requestSeqByKey) pins strict > and >0 fence (deferred booking lane)', () => {
  const body = extractMirrorEffectBody();
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const preWriteList = [{ id: 'other', model: 'other', base_url: 'https://x/v1' }];
const keys = modelDuplicationKeys('demo', 'http://127.0.0.1:8000/v1', draftEffectiveRoute('', 'local_vllm', 'demo', 'http://127.0.0.1:8000/v1', ''), 'local_vllm');
const primary = [...keys][0];
function runGenOnlyPass(pairedEvidence) {
  const registry = makeRegistry();
  registry.committed.add(primary);
  // Floor-less deferred booking with NO requestSeqByKey: bookedSeq == null so
  // only the bookedGen fallback arm decides retirement (kills deleting that
  // arm or loosening > to >= or > 0).
  registry.requestGenByKey.set(primary, 5);
  let retiredBumps = 0;
  effect(
    { modelsListLoadFailed: false },
    preWriteList,
    savedModelKeys,
    savedIdentityPairs,
    registry,
    { models: { readPublishedModelsEvidence: () => ({ seq: pairedEvidence.seq, models: [], failed: false }) } },
    () => false,
    () => {},
    (updater) => { retiredBumps += 1; void updater; },
    pairedEvidence,
  );
  return { survived: registry.committed.has(primary), retiredBumps };
}
this.result = {
  olderGen: runGenOnlyPass({ seq: 3, models: [], failed: false }),
  equalGen: runGenOnlyPass({ seq: 5, models: [], failed: false }),
  newerGen: runGenOnlyPass({ seq: 6, models: [], failed: false }),
};
`);
  assert.equal(result.olderGen.survived, true, 'older paired read (seq 3 <= bookedGen 5) must not retire floor-less gen-only booking');
  assert.equal(result.olderGen.retiredBumps, 0);
  assert.equal(result.equalGen.survived, true, 'seq === bookedGen (5) must NOT retire (strict > kills >= and >0 mutants; deleting arm also caught by newerGen control)');
  assert.equal(result.equalGen.retiredBumps, 0);
  assert.equal(result.newerGen.survived, false, 'positive control: seq 6 > bookedGen 5 DOES retire floor-less gen-only booking (deleting bookedGen arm fails here)');
  assert.equal(result.newerGen.retiredBumps, 1);
});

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
  let lastBumpUpdater = null;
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
    (updater) => { retiredBumps += 1; lastBumpUpdater = updater; },
    pairedEvidence,
  );
  return {
    survived: registry.committed.has(primary),
    retiredBumps,
    updaterFromOne: lastBumpUpdater ? lastBumpUpdater(1) : null,
  };
}
this.result = {
  stalePairing: runPass({ seq: 1, models: preWriteList, failed: false }),
  equalPairing: runPass({ seq: 2, models: [], failed: false }),
  freshPairing: runPass({ seq: 5, models: [], failed: false }),
};
`);
  assert.equal(result.stalePairing.survived, true, 'a pre-write list paired with post-write evidence must NOT retire the booking (the absence belongs to the older read)');
  assert.equal(result.stalePairing.retiredBumps, 0, 'the stale pairing must not even flush a retirement re-render');
  assert.equal(result.equalPairing.survived, true, 'evidence at EXACTLY the booked seq is not newer than the booking — an off-by-one `>=` fence would retire a deferred booking here');
  assert.equal(result.equalPairing.retiredBumps, 0, 'an equal-seq observation must not trigger a retirement re-render either');
  assert.equal(result.freshPairing.survived, false, 'positive control: a post-write paired read that lacks the identity still retires it');
  // Round-1014 review: the retirement re-render bump (SettingsView's
  // `if (retired) setJustSavedVersion(...)`) used to be observable only in
  // the negative — a revert that deleted the bump passed every suite and the
  // booking row stayed Save-disabled until an unrelated refresh.
  assert.equal(result.freshPairing.retiredBumps, 1, 'a confirmed-deletion retirement must flush exactly one re-render bump — deleting the retirement bump leaves the stale row pinned in the UI');
  assert.equal(result.freshPairing.updaterFromOne, 2, 'the retirement bump updater must increment its previous state (1 -> 2); a no-op version => version mutant fails here');
  assert.equal(result.stalePairing.updaterFromOne, null, 'no updater is handed to setJustSavedVersion when nothing retired');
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
  const rowsReturnMarker = 'return { added, rowFailures, unattemptedRows };';
  const rowsReturnAt = settingsViewSource.indexOf(rowsReturnMarker, rowsStart);
  assert.ok(rowsReturnAt > rowsStart, 'the saveBatchRows aggregate must stay extractable');
  const rowsSrc = settingsViewSource.slice(rowsStart, rowsReturnAt + rowsReturnMarker.length + '\n}'.length);
  const tailStartMarker = 'const { added, rowFailures, unattemptedRows } = await saveBatchRows({';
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
  modelSaveRefusals: {
    duplicate_identity: '该身份已存在',
    // Round-38/44 review P2: the replaced-source and source-changed refusals
    // ride their OWN codes, and the batch join must render THOSE copies —
    // never the generic degraded fix-or-remove advice carried next to it.
    settings_read_source_replaced: '文件已被替换',
    settings_read_source_changed: 'source changed without backup',
    settings_read_degraded: '请修复或移除',
  },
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
      if (mode === 'failSourceReplaced' && payload.model === 'beta') {
        // Round-38 review P2: the replaced-source quarantine arm in the exact
        // command-layer wire shape (prefix + its own token + the English
        // sentence). The batch join must localize THIS code to its own copy.
        throw new Error('save_model: [refusal:settings_read_source_replaced] settings read degraded: settings.json could not be parsed; different live bytes now answer at settings.json');
      }
      if (mode === 'failSourceChanged' && payload.model === 'beta') {
        // Round-44 review P2: the pre-backup recheck-divergent arm carries its
        // own wire code; the batch join must localize THIS code to its own
        // conservative copy and continue the batch.
        throw new Error('save_model: [refusal:settings_read_source_changed] settings read degraded: settings.json could not be parsed when this load read it, but the file changed on disk while it was being parsed');
      }
      if (mode === 'failNull' && payload.model === 'beta') {
        throw null; // a bridge rejection carrying no error object at all
      }
      return { refresh: 'deferred' };
    },
    buildEndpointModelPayload: (row) => ({ id: row.id, model: row.model, base_url: row.base_url, preset: row.preset }),
    batchReloadAvailable: !['failBeta', 'failBetaAndGamma', 'failNull', 'allOk', 'failSourceReplaced', 'failSourceChanged'].includes(mode),
    bridge: {
      models: {
        reloadSavedModels: async () => {
          if (mode === 'reloadOnlyFailure') throw new Error('reload boom');
          if (mode === 'reloadOnlyClassified') throw new Error('save_model: [refusal:duplicate_identity] model identity already exists');
          if (mode === 'reloadOnlyEmpty') throw new Error('');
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
  sourceReplaced: runBatch('failSourceReplaced'),
  sourceChanged: runBatch('failSourceChanged'),
  nullRejection: runBatch('failNull'),
  allOk: runBatch('allOk'),
  reloadOnlyFailure: runBatch('reloadOnlyFailure'),
  reloadOnlyClassified: runBatch('reloadOnlyClassified'),
  reloadOnlyEmpty: runBatch('reloadOnlyEmpty'),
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
  // Round-38 review P2: a replaced-source refusal (its OWN wire code) in the
  // batch must localize to its own reload-and-check copy — never to the
  // generic degraded fix-or-remove advice — and must not abort the batch.
  const sourceReplaced = await result.sourceReplaced;
  assert.deepEqual(
    [...sourceReplaced.saves],
    ['alpha', 'beta', 'gamma', 'delta'],
    'the replaced-source refusal must not abort the batch either',
  );
  assert.equal(
    sourceReplaced.addResults[0].text,
    'partial-3:文件已被替换',
    'the batch join must render the replaced-source copy for its own token, never the generic fix-or-remove degraded copy',
  );
  assert.equal(sourceReplaced.pickerCloses, 0, 'the picker stays open on the replaced-source partial path');
  // Round-44 review P2: a source-changed refusal in the batch must localize
  // to its own conservative copy and keep the batch running to its own reload.
  const sourceChanged = await result.sourceChanged;
  assert.deepEqual(
    [...sourceChanged.saves],
    ['alpha', 'beta', 'gamma', 'delta'],
    'the source-changed refusal must not abort the batch either',
  );
  assert.equal(
    sourceChanged.addResults[0].text,
    'partial-3:source changed without backup',
    'the batch join must render the source-changed copy for its own token, never the generic fix-or-remove copy',
  );
  assert.equal(sourceChanged.pickerCloses, 0, 'the picker stays open on the source-changed partial path');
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
  // Round-2 review (item 5): the reload-only failure goes through the shared
  // localizer with the refresh-degraded fallback, so a trailing command
  // prefix/refusal token never leaks into the refresh template, a classified
  // refusal renders its localized copy without an extra "Save failed:"
  // wrapper, and an empty/null rejection falls back to the refresh-degraded
  // copy instead of the model-save generic copy.
  const reloadOnlyClassified = await result.reloadOnlyClassified;
  assert.equal(
    reloadOnlyClassified.addResults[0].text,
    'reloadfailed-4:该身份已存在',
    'a classified reload refusal renders its localized copy once inside the refresh template',
  );
  const reloadOnlyEmpty = await result.reloadOnlyEmpty;
  assert.equal(
    reloadOnlyEmpty.addResults[0].text,
    'reloadfailed-4:list-degraded',
    'an empty reload rejection falls back to the refresh-degraded copy (not the model-save unknown copy)',
  );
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
    'reloadfailed-4:list-degraded',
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
    assert.equal(outcome.addResults[0].text, 'all-4', `${label}: stale failed receipt superseded by healthy live snapshot must not show red reload notice`);
    assert.equal(outcome.addResults[0].ok, true, `${label}: result renders as healthy success`);
    assert.equal(outcome.floors, 1, `${label}: closing absence floor is granted when live list is healthy`);
    assert.equal(outcome.pickerCloses, 1, `${label}: picker closes on healthy closing state`);
  }
  // Conversely a REAL live failure during auxiliary awaits is still caught
  // even when the closing receipt ALSO failed (not masked, still red, no floor).
  const recoverFailedLive = await result.recoverAfterFailedLiveFailed;
  assert.equal(recoverFailedLive.addResults[0].text, 'reloadfailed-4:list-degraded', 'live failed evidence keeps the red reload failure notice');
  assert.equal(recoverFailedLive.floors, 0, 'live failed evidence grants no absence floor');
});

test('add-all loop: a settings_recovery_required refusal stops the batch and the unattempted rows stay distinct (round-33 P2)', async () => {
  // Round-33 review (zhuowp P2): the loop used to continue after a
  // settings_recovery_required refusal. That classification means the live
  // settings.json is MISSING (an interrupted replacement whose backup
  // restoration also failed): a later row whose save lands after the
  // transient failure clears would recreate settings from defaults and
  // increment the success count, while the notice still rendered the first
  // row's restore-backup instruction — following it would discard the row
  // that just succeeded. The batch must STOP on this classification and the
  // notice must distinguish the rows that were never attempted; every
  // ordinary refusal keeps the partial-success path. The dual-failure wire
  // shape (the failed credential rollback riding a second leading tag,
  // round-33 P2) must stop the batch on its leading recovery code too, and
  // the batch reason must surface BOTH localized recovery steps.
  const rowsStart = settingsViewSource.indexOf('async function saveBatchRows({');
  assert.ok(rowsStart > 0, 'saveBatchRows must stay extractable');
  const rowsReturnMarker = 'return { added, rowFailures, unattemptedRows };';
  const rowsReturnAt = settingsViewSource.indexOf(rowsReturnMarker, rowsStart);
  assert.ok(rowsReturnAt > rowsStart, 'the unattemptedRows aggregate must stay extractable');
  const rowsSrc = settingsViewSource.slice(rowsStart, rowsReturnAt + rowsReturnMarker.length + '\n}'.length);
  const tailStartMarker = 'const { added, rowFailures, unattemptedRows } = await saveBatchRows({';
  const tailStart = settingsViewSource.indexOf(tailStartMarker, rowsReturnAt);
  assert.ok(tailStart > rowsReturnAt, 'the batch tail must consume the unattemptedRows aggregate');
  const endMarker = 'setEndpointPickerOpen(false);\n        } catch (e) {';
  const end = settingsViewSource.indexOf(endMarker, tailStart);
  assert.ok(end > tailStart, 'the batch tail must stay extractable');
  const tailSrc = settingsViewSource.slice(tailStart, end + 'setEndpointPickerOpen(false);'.length);
  const result = runWithPickerLogic(`
${REGISTRY_SRC}
${REFUSAL_LOGIC_SRC}
const settingsCopy = {
  addedCount: (n) => 'all-' + n,
  addedCountPartial: (n, reason) => 'partial-' + n + ':' + reason,
  addedCountPartialHeld: (n, held, reason) => 'held-' + n + '-' + held + ':' + reason,
  addedCountReloadFailed: (n, reason) => 'reloadfailed-' + n + ':' + reason,
  modelsListRefreshDegraded: 'list-degraded',
  saveModelUnknownError: 'save-unknown',
  modelSaveRefusals: {
    settings_recovery_required: 'file-recovery-step',
    credential_recovery_failed: 'credential-recovery-step',
  },
};
const saveBatchRowsSrc = ${JSON.stringify(rowsSrc)};
const tailSrc = ${JSON.stringify(tailSrc)};
const RECOVERY_ERROR = 'save_model: [refusal:settings_recovery_required] the settings file could not be replaced safely';
const DUAL_ERROR = 'save_model: [refusal:settings_recovery_required] [refusal:credential_recovery_failed] save settings failed: boom; credential recovery failed: keyring down';
function runBatch(mode) {
  const calls = { saves: [], addResults: [], pickerCloses: 0, floors: 0 };
  const registry = makeRegistry();
  const args = {
    addable: [
      { id: 'a', model: 'alpha', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
      { id: 'b', model: 'beta', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
      { id: 'c', model: 'gamma', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' },
    ],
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
      if (mode === 'recoveryOnBeta' && payload.model === 'beta') throw new Error(RECOVERY_ERROR);
      if (mode === 'recoveryOnAlpha' && payload.model === 'alpha') throw new Error(RECOVERY_ERROR);
      if (mode === 'dualOnBeta' && payload.model === 'beta') throw new Error(DUAL_ERROR);
      if (mode === 'failBeta' && payload.model === 'beta') throw new Error('occupied identity refusal');
      return { refresh: 'deferred' };
    },
    buildEndpointModelPayload: (row) => ({ id: row.id, model: row.model, base_url: row.base_url, preset: row.preset }),
    batchReloadAvailable: false,
    bridge: { models: {} },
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
  recoveryOnBeta: runBatch('recoveryOnBeta'),
  recoveryOnAlpha: runBatch('recoveryOnAlpha'),
  dualOnBeta: runBatch('dualOnBeta'),
  ordinaryControl: runBatch('failBeta'),
};
`);
  const stopped = await result.recoveryOnBeta;
  assert.deepEqual(
    [...stopped.saves],
    ['alpha', 'beta'],
    'the recovery-required refusal stops the batch: gamma is never attempted — a successful gamma could recreate settings.json from defaults while the notice still tells the user to restore the backup over it',
  );
  assert.equal(
    stopped.addResults[0].text,
    'held-1-1:file-recovery-step',
    'the notice must come from the held-rows template: the unattempted count is distinct from the refused rows',
  );
  assert.equal(stopped.pickerCloses, 0, 'the picker stays open on the held path');
  const stoppedFirst = await result.recoveryOnAlpha;
  assert.deepEqual(
    [...stoppedFirst.saves],
    ['alpha'],
    'a first-row recovery refusal lands zero rows and stops before beta',
  );
  assert.equal(
    stoppedFirst.addResults[0].text,
    'held-0-2:file-recovery-step',
    'both remaining rows are reported as not attempted when the first row already hit the recovery refusal',
  );
  const dual = await result.dualOnBeta;
  assert.deepEqual(
    [...dual.saves],
    ['alpha', 'beta'],
    'the dual-failure message stops the batch on its leading recovery code too',
  );
  assert.equal(
    dual.addResults[0].text,
    'held-1-1:file-recovery-step credential-recovery-step',
    'the batch reason must surface BOTH localized recovery steps (file + credential), not drop the store-desync warning behind the file advice',
  );
  const ordinary = await result.ordinaryControl;
  assert.deepEqual(
    [...ordinary.saves],
    ['alpha', 'beta', 'gamma'],
    'control: an ordinary refusal must NOT stop the batch (the partial-success path is preserved)',
  );
  assert.equal(
    ordinary.addResults[0].text,
    'partial-2:occupied identity refusal',
    'control: the ordinary partial template stays on the plain refusal path (no held rows were involved)',
  );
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

test('composer effort-save catch localizes refusal tokens and floors unclassified or blank rejections (kills M24/M25)', () => {
  const fnStart = composerSharedSource.indexOf('function setReasoningEffortForCurrent(tier) {');
  assert.ok(fnStart > 0, 'setReasoningEffortForCurrent must exist in composer-shared.jsx');
  const catchStart = composerSharedSource.indexOf('.catch(', fnStart);
  const closeParenAt = composerSharedSource.indexOf('});', catchStart);
  const closeBraceAt = composerSharedSource.lastIndexOf('}', closeParenAt);
  assert.ok(catchStart > fnStart && closeParenAt > catchStart && closeBraceAt > catchStart, 'effort-save catch arrow must stay extractable');
  const catchArrowSrc = composerSharedSource.slice(catchStart + '.catch('.length, closeBraceAt + 1);
  assert.ok(catchArrowSrc.trimStart().startsWith('(error) => {'), 'extracted fragment must be the real catch arrow');

  const fallbackCopy = 'localized-save-failed';
  const t = {
    saveModelFailed: fallbackCopy,
    uiSettingsDetail: { modelSaveRefusals: { duplicate_identity: 'localized-duplicate' } },
  };
  const runCatch = (rejection) => {
    let lastState = 'unset';
    const setEffortSaveError = (next) => { lastState = next; };
    const handler = new Function('setEffortSaveError', 't', 'parseSaveRefusal', 'refusalCopyFor', `return (${catchArrowSrc});`)(
      setEffortSaveError, t, parseSaveRefusal, refusalCopyFor,
    );
    handler(rejection);
    return lastState;
  };

  const cases = [
    ['[refusal:duplicate_identity] model identity already exists', 'localized-duplicate'],
    ['backend refusal text', fallbackCopy],
    ['   ', fallbackCopy],
    [new Error(''), fallbackCopy],
    [new Error('specific failure'), fallbackCopy],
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
    committedCount: registry.committed.size,
    floorCount: registry.absentRetirable.size,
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
  nonAdvancingSameSeq: runDiscarded(1, 4, 1, 3, 4),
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
  assert.equal(result.nonAdvancingSameSeq.committedCount, 3, 'after.seq === before (non-advancing, staleStart false) must take the discarded arm — booking stays committed rather than retiring');
  assert.equal(result.nonAdvancingSameSeq.floorCount, 0, 'a non-advancing closing read grants no absence floor');
  assert.equal(result.nonAdvancingSameSeq.primary, 4, 'the discarded arm still fences the primary key to max(existing, after.seq, ackGen)');
  assert.equal(result.nonAdvancingSameSeq.companion, 4, 'the discarded arm fences the companion channel from the after.seq boundary');
  assert.equal(result.nonAdvancingSameSeq.third, 4, 'the discarded arm fences the third channel from the after.seq boundary');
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

test('a successful authoritative read re-opens a removed identity for re-add (round-6 review P2)', () => {
  // The round-6 review scenario through the shipped SettingsView paths:
  // a record removed mid-edit keeps its identity reserved by the frozen
  // mirror (a failed read walks lastConfirmedModels, the display list is
  // empty — the row is hidden but re-adding stays blocked), and ONLY a
  // successful authoritative read that omits the removed record refreshes
  // the mirror so the same identity can be added again. Duplicate
  // protection itself must stay intact across both passes.
  const body = extractMirrorEffectBody();
  const removedRow = { id: 'm1', model: 'demo', base_url: 'http://127.0.0.1:8000/v1', preset: 'openai_compatible' };
  const survivorRow = { id: 'm2', model: 'survivor', base_url: 'http://127.0.0.1:8001/v1', preset: 'openai_compatible' };
  const mirrorPasses = runWithPickerLogic(`
${REGISTRY_SRC}
const effect = new Function(${JSON.stringify(MIRROR_EFFECT_PARAMS.join(','))}, ${JSON.stringify(body)});
const removedRow = ${JSON.stringify(removedRow)};
const survivorRow = ${JSON.stringify(survivorRow)};
function runMirrorPass(bs, evidence) {
  const registry = makeRegistry();
  effect(
    bs,
    evidence.models,
    savedModelKeys,
    savedIdentityPairs,
    registry,
    { models: { readPublishedModelsEvidence: () => evidence } },
    () => false,
    () => {},
    () => {},
    evidence,
  );
  return registry.listedPairs;
}
// Pass 1 — the failed recovery read: the display list is empty (the removed
// row is hidden) while lastConfirmedModels still retains the pre-removal
// list, so the frozen mirror keeps the identity reserved.
const frozenPairs = runMirrorPass(
  { modelsListLoadFailed: true, lastConfirmedModels: [removedRow, survivorRow] },
  { seq: 2, models: [], failed: true },
);
// Pass 2 — the successful authoritative read (the refusal-triggered
// refresh retried / a later read succeeded) omits the removed record.
const refreshedPairs = runMirrorPass(
  { modelsListLoadFailed: false },
  { seq: 3, models: [survivorRow], failed: false },
);
this.result = {
  frozenIds: frozenPairs.map((pair) => pair.id),
  frozenPairs,
  refreshedIds: refreshedPairs.map((pair) => pair.id),
  refreshedPairs,
};
`);
  assert.deepEqual(
    [...mirrorPasses.frozenIds].sort((left, right) => left.localeCompare(right)),
    ['m1', 'm2'],
    'the failed read must keep the frozen mirror from retracting confirmed identities (duplicate protection stays; the hidden row is still reserved)',
  );
  assert.deepEqual(
    [...mirrorPasses.refreshedIds],
    ['m2'],
    'the successful authoritative read must refresh the mirror — the removed identity must leave it so a re-add can proceed',
  );

  // The form guard over the SAME mirror states: fresh-adding the removed
  // identity is blocked while the stale identity is frozen, and enabled
  // again once the authoritative read has refreshed the mirror (the
  // survivor's pair stays in it and must not collide).
  const guardStart = settingsViewSource.indexOf('\n      const formKeys = modelDuplicationKeys(');
  const guardEndMarker = '      const saveBlockedInFlight = inFlightHits(formKeys)';
  const guardEnd = settingsViewSource.indexOf(guardEndMarker, guardStart);
  assert.ok(guardStart > 0 && guardEnd > guardStart, 'form identity guard block must stay extractable');
  const guardSlice = settingsViewSource.slice(guardStart + 1, guardEnd);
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
  const formOpts = {
    model: removedRow.model,
    baseUrl: removedRow.base_url,
    endpointMode: '',
    preset: 'openai_compatible',
    vendor: '',
    initial: { model: removedRow.model, base_url: removedRow.base_url, preset: 'openai_compatible' },
    pendingSavedKeys: [],
  };
  const blockedWhileFrozen = runGuard({
    ...formOpts,
    models: [],
    mirrorListedPairs: mirrorPasses.frozenPairs,
  });
  assert.equal(blockedWhileFrozen.duplicateSaved, true, 'while the failed read freezes the stale identity the fresh add of the same identity stays blocked (duplicate protection kept)');
  const reAddAfterRead = runGuard({
    ...formOpts,
    models: [survivorRow],
    mirrorListedPairs: mirrorPasses.refreshedPairs,
  });
  assert.equal(reAddAfterRead.duplicateSaved, false, 'after the successful authoritative read refreshed the mirror the same identity can be added again');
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
  numberMessageText: saveFailureText(copy, { message: 42 }),
  objectMessageText: saveFailureText(copy, { message: {} }),
  arrayMessageText: saveFailureText(copy, { message: ['x'] }),
  nullMessageText: saveFailureText(copy, { message: null }),
  plainObjectText: saveFailureText(copy, {}),
  nullText: saveFailureText(copy, null),
  numberMessageBody: saveFailureBody(copy, { message: 42 }),
  objectMessageBody: saveFailureBody(copy, { message: {} }),
  arrayMessageBody: saveFailureBody(copy, { message: ['x'] }),
  nullMessageBody: saveFailureBody(copy, { message: null }),
  plainObjectBody: saveFailureBody(copy, {}),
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
  prefixedBody: saveFailureBody(copy, 'save_model: boom detail'),
  doubledPrefixBody: saveFailureBody(copy, 'save_model: save_model: boom detail'),
  midStringPrefixBody: saveFailureBody(copy, 'prefix save_model: kept'),
  prefixedErrorBody: saveFailureBody(copy, new Error('save_model: boom detail')),
  unknownCodeError: saveFailureText(copy, new Error('save_model: [refusal:future_code] raw detail')),
  unknownThenToken: saveFailureText(copy, '[refusal:bogus] [refusal:other] detail'),
  unknownThenPrefix: saveFailureText(copy, '[refusal:bogus] save_model: detail'),
  foreignHyphenToken: saveFailureText(copy, '[refusal:dup-2] body after hyphen code'),
  foreignUpperTokenBody: saveFailureBody(copy, '[refusal:Foo] body after mixed-case code'),
  mixedTokensParsed: parseSaveRefusal('[refusal:bogus] [refusal:duplicate_identity] detail'),
  knownThenPrefixParsed: parseSaveRefusal('save_model: [refusal:duplicate_identity] model identity already exists'),
  midStringTokenParsed: parseSaveRefusal('unrelated failure mentioning [refusal:duplicate_identity] token'),
  midStringTokenText: saveFailureText(copy, 'unrelated failure mentioning [refusal:duplicate_identity] token'),
  emptyTokenParsed: parseSaveRefusal('[refusal:] detail after empty token'),
  emptyTokenText: saveFailureText(copy, '[refusal:] detail after empty token'),
  emptyTokenBody: saveFailureBody(copy, '[refusal:] detail after empty token'),
  redactedTokenParsed: parseSaveRefusal('[refusal:[REDACTED]] detail after redacted token'),
  redactedTokenText: saveFailureText(copy, '[refusal:[REDACTED]] detail after redacted token'),
  redactedTokenBody: saveFailureBody(copy, '[refusal:[REDACTED]] detail after redacted token'),
  malformedThenValidParsed: parseSaveRefusal('[refusal:[REDACTED]] [refusal:duplicate_identity] detail'),
  malformedThenValidText: saveFailureText(copy, '[refusal:[REDACTED]] [refusal:duplicate_identity] detail'),
  hyphenParsed: parseSaveRefusal('[refusal:dup-2] body after hyphen code'),
  upperParsed: parseSaveRefusal('[refusal:Foo] body after mixed-case code'),
  bodyFallbackEmpty: saveFailureBody(copy, new Error(''), 'refresh-degraded'),
  bodyFallbackClassified: saveFailureBody(copy, '[refusal:duplicate_identity] raw detail', 'refresh-degraded'),
  bodyFallbackRaw: saveFailureBody(copy, 'save_model: raw detail', 'refresh-degraded'),
};
`);
  assert.equal(result.classified, '已存在副本', 'a classified refusal must render the localized copy verbatim');
  assert.equal(result.unknownCode, 'wrapped:raw detail', 'an unknown code must strip BOTH the token and the internal save_model: command prefix — neither may reach the banner (round-1014 review: the prefix used to ride the wrapped raw detail)');
  assert.equal(result.plainError, 'wrapped:boom', 'a plain Error must keep the generic renderer with its message');
  assert.equal(result.emptyError, 'floored', 'an Error with an empty message must FLOOR to the generic unknown-failure copy once, never wrapped a second time under the generic Save-failed template');
  assert.equal(result.whitespaceText, 'floored', 'a whitespace-only detail must floor to the single generic copy under the banner renderer too (a blank suffix is not a readable fallback)');
  for (const key of ['numberMessageText', 'objectMessageText', 'arrayMessageText', 'nullMessageText', 'plainObjectText', 'nullText']) {
    assert.equal(result[key], 'floored', `${key} must never throw on non-string .message and must floor to the single generic copy without [object Object]`);
  }
  for (const key of ['numberMessageBody', 'objectMessageBody', 'arrayMessageBody', 'nullMessageBody', 'plainObjectBody']) {
    assert.equal(result[key], 'floored', `${key} must never throw on non-string .message in the body twin and must floor cleanly`);
  }
  assert.equal(result.nonError, 'wrapped:plain string failure', 'a thrown string must render through the generic renderer');
  assert.equal(result.bodyTwin, '已存在副本', 'the body-only twin must localize a classified refusal');
  assert.equal(result.unknownCodeBody, 'raw detail', 'the body-only twin must strip an unknown token and the command prefix');
  assert.equal(result.nullBody, 'floored', 'a rejection carrying null must floor to the generic unknown-failure copy — the localized partial template renders the reason after a trailing colon, so an empty body would show a dangling colon (round-4-4 review)');
  assert.equal(result.emptyBody, 'floored', "an Error('') must floor the same way instead of rendering an empty detail under the generic wrapper");
  assert.equal(result.whitespaceBody, 'floored', 'a whitespace-only body must floor instead of rendering a blank reason in the batch join');
  assert.equal(result.prototypeCode, null, 'a prototype key like constructor must not resolve as refusal copy');
  assert.equal(result.functionValueCode, null, 'a function-valued dictionary entry must not resolve as refusal copy — the same typeof guard the shared lookup copies carry (round-5 review drift fix)');
  assert.equal(result.containerShape, '容器形状', 'refusalCopyFor takes the uiSettingsDetail CONTAINER (it reads .modelSaveRefusals off its argument)');
  assert.equal(result.mapShape, null, 'passing the bare modelSaveRefusals map resolves nothing — the composer regression this pins (round-37)');
  assert.equal(result.noRendererCopy, 'raw detail', 'a copy object without the generic renderer must fall through to the prefix-stripped raw detail instead of throwing — the defensive typeof branch in saveFailureText (round-38 review)');
  // Round-1014 review: the internal `save_model: ` command prefix (prelude.rs
  // sanitize_command_error) is CLI/log routing, not user copy — strip every
  // leading occurrence before any render. The failure-exit prose itself
  // stays (only the machine prefix goes).
  assert.equal(result.prefixedBody, 'boom detail', 'the leading save_model: prefix must be stripped from the renderable message');
  assert.equal(result.doubledPrefixBody, 'boom detail', 'doubled command prefixes must strip together');
  assert.equal(result.midStringPrefixBody, 'prefix save_model: kept', 'a save_model: occurrence that is NOT the leading prefix must stay — prose may legitimately mention it');
  assert.equal(result.prefixedErrorBody, 'boom detail', 'an Error rejection carrying the leading save_model: prefix must have it stripped too (web-lane rejections are Error objects)');
  assert.equal(result.unknownCodeError, 'wrapped:raw detail', 'an Error rejection with an unknown token strips BOTH the token and the leading command prefix — unknown codes keep their raw detail, never generic-floored');
  assert.equal(result.unknownThenToken, 'wrapped:detail', 'consecutive leading tokens must ALL be removed from raw detail while code comes from the first token — no second [refusal:...] token may leak to the banner');
  assert.equal(result.unknownThenPrefix, 'wrapped:detail', 'a save_model: prefix appearing AFTER a leading refusal token must also be stripped from the rendered detail');
  assert.equal(result.foreignHyphenToken, 'wrapped:body after hyphen code', 'a leading token with hyphens must still be stripped before the generic fallback (never leak [refusal:...] to the banner)');
  assert.equal(result.foreignUpperTokenBody, 'body after mixed-case code', 'the body twin strips a mixed-case leading token before returning raw detail');
  assert.equal(result.mixedTokensParsed.code, 'bogus', 'when leading tokens mix an unknown and a KNOWN refusal code, the FIRST token still wins the code slot');
  assert.equal(result.mixedTokensParsed.message, 'detail', 'mixed leading tokens leave no token residue in message');
  assert.equal(result.knownThenPrefixParsed.code, 'duplicate_identity', 'prefix + known leading token still classifies');
  assert.equal(result.knownThenPrefixParsed.message, 'model identity already exists', 'prefix + known leading token strips both cleanly from message');
  assert.equal(result.midStringTokenParsed.code, null, 'a [refusal:...] token in the MIDDLE of unclassified prose must NOT be parsed as a refusal code');
  assert.equal(result.midStringTokenParsed.message, 'unrelated failure mentioning [refusal:duplicate_identity] token', 'a mid-string token mention must stay verbatim in the message');
  assert.equal(result.midStringTokenText, 'wrapped:unrelated failure mentioning [refusal:duplicate_identity] token', 'mid-string token prose renders as unclassified raw detail — never as localized duplicate copy and never with the token eaten out of the sentence');
  // Round-2 review (item 3): malformed / redacted leading tokens must be
  // stripped completely and never classified; only a non-empty strict
  // [a-z0-9_]+ capture supplies the code.
  assert.equal(result.emptyTokenParsed.code, null, 'an empty [refusal:] capture must not classify');
  assert.equal(result.emptyTokenParsed.message, 'detail after empty token', 'an empty [refusal:] token must be stripped from message');
  assert.equal(result.emptyTokenText, 'wrapped:detail after empty token', 'the banner renders the stripped raw detail for an empty token');
  assert.equal(result.emptyTokenBody, 'detail after empty token', 'the body twin strips an empty token without residual brackets');
  assert.equal(result.redactedTokenParsed.code, null, 'a nested [refusal:[REDACTED]] token must not classify (its capture fails the wire grammar)');
  assert.equal(result.redactedTokenParsed.message, 'detail after redacted token', 'the full nested redacted token including both closing brackets is stripped');
  assert.equal(result.redactedTokenText, 'wrapped:detail after redacted token', 'no residual ] or [REDACTED] junk reaches the banner');
  assert.equal(result.redactedTokenBody, 'detail after redacted token', 'the body twin strips the nested redacted token completely');
  assert.equal(result.malformedThenValidParsed.code, null, 'first-token-wins: a malformed first token pins code to null');
  assert.equal(result.malformedThenValidParsed.message, 'detail', 'both leading tokens are stripped even when the first token is malformed');
  assert.equal(result.malformedThenValidText, 'wrapped:detail', 'a malformed first token must not later classify as the second token');
  assert.equal(result.hyphenParsed.code, null, 'a hyphenated token capture must not classify');
  assert.equal(result.hyphenParsed.message, 'body after hyphen code', 'a hyphenated leading token must still strip cleanly');
  assert.equal(result.upperParsed.code, null, 'an uppercase token capture must not classify');
  assert.equal(result.upperParsed.message, 'body after mixed-case code', 'an uppercase leading token must still strip cleanly');
  assert.equal(result.bodyFallbackEmpty, 'refresh-degraded', 'the body twin accepts a context-specific fallback for empty rejections');
  assert.equal(result.bodyFallbackClassified, '已存在副本', 'a classified refusal outranks the body fallback');
  assert.equal(result.bodyFallbackRaw, 'raw detail', 'raw detail still renders (prefix-stripped) ahead of the fallback');
});

test('a replaced-source refusal renders its own reload-and-check copy — never the generic fix-or-remove degraded advice (round-38 P2)', () => {
  // The replaced-source quarantine arm (SourceReplaced) carries its own wire
  // code `settings_read_source_replaced` (round-38 review P2): the live file
  // may be a VALID replacement written by an editor or sync client while the
  // preserved quarantine copy holds only the older malformed bytes, so the
  // localized copy must send the user to reload and check the CURRENT file
  // before deciding on repairs. Riding the generic degraded code instead
  // would render its "fix or remove settings.json" advice and talk the user
  // into discarding the valid new settings. This pins the REAL shipped
  // dictionaries (all three languages) against a hand-written token in the
  // exact wire shape the command layer emits.
  const raw = 'save_model: [refusal:settings_read_source_replaced] settings read degraded: settings.json could not be parsed; a quarantine copy of the observed bytes is preserved at /x/settings.json.corrupt-1, but the file was not displaced and different live bytes now answer at settings.json';
  const anchors = {
    en: { repair: 'Fix or remove', reload: 'reload the app', keep: 'Do not remove' },
    zh: { repair: '修复或移除', reload: '重启应用', keep: '删除或覆盖' },
    ja: { repair: '修復または削除', reload: 'アプリを再起動', keep: '削除したり上書きしたりしない' },
  };
  for (const lang of ['en', 'zh', 'ja']) {
    const ui = dict[lang].uiSettingsDetail;
    const copy = ui.modelSaveRefusals.settings_read_source_replaced;
    assert.ok(typeof copy === 'string' && copy.length > 40, `${lang}: the replaced-source refusal must carry its own localized copy`);
    assert.equal(
      saveFailureText(ui, raw),
      copy,
      `${lang}: the banner twin must classify the replaced-source token to its own copy`,
    );
    assert.equal(
      saveFailureBody(ui, raw),
      copy,
      `${lang}: the batch reason twin must classify the replaced-source token to its own copy`,
    );
    assert.ok(!copy.includes(anchors[lang].repair), `${lang}: the replaced-source copy must never inherit the generic fix-or-remove advice`);
    assert.ok(copy.includes(anchors[lang].reload), `${lang}: the replaced-source copy must tell the user to reload and check the current file first`);
    assert.ok(copy.includes(anchors[lang].keep), `${lang}: the replaced-source copy must warn against removing/overwriting the current file`);
  }
});

test('a source-changed refusal renders conservative reload-and-check copy — never fix-or-remove and never a backup promise (round-44 P2)', () => {
  // The pre-backup recheck-divergent arm (SourceChangedUnverified) carries its
  // own wire code `settings_read_source_changed` (round-44 review item 2): an
  // editor or sync client finished writing valid settings between the malformed
  // read and the byte recheck, so the live file was left untouched and NO
  // backup was taken. The localized copy must neither advise fixing/removing
  // the possibly valid file nor promise a backup that was never created.
  const raw = 'save_model: [refusal:settings_read_source_changed] settings read degraded: settings.json could not be parsed when this load read it, but the file changed on disk while it was being parsed — the live bytes were left untouched and NO backup was taken';
  const anchors = {
    en: {
      repair: 'Fix or remove',
      noBackup: 'NO backup was taken',
      reload: 'Reload the app',
      keep: 'Do not remove',
    },
    zh: {
      repair: '修复或移除',
      noBackup: '没有制作任何备份',
      reload: '重启应用',
      keep: '删除或覆盖',
    },
    ja: {
      repair: '修復または削除',
      noBackup: 'バックアップは作成されていません',
      reload: 'アプリを再起動',
      keep: '削除したり上書きしたりしない',
    },
  };
  const forbiddenBackupPromises = [
    'backup copy of those unparseable bytes has been preserved',
    'backup copy has been preserved',
    'preserved backup holds only',
    '这些无法解析的字节已作为备份保留',
    '保留的备份中只有',
    '解析できなかったバイト列は設定ファイルの隣にバックアップとして保持されています',
    '保持されているバックアップには',
  ];
  for (const lang of ['en', 'zh', 'ja']) {
    const ui = dict[lang].uiSettingsDetail;
    const copy = ui.modelSaveRefusals.settings_read_source_changed;
    assert.ok(typeof copy === 'string' && copy.length > 40, `${lang}: settings_read_source_changed must carry its own localized copy`);
    assert.equal(
      saveFailureText(ui, raw),
      copy,
      `${lang}: the banner twin must classify settings_read_source_changed to its own copy`,
    );
    assert.equal(
      saveFailureBody(ui, raw),
      copy,
      `${lang}: the batch reason twin must classify settings_read_source_changed to its own copy`,
    );
    assert.ok(!copy.includes(anchors[lang].repair), `${lang}: must never suggest fix-or-remove on a possibly valid replacement`);
    for (const phrase of forbiddenBackupPromises) {
      assert.ok(!copy.includes(phrase), `${lang}: must never promise a backup on the pre-backup recheck path (found "${phrase}")`);
    }
    assert.ok(copy.includes(anchors[lang].noBackup), `${lang}: must disclose that no backup was taken`);
    assert.ok(copy.includes(anchors[lang].reload), `${lang}: must instruct the user to reload/reopen and check the current file`);
    assert.ok(copy.includes(anchors[lang].keep), `${lang}: must warn against removing/overwriting the current file`);
  }
});

test('save refusal helpers: consecutive leading tokens compose BOTH localized recovery steps (round-33 P2)', () => {
  // Round-33 review (zhuowp P2): the interrupted-replacement failure can
  // co-occur with a FAILED credential rollback, and the wire then carries
  // TWO leading refusal tags (settings_recovery_required primary,
  // credential_recovery_failed secondary). The old parser classified only
  // the first token, so the renderer twins dropped the store-desync warning
  // behind the localized file advice — the independent credential store can
  // stay at the rejected new value. Both conditions must reach the UI and
  // BOTH localized recovery steps must render (editor banner and batch
  // reason twin).
  const result = runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
const copy = {
  imageCapabilitySaveFailed: (m) => 'wrapped:' + m,
  modelSaveRefusals: {
    duplicate_identity: '已存在副本',
    settings_recovery_required: 'file-step',
    credential_recovery_failed: 'store-step',
  },
  saveModelUnknownError: 'floored',
};
const DUAL = 'save_model: [refusal:settings_recovery_required] [refusal:credential_recovery_failed] save settings failed: boom; credential recovery failed: keyring down';
this.result = {
  dualParsed: parseSaveRefusal(DUAL),
  dualBanner: saveFailureText(copy, DUAL),
  dualBody: saveFailureBody(copy, DUAL),
  dualNoCommandPrefix: saveFailureText(copy, '[refusal:settings_recovery_required] [refusal:credential_recovery_failed] save settings failed: boom'),
  dualUnknownTail: saveFailureText(copy, 'save_model: [refusal:settings_recovery_required] [refusal:future_code] raw detail'),
  unknownThenKnown: saveFailureText(copy, '[refusal:future_code] [refusal:settings_recovery_required] raw detail'),
  singleUnchanged: saveFailureText(copy, 'save_model: [refusal:settings_recovery_required] file needs recovery'),
  singleBodyUnchanged: saveFailureBody(copy, 'save_model: [refusal:settings_recovery_required] file needs recovery'),
  duplicateTags: saveFailureText(copy, '[refusal:settings_recovery_required] [refusal:settings_recovery_required] detail'),
  malformedFirst: saveFailureText(copy, '[refusal:[REDACTED]] [refusal:settings_recovery_required] detail'),
};
`);
  assert.deepEqual(
    [...result.dualParsed.codes],
    ['settings_recovery_required', 'credential_recovery_failed'],
    'every consecutive leading valid code must be collected so the UI can carry both conditions',
  );
  assert.equal(
    result.dualParsed.code,
    'settings_recovery_required',
    'the FIRST tag still wins the single code slot (first-token-wins unchanged)',
  );
  assert.equal(
    result.dualParsed.message,
    'save settings failed: boom; credential recovery failed: keyring down',
    'all leading tokens are stripped from the message with no residue',
  );
  assert.equal(
    result.dualBanner,
    'file-step store-step',
    'the editor banner must render BOTH localized recovery steps, not drop the store-desync warning behind the file advice',
  );
  assert.equal(
    result.dualBody,
    'file-step store-step',
    'the batch reason twin must render BOTH localized recovery steps',
  );
  assert.equal(
    result.dualNoCommandPrefix,
    'file-step store-step',
    'the composed join works with or without the leading save_model: prefix',
  );
  assert.equal(
    result.dualUnknownTail,
    'file-step',
    'an unlocalized trailing code stops the composed run — an unknown future code never masks a classified step',
  );
  assert.equal(
    result.unknownThenKnown,
    'wrapped:raw detail',
    'an unknown FIRST code keeps first-token-wins: the known second tag must not reclassify',
  );
  assert.equal(
    result.singleUnchanged,
    'file-step',
    'single-code banner behavior is unchanged (one step, no separator)',
  );
  assert.equal(
    result.singleBodyUnchanged,
    'file-step',
    'single-code body behavior is unchanged',
  );
  assert.equal(
    result.duplicateTags,
    'file-step',
    'a doubled identical tag renders the step once',
  );
  assert.equal(
    result.malformedFirst,
    'wrapped:detail',
    'a malformed first token poisons classification — the later known tag must not classify (first-token-wins)',
  );
});

test('empty/null rejections render one clean localized floor through the shipped setter normalization and banner renderer', () => {
  const nStart = settingsViewSource.indexOf('const normalizeSaveError =');
  const nEnd = settingsViewSource.indexOf('\n};', nStart) + '\n};'.length;
  assert.ok(nStart > 0 && nEnd > nStart, 'SettingsView normalizeSaveError must stay extractable');
  const normalizeSaveError = new Function(`${settingsViewSource.slice(nStart, nEnd)}\nreturn normalizeSaveError;`)();
  const rejections = [
    null, undefined, '', '   ', new Error(''), { message: 42 }, { message: {} },
    { message: ['x'] }, { message: null }, {}, 'plain unclassified failure',
  ];
  for (const lang of ['en', 'zh', 'ja']) {
    const ui = dict[lang].uiSettingsDetail;
    for (const rejection of rejections) {
      const stored = normalizeSaveError(rejection, ui.saveModelUnknownError);
      assert.ok(stored, `${lang}: setter normalization must keep banner state non-empty for the render gate`);
      const rendered = saveFailureText(ui, stored);
      assert.ok(!rendered.includes('[object Object]'), `${lang}: banner must never render [object Object]`);
      assert.ok(!rendered.includes('[refusal:'), `${lang}: banner must never leak a raw refusal token`);
      if (rejection === 'plain unclassified failure') {
        assert.equal(rendered, ui.imageCapabilitySaveFailed('plain unclassified failure'));
      } else {
        assert.equal(rendered, ui.saveModelUnknownError, `${lang}: empty/non-string rejection must produce the single generic copy, not a double wrap`);
      }
    }
    assert.equal(saveFailureText(ui, null), ui.saveModelUnknownError, `${lang}: raw null straight into saveFailureText floors once`);
    assert.equal(saveFailureBody(ui, { message: 42 }), ui.saveModelUnknownError, `${lang}: body twin floors {message: 42} without throwing`);
  }
  assert.equal(saveFailureText(dict.zh.uiSettingsDetail, null), '保存模型失败，请重试');
  assert.equal(saveFailureText(dict.zh.uiSettingsDetail, normalizeSaveError(null, dict.zh.uiSettingsDetail.saveModelUnknownError)), '保存模型失败，请重试');
  assert.notEqual(saveFailureText(dict.zh.uiSettingsDetail, null), '保存失败：保存模型失败，请重试');
  assert.equal(saveFailureText(dict.en.uiSettingsDetail, new Error('')), 'Failed to save the model; please try again');
  assert.equal(saveFailureBody(dict.en.uiSettingsDetail, 'save_model: [refusal:unknown_code_xyz] body'), 'body');
  assert.equal(saveFailureText(dict.en.uiSettingsDetail, 'save_model: [refusal:unknown_code_xyz] body'), 'Save failed: body');
});

test('composer effort-save failure: only a classified refusal drives the error line (round-39)', async () => {
  // The composer's catch renders `refusalCopyFor(refusalCopy, code) ||
  // t.saveModelFailed` — an earlier revision also fell through to the raw
  // parsed message, so a PLAIN-STRING rejection (Tauri's invoke rejects
  // plain strings, documented in the web bridge) surfaced the internal
  // "save_model: save settings failed: …" command prose verbatim. The
  // shipped catch block is extracted from composer-shared.jsx and executed
  // against recording setters: an unclassified rejection — plain string,
  // Error, or null — must render the localized generic copy and never the
  // command prefix.
  // Normalize CRLF before slicing: the literal end marker below embeds `\n`,
  // so a CRLF-checked-out source would silently miss it (round-1014 review
  // P3).
  const composerSource = fs.readFileSync(path.join(here, '..', 'src', 'features', 'settings', 'composer-shared.jsx'), 'utf8').replace(/\r\n/g, '\n');
  const catchStart = composerSource.indexOf('bridge.models.saveModel(next, { editIntent: true })');
  assert.ok(catchStart > 0, 'the composer effort-save save call must stay extractable');
  const catchEndMarker = '|| t.saveModelFailed);\n          });';
  const catchEnd = composerSource.indexOf(catchEndMarker, catchStart);
  assert.ok(catchEnd > catchStart, 'the composer effort-save fallback must stay extractable');
  const catchSrc = composerSource.slice(catchStart, catchEnd + catchEndMarker.length);
  const result = runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
const catchSrc = ${JSON.stringify(catchSrc)};
async function runCatch(rejection) {
  const calls = { open: [], error: [] };
  const bridge = { models: { saveModel: () => Promise.reject(rejection) } };
  const t = {
    uiSettingsDetail: { modelSaveRefusals: { duplicate_identity: '该身份已存在' } },
    saveModelFailed: 'generic-failed',
  };
  const fn = new Function('bridge', 't', 'next', 'setOpen', 'setEffortSaveError', 'parseSaveRefusal', 'refusalCopyFor',
    'return (async () => {\\n' + catchSrc + '\\n})();');
  await fn(
    bridge, t, { id: 'sentinel' },
    (v) => calls.open.push(v),
    (v) => calls.error.push(v),
    parseSaveRefusal, refusalCopyFor,
  );
  return calls;
}
this.result = {
  plainString: runCatch('save_model: save settings failed: boom'),
  errorWithToken: runCatch(new Error('[refusal:duplicate_identity] model identity already exists')),
  unknownCode: runCatch(new Error('[refusal:future_code] raw detail')),
  nullRejection: runCatch(null),
};
`);
  const plainString = await result.plainString;
  assert.equal(
    plainString.error[0],
    'generic-failed',
    'a PLAIN-STRING rejection (the Tauri lane) must fall back to the localized generic copy — the internal save_model: prefix must never surface',
  );
  assert.ok(!plainString.error[0].includes('save_model:'), 'the command prefix must not leak into the composer error line');
  const errorWithToken = await result.errorWithToken;
  assert.equal(errorWithToken.error[0], '该身份已存在', 'a classified refusal must render its localized copy');
  assert.deepEqual([...errorWithToken.open], [], 'a failed save keeps the picker open (only the success then-branch closes it)');
  const unknownCode = await result.unknownCode;
  assert.equal(unknownCode.error[0], 'generic-failed', 'an unclassified token must also fall back to the localized generic copy');
  const nullRejection = await result.nullRejection;
  assert.equal(nullRejection.error[0], 'generic-failed', 'a null rejection degrades to the localized generic copy');
});
// ── Behavioural replacements for the SettingsView source-text pins ──────
// Same technique as the block above (extract the shipped source of the unit
// under test, execute it in a vm realm against the REAL identity logic), with
// one addition: the extracted unit's free variables are supplied through a
// `with`-scoped environment object instead of a `new Function` parameter
// list, so a handler that touches a dozen setters does not need the pin to
// enumerate them. Names absent from the environment still resolve to the
// realm globals (Set/Map/String), so an unlisted dependency fails loudly with
// a ReferenceError instead of silently degrading.

/** Slice one shipped declaration out of SettingsView.jsx, closing marker included. */
function extractShipped(signature, closeMarker) {
  const start = settingsViewSource.indexOf(signature);
  assert.ok(start > 0, `the shipped source must still declare ${signature}`);
  const end = settingsViewSource.indexOf(closeMarker, start);
  assert.ok(end > start, `${signature} must stay extractable (close marker ${JSON.stringify(closeMarker)})`);
  return settingsViewSource.slice(start, end + closeMarker.length);
}

// The `with`-scoped Proxy must answer `has` with OWN keys only: `k in t`
// also answers true for inherited Object.prototype names (toString,
// constructor, hasOwnProperty), so a handler referencing a dependency the
// environment does not carry would silently RESOLVE that prototype function
// instead of failing loudly with a ReferenceError — the exact silent
// degradation the realm doctrine above promises against (round-39 review).
const ENV_PROXY = '{ has: (t, k) => Object.hasOwn(t, k), get: (t, k) => t[k] }';

/** Values built inside the vm realm must cross a JSON boundary on the HOST
 *  before deepStrictEqual (the realm has its own Array/Object prototypes). */
const hostJson = value => JSON.parse(JSON.stringify(value));

test('ENV_PROXY has trap answers own keys only so prototype names stay unbound (round-1014)', () => {
  const target = { ownDependency: 'value' };
  const proxy = new Function('target', `return new Proxy(target, ${ENV_PROXY});`)(target);
  assert.equal(Reflect.has(proxy, 'ownDependency'), true, 'an own environment binding satisfies with-scope lookup');
  for (const inherited of ['toString', 'constructor', 'hasOwnProperty']) {
    assert.equal(Reflect.has(proxy, inherited), false, `${inherited} must NOT satisfy has via the prototype chain (\`k in t\` regression)`);
  }
  assert.equal(Reflect.get(proxy, 'ownDependency'), 'value', 'the get trap forwards own reads');
});

test('buildEndpointModelPayload: credential ladder, keyless declaration and the runtime-probed context gate', () => {
  const src = extractShipped('function buildEndpointModelPayload(row, overrides) {', '\n      }');
  const result = hostJson(runWithPickerLogic(`
const envTarget = {
  isLocalPreset: false, localKeyEnabled: false, apiKey: '  sk-typed  ',
  cloudCredentialAction: () => 'cloud-ladder',
  noAuthActive: false, noAuth: false, isCodingPlan: false,
  endpointListing: null,
  makeModelId: () => 'generated-id',
  preset: 'openai_compatible', baseUrl: '  https://form.example/v1  ',
  providerKind: '', vendor: '', endpointMode: '', imageCapability: '',
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
with (__env) {
${src}
  const row = { id: 'demo', title: 'Demo', contextWindowTokens: 4096, maxOutputTokens: 512 };
  const cloud = buildEndpointModelPayload(row);

  // Keyless declaration ACTIVE (noAuthActive) with a residual typed key.
  envTarget.noAuthActive = true; envTarget.noAuth = true;
  const keyless = buildEndpointModelPayload(row);

  // A residual noAuth flag on a coding-plan form: the ACTIVE caliber
  // (noAuthActive = !isLocalPreset && !isCodingPlan && noAuth) is false, so the
  // typed key must survive — reading the RAW flag would drop it.
  envTarget.noAuthActive = false; envTarget.noAuth = true; envTarget.isCodingPlan = true;
  const residualNoAuth = buildEndpointModelPayload(row);
  envTarget.isCodingPlan = false; envTarget.noAuth = false;

  // Local lane with the key row enabled and a typed key.
  envTarget.isLocalPreset = true; envTarget.localKeyEnabled = true;
  const localWithKey = buildEndpointModelPayload(row);
  envTarget.localKeyEnabled = false;
  const localNoKey = buildEndpointModelPayload(row);

  // Runtime-probed lanes (ollama / lm_studio) persist a null declaration.
  envTarget.isLocalPreset = false; envTarget.noAuthActive = false; envTarget.noAuth = false;
  envTarget.endpointListing = { server_kind: 'ollama' };
  const ollama = buildEndpointModelPayload(row);
  envTarget.endpointListing = { server_kind: 'lm_studio' };
  const lmStudio = buildEndpointModelPayload(row);
  envTarget.endpointListing = { server_kind: 'vllm' };
  const plain = buildEndpointModelPayload(row);
  envTarget.endpointListing = null;

  // Confirmed-snapshot overrides win over the live form.
  const overridden = buildEndpointModelPayload(row, { baseUrl: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' });

  this.result = {
    cloud: { api_key: cloud.api_key, credential_action: cloud.credential_action, auth_mode: cloud.auth_mode, alias: cloud.alias, context: cloud.context_window_tokens, output: cloud.max_output_tokens, base_url: cloud.base_url, model: cloud.model },
    keyless: { api_key: keyless.api_key, auth_mode: keyless.auth_mode },
    residualNoAuth: { api_key: residualNoAuth.api_key, auth_mode: residualNoAuth.auth_mode },
    localWithKey: { api_key: localWithKey.api_key, credential_action: localWithKey.credential_action, auth_mode: localWithKey.auth_mode },
    localNoKey: { api_key: localNoKey.api_key, credential_action: localNoKey.credential_action },
    ollamaContext: ollama.context_window_tokens,
    lmStudioContext: lmStudio.context_window_tokens,
    plainContext: plain.context_window_tokens,
    ollamaOutput: ollama.max_output_tokens,
    overridden: { base_url: overridden.base_url, preset: overridden.preset },
  };
}
`));
  assert.equal(result.cloud.credential_action, 'cloud-ladder', 'a cloud row must reuse the doSave credential ladder (cloudCredentialAction)');
  assert.equal(result.cloud.api_key, 'sk-typed', 'a cloud row carries the trimmed typed key');
  assert.equal(result.cloud.alias, null, 'picker-added records carry the same null alias as a form save');
  assert.equal(result.cloud.auth_mode, null, 'auth_mode stays null without the keyless declaration');
  assert.equal(result.keyless.api_key, '', 'the typed key must be dropped under the ACTIVE keyless declaration (noAuthActive caliber, not the raw noAuth flag)');
  assert.equal(result.keyless.auth_mode, 'none', 'the keyless declaration must persist through auth_mode');
  assert.equal(result.residualNoAuth.api_key, 'sk-typed', 'a residual noAuth flag that is NOT active (coding plan) must not drop the typed key — the caliber is noAuthActive, never the raw flag');
  assert.equal(result.residualNoAuth.auth_mode, null, 'a residual noAuth flag on a coding plan must not persist an auth_mode declaration');
  assert.equal(result.localWithKey.credential_action, 'replace', 'the local lane with a typed key replaces the stored credential');
  assert.equal(result.localWithKey.api_key, 'sk-typed', 'the local lane with a typed key sends it trimmed');
  assert.equal(result.localWithKey.auth_mode, null, 'the keyless declaration never applies to the local lane');
  assert.equal(result.localNoKey.credential_action, 'keep_existing', 'the local lane without a key keeps the stored credential');
  assert.equal(result.localNoKey.api_key, '', 'the local lane without a key sends no key');
  assert.equal(result.ollamaContext, null, 'an ollama row must persist a NULL context declaration (a runtime-effective value must not min-clamp later probes)');
  assert.equal(result.lmStudioContext, null, 'an lm_studio row must persist a NULL context declaration');
  assert.equal(result.plainContext, 4096, 'a non-runtime-probed lane persists the probed context');
  assert.equal(result.ollamaOutput, 512, 'the output declaration is not gated');
  assert.equal(result.overridden.base_url, 'http://127.0.0.1:8000/v1', 'the confirmed snapshot URL must win over the live form URL');
  assert.equal(result.overridden.preset, 'local_vllm', 'the confirmed snapshot preset must win over the live form preset');
});

test('bookSaveOutcome + markSaveCommitted: the verdict gate, the absence tombstone, the floor and the request seq', () => {
  const bookSrc = extractShipped('const bookSaveOutcome = (keys, outcome) => {', '\n      };');
  const markSrc = extractShipped('const markSaveCommitted = (key, opts) => {', '\n      };');
  const result = hostJson(runWithPickerLogic(`
${REGISTRY_SRC}
let justSavedVersion = 0;
const envTarget = {
  savedModelKeys, keysHit,
  inFlightModelCreates: makeRegistry(),
  bridge: { models: { readModelsReadGeneration: () => 42 } },
  // Apply each received updater to a running numeric version (React setState
  // semantics): a version => version no-op bumps nothing and stays observable.
  justSavedBumps: [],
  setJustSavedVersion: updater => {
    justSavedVersion = updater(justSavedVersion);
    envTarget.justSavedBumps.push(updater);
  },
  onSaveCommitted: null,
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
with (__env) {
${markSrc}
${bookSrc}
  const record = { model: 'llama3', base_url: 'http://127.0.0.1:11434', preset: 'local_vllm' };
  const keys = modelDuplicationKeys('llama3', 'http://127.0.0.1:11434', '', 'local_vllm');
  const runCase = (outcome, pre) => {
    const registry = makeRegistry();
    const booked = [];
    envTarget.bridge = { models: { readModelsReadGeneration: () => 42 } };
    envTarget.inFlightModelCreates = registry;
    envTarget.onSaveCommitted = (key, opts) => { booked.push({ key, opts }); markSaveCommitted(key, opts); };
    // pre receives the FRESH registry so a case can seed prior state
    // (tombstones, stale seqs) — otherwise the asserted invalidation or
    // clear would pass vacuously against an always-empty book.
    if (pre) pre(registry);
    envTarget.justSavedBumps.length = 0;
    booked.length = 0;
    const versionBefore = justSavedVersion;
    bookSaveOutcome(keys, outcome);
    return {
      booked: booked.map(entry => entry.key).sort(),
      floors: booked.map(entry => entry.opts.absentRetirable),
      seqs: booked.map(entry => entry.opts.requestSeq),
      companions: booked.filter(entry => entry.opts.exactKey != null).map(entry => entry.opts.exactKey),
      justSavedBumps: envTarget.justSavedBumps.length,
      justSavedVersionDelta: justSavedVersion - versionBefore,
      committed: [...registry.committed].sort(),
      committedExact: [...registry.committedExact].sort(),
      exactByKey: [...registry.exactByKey.entries()].sort(),
      absentRetirable: [...registry.absentRetirable].sort(),
      requestSeqByKey: [...registry.requestSeqByKey.entries()].sort(),
      requestGenByKey: [...registry.requestGenByKey.entries()].sort(),
      tombstone: [...registry.acceptedAbsence].sort(),
    };
  };
  const raw = {
    keyCount: keys.size,
    keys: [...keys].sort(),
    absentOk: runCase({ refresh: 'ok', models: [], requestedSeq: 9 }),
    // A later sibling chain whose own verdict is 'failed' must still be refused
    // while the earlier accepted read proved the deletion.
    failedAfterAbsent: runCase({ refresh: 'failed', requestedSeq: 10 }, () => bookSaveOutcome(keys, { refresh: 'ok', models: [] })),
    // The tombstones are SEEDED, not assumed: the presentation arm must
    // actively invalidate prior deletion evidence, so a deleted invalidation
    // loop fails the tombstone assertion below instead of passing against a
    // registry that never held any (round-39 review).
    presentOk: runCase({ refresh: 'ok', models: [record], requestedSeq: 11 }, (registry) => {
      for (const key of keys) registry.acceptedAbsence.add(key);
    }),
    superseded: runCase({ refresh: 'superseded', requestedSeq: 12 }),
    deferred: runCase({ refresh: 'deferred' }),
    // A STALE seq is seeded so the no-seq booking must actively CLEAR it —
    // asserting an empty seq map on a fresh registry passes even with the
    // delete arm removed (round-39 review).
    legacy: runCase(null, (registry) => { registry.requestSeqByKey.set([...keys][0], 99); }),
    // Pre-seed requestGenByKey AND return a null ack generation: a null-arm
    // delete removal or a bogus write leaves the seeded 77 / wrong entry behind.
    nullAckGen: runCase(null, (registry) => {
      envTarget.bridge = { models: { readModelsReadGeneration: () => null } };
      for (const key of keys) registry.requestGenByKey.set(key, 77);
    }),
    // Legacy-bridge shape: the getter is ABSENT entirely (the guard must fall
    // to the null arm, not crash). Bookkeeping must match the getter-present
    // cases exactly — tombstones invalidated and the pre-seeded 77 cleared —
    // so deleting the typeof guard (an unconditional getter call) goes red.
    noGetter: runCase({ refresh: 'ok', models: [record], requestedSeq: 11 }, (registry) => {
      envTarget.bridge = { models: {} };
      for (const key of keys) {
        registry.acceptedAbsence.add(key);
        registry.requestGenByKey.set(key, 77);
      }
    }),
  };
  this.result = raw;
}
`));
  assert.equal(result.keyCount, 3, 'the fixture must exercise all three identity channels');
  assert.deepEqual(result.absentOk.booked, [], 'an accepted tail list that LACKS the identity proves deletion — nothing may be booked');
  assert.deepEqual(result.absentOk.tombstone, result.keys, 'the accepted absence must be recorded for EVERY identity key');
  assert.equal(result.absentOk.justSavedBumps, 0, 'a refused booking bumps nothing (no re-render was needed)');
  assert.deepEqual(result.failedAfterAbsent.booked, [], 'a later sibling chain must be refused while the deletion evidence stands');
  assert.deepEqual(result.failedAfterAbsent.absentRetirable, [], 'a refused booking must not grant the absence floor either');
  assert.equal(result.failedAfterAbsent.justSavedBumps, 0, 'a booking refused by prior deletion evidence bumps nothing (no book write occurred)');
  assert.deepEqual(result.presentOk.booked, result.keys, 'an accepted list presenting the identity invalidates the evidence and books every key');
  // Non-vacuous since round-39: the registry was SEEDED with tombstones for
  // all three keys, so this assertion fails if the invalidation loop is
  // deleted (it previously passed against a registry that never held any).
  assert.deepEqual(result.presentOk.tombstone, [], 'the presented identity clears its own (pre-seeded) tombstone');
  assert.deepEqual(result.presentOk.committed, result.keys, 'the live module book must carry every identity key');
  assert.deepEqual(result.presentOk.absentRetirable, result.keys, 'an ok verdict grants the absence floor to every booked key');
  assert.deepEqual(result.presentOk.requestSeqByKey.map(entry => entry[1]), [11, 11, 11], 'the ok verdict forwards its own requestedSeq into the booking');
  assert.deepEqual(result.presentOk.requestGenByKey.map(entry => entry[1]), [42, 42, 42], 'every booking records its ack-time read START boundary');
  assert.equal(result.presentOk.companions.length, 1, 'the exact companion still travels with the primary booking only');
  assert.equal(result.presentOk.justSavedBumps, 3, 'every booked key bumps the just-saved version exactly once (a deleted bump call leaves the disabled state stale)');
  assert.equal(result.superseded.justSavedBumps, 3, 'superseded bookings still bump once per booked key — present-only bookkeeping must still flush the render');
  assert.equal(result.deferred.justSavedBumps, 3, 'deferred (null-seq) bookings still bump once per booked key — skipping their bump strands stale button states');
  assert.equal(result.legacy.justSavedBumps, 3, 'legacy verdict-less bookings still bump once per booked key');
  assert.equal(result.presentOk.justSavedVersionDelta, 3, 'applying all received updaters must advance justSavedVersion by exactly 3 (a version => version no-op leaves it unchanged)');
  assert.equal(result.superseded.justSavedVersionDelta, 3, 'superseded bookings must advance the applied justSavedVersion by exactly 3');
  assert.equal(result.deferred.justSavedVersionDelta, 3, 'deferred bookings must advance the applied justSavedVersion by exactly 3');
  assert.equal(result.legacy.justSavedVersionDelta, 3, 'legacy bookings must advance the applied justSavedVersion by exactly 3');
  assert.equal(result.absentOk.justSavedVersionDelta, 0, 'refused bookings must leave the applied justSavedVersion unchanged');
  assert.equal(result.failedAfterAbsent.justSavedVersionDelta, 0, 'bookings refused by prior deletion evidence must leave justSavedVersion unchanged');
  assert.deepEqual(result.presentOk.committedExact, [result.presentOk.companions[0]], 'the traveling companion joins the committed-exact book');
  assert.equal(result.presentOk.exactByKey.length, 1, 'exactByKey carries exactly the primary → companion mapping');
  assert.deepEqual(result.superseded.booked, result.keys, 'a superseded verdict still books');
  assert.deepEqual(result.superseded.floors, [false, false, false], 'a superseded verdict must stay present-only (no absence floor)');
  assert.deepEqual(result.superseded.seqs, [12, 12, 12], 'the superseded verdict carries its accepted request seq');
  assert.deepEqual(result.deferred.booked, result.keys, 'a deferred batch row still books');
  assert.deepEqual(result.deferred.floors, [false, false, false], 'a deferred batch row must book present-only');
  assert.deepEqual(result.deferred.seqs, [null, null, null], 'a deferred verdict books no request seq');
  assert.deepEqual(result.legacy.booked, result.keys, 'a verdict-less legacy bridge still books');
  assert.deepEqual(result.legacy.floors, [false, false, false], 'a verdict-less legacy bridge books present-only');
  // Non-vacuous since round-39: a stale seq (99) was seeded on the primary
  // key, so this fails if the no-seq delete arm is removed.
  assert.deepEqual(result.legacy.requestSeqByKey, [], 'a booking without a seq must CLEAR any previous seq for that key');
  assert.deepEqual(result.nullAckGen.booked, result.keys, 'a null ack-generation still books every identity key (non-vacuous case setup)');
  assert.deepEqual(result.nullAckGen.requestGenByKey, [], 'a null ack generation must DELETE pre-seeded requestGenByKey entries, never leave or overwrite them');
  // Non-vacuous since round-39: tombstones AND stale gen entries were seeded,
  // so a deleted typeof guard (unconditional getter call on the getter-less
  // bridge) throws inside markSaveCommitted and every assertion below goes
  // red instead of passing against an untouched registry.
  assert.deepEqual(result.noGetter.booked, result.keys, 'a bridge whose models object lacks the getter entirely still books every identity key');
  assert.deepEqual(result.noGetter.tombstone, [], 'the getter-less bridge invalidates pre-seeded tombstones exactly like the getter-present success case');
  assert.deepEqual(result.noGetter.committed, result.keys, 'the getter-less bridge still commits every identity key');
  assert.deepEqual(result.noGetter.absentRetirable, result.keys, 'the ok verdict still grants the absence floor without the getter');
  assert.deepEqual(result.noGetter.requestSeqByKey.map(entry => entry[1]), [11, 11, 11], 'the ok verdict forwards its requestedSeq without the getter');
  assert.deepEqual(result.noGetter.requestGenByKey, [], 'a missing getter falls to the null arm: pre-seeded requestGenByKey entries are cleared, never left or overwritten');
  assert.equal(result.noGetter.justSavedBumps, 3, 'the getter-less booking bumps the just-saved version exactly once per key');
  // The present-only registry sets, asserted directly: the floors arrays
  // above only observe the CALLBACK opts — deleting the set write in
  // markSaveCommitted left those green while the registry itself degraded.
  assert.deepEqual(result.superseded.absentRetirable, [], 'the superseded registry set stays present-only');
  assert.deepEqual(result.deferred.absentRetirable, [], 'the deferred registry set stays present-only');
  assert.deepEqual(result.legacy.absentRetirable, [], 'the legacy registry set stays present-only');
  assert.equal(result.superseded.committedExact.length, 1, 'the superseded arm records the exact companion');
  assert.equal(result.deferred.committedExact.length, 1, 'the deferred arm records the exact companion');
  assert.deepEqual(result.legacy.exactByKey, result.superseded.exactByKey, 'every booking arm maps the primary to the same companion');
});

test('handleLocalModelAdd: the sync latch and the sibling save mutex block the dispatch; the finally clears the latch', async () => {
  const src = extractShipped('async function handleLocalModelAdd(row) {', '\n      }');
  const result = hostJson(await runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
${REGISTRY_SRC}
// The shipped catch floors through SettingsView's normalizeSaveError helper
// (round-11); the harness mirrors its exact shape so the extracted handler
// runs the real degradation, with a stub copy key.
const normalizeSaveError = (error, fallback = '') => {
  const raw = typeof error === 'string'
    ? error
    : (error && typeof error.message === 'string' ? error.message : '');
  return raw.trim() || fallback;
};
const envTarget = {
  localAddInFlightRef: { current: false },
  savingModel: false, pickInFlightRef: { current: false }, addingAllModels: false, addAllModelsConfirm: null,
  modelDuplicationKeys, inFlightHits: null, keysHit,
  inFlightModelCreates: makeRegistry(),
  registerInFlightKeys: null, releaseInFlightKeys: null,
  setLocalAddBusyKey: null, setLocalAddError: () => {},
  settingsCopy: { saveModelUnknownError: 'save-unknown' },
  onSave: null, buildLocalModelPayload: row => ({ id: 'new-id', model: row.model, base_url: row.base_url, preset: row.preset }),
  bookSaveOutcome: () => {}, onInFlightRelease: () => {},
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
this.result = (async () => {
with (__env) {
${src}
  const row = { key: 'r1', model: 'demo', base_url: 'http://127.0.0.1:8000/v1', preset: 'local_vllm' };
  const rowKeys = [...modelDuplicationKeys(row.model, row.base_url, undefined, row.preset)];
  const runCase = async (seed, fail) => {
    const registry = makeRegistry();
    envTarget.inFlightModelCreates = registry;
    envTarget.inFlightHits = candidate => keysHit(candidate, registry);
    envTarget.registerInFlightKeys = booked => { for (const k of booked) registry.add(k); };
    envTarget.releaseInFlightKeys = booked => { for (const k of booked) registry.delete(k); };
    envTarget.localAddInFlightRef = { current: false };
    envTarget.savingModel = false; envTarget.pickInFlightRef = { current: false };
    envTarget.addingAllModels = false; envTarget.addAllModelsConfirm = null;
    let saves = 0;
    let latchDuringSave = null;
    const busyKeys = [];
    envTarget.setLocalAddBusyKey = value => busyKeys.push(value);
    envTarget.onSave = async () => {
      saves += 1;
      latchDuringSave = envTarget.localAddInFlightRef.current;
      if (fail) throw new Error('save failed');
      return { refresh: 'deferred' };
    };
    seed();
    await handleLocalModelAdd(row);
    return { saves, latchDuringSave, busyKeys, latch: envTarget.localAddInFlightRef.current, registrySize: registry.size };
  };
  const raw = {
    clear: await runCase(() => {}),
    latch: await runCase(() => { envTarget.localAddInFlightRef.current = true; }),
    saving: await runCase(() => { envTarget.savingModel = true; }),
    pick: await runCase(() => { envTarget.pickInFlightRef.current = true; }),
    batch: await runCase(() => { envTarget.addingAllModels = true; }),
    confirm: await runCase(() => { envTarget.addAllModelsConfirm = { addable: [] }; }),
    inFlight: await runCase(() => { envTarget.registerInFlightKeys(rowKeys); }),
    failure: await runCase(() => {}, true),
  };
  return raw;
}
})();
`));
  assert.equal(result.clear.saves, 1, 'positive control: an unblocked row add dispatches exactly one save');
  assert.equal(result.latch.saves, 0, 'the sync in-flight ref must block the dispatch (a busy-key state check alone loses the double-click race)');
  assert.equal(result.saving.saves, 0, 'a pending form save must block the row add');
  assert.equal(result.pick.saves, 0, 'a pending endpoint row add must block the row add');
  assert.equal(result.batch.saves, 0, 'a running add-all batch must block the row add');
  assert.equal(result.confirm.saves, 0, 'a pending batch confirmation must block the row add');
  assert.equal(result.inFlight.saves, 0, 'an identity already in flight must block the row add');
  assert.equal(result.clear.latchDuringSave, true, 'the sync latch must engage BEFORE the await (a state-only check loses the double-click race)');
  assert.deepEqual(result.clear.busyKeys, ['r1', null], 'the busy key must be raised for the row and cleared on settle');
  assert.equal(result.clear.latch, false, 'the latch must clear on settle');
  // Observed since round-39 (the field was computed but never asserted):
  // the finally must release the booked keys on BOTH settle paths, or the
  // registry grows by the row's identity on every add and the in-flight
  // guard blocks every later add of the same row.
  assert.equal(result.clear.registrySize, 0, 'the finally must release the booked keys on settle');
  assert.equal(result.failure.saves, 1, 'the failure path still dispatched once');
  assert.equal(result.failure.latch, false, 'the latch must clear on the FAILURE path too — a stuck latch blocks every later row add');
  assert.deepEqual(result.failure.busyKeys, ['r1', null], 'the busy key must clear on the FAILURE path too (a success-only clear strands every later row add)');
  assert.equal(result.failure.registrySize, 0, 'the finally must release the booked keys on the FAILURE path too');
});

test('handleEndpointModelPick: the re-entry guard, the registry belts and the finally cleanup', async () => {
  const src = extractShipped('async function handleEndpointModelPick(row) {', '\n      }');
  const result = hostJson(await runWithPickerLogic(`
${REGISTRY_SRC}
${REFUSAL_LOGIC_SRC}
const envTarget = {
  pickInFlightRef: { current: false },
  savingModel: false, addingAllModels: false, addAllModelsConfirm: null,
  modelDuplicationKeys, draftEffectiveRoute, keysHit,
  baseUrl: 'http://127.0.0.1:8000/v1', endpointMode: '', preset: 'local_vllm', vendor: '',
  inFlightHits: null, inFlightModelCreates: makeRegistry(),
  registerInFlightKeys: null, releaseInFlightKeys: null,
  setPickSavingModel: null,
  onSave: null,
  buildEndpointModelPayload: row => ({ id: 'new-id', model: row.id }),
  bookSaveOutcome: () => {},
  setEndpointAddResult: () => {},
  settingsCopy: {
    addedCount: n => 'added ' + n,
    imageCapabilitySaveFailed: body => 'Save failed: ' + body,
    saveModelUnknownError: 'save-unknown',
    modelSaveRefusals: { duplicate_identity: 'dup-localized' },
  },
  onInFlightRelease: () => {},
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
this.result = (async () => {
with (__env) {
${src}
  const row = { id: 'demo', title: 'Demo' };
  const keys = modelDuplicationKeys(row.id, envTarget.baseUrl, draftEffectiveRoute('', 'local_vllm', row.id, envTarget.baseUrl, ''), 'local_vllm');
  const primary = [...keys][0];
  const runCase = async (seed, failKind) => {
    const registry = makeRegistry();
    envTarget.inFlightModelCreates = registry;
    envTarget.inFlightHits = candidate => keysHit(candidate, registry);
    envTarget.registerInFlightKeys = booked => { for (const k of booked) registry.add(k); };
    envTarget.releaseInFlightKeys = booked => { for (const k of booked) registry.delete(k); };
    envTarget.pickInFlightRef = { current: false };
    envTarget.savingModel = false; envTarget.addingAllModels = false; envTarget.addAllModelsConfirm = null;
    let saves = 0;
    let registeredDuringSave = -1;
    let latchDuringSave = null;
    const busyFlags = [];
    const notices = [];
    envTarget.setPickSavingModel = value => busyFlags.push(value);
    envTarget.setEndpointAddResult = value => notices.push(value);
    envTarget.onSave = async () => {
      saves += 1;
      registeredDuringSave = registry.size;
      latchDuringSave = envTarget.pickInFlightRef.current;
      if (failKind === 'plain' || failKind === true) throw new Error('pick failed');
      if (failKind === 'null') throw null;
      if (failKind === 'empty') throw new Error('');
      if (failKind === 'classified') throw new Error('[refusal:duplicate_identity] raw detail');
      return { refresh: 'deferred' };
    };
    seed(registry);
    await handleEndpointModelPick(row);
    return { saves, registeredDuringSave, latchDuringSave, busyFlags, notices, latch: envTarget.pickInFlightRef.current, registrySize: registry.size };
  };
  const raw = {
    clear: await runCase(() => {}),
    latch: await runCase(() => { envTarget.pickInFlightRef.current = true; }),
    saving: await runCase(() => { envTarget.savingModel = true; }),
    batch: await runCase(() => { envTarget.addingAllModels = true; }),
    confirm: await runCase(() => { envTarget.addAllModelsConfirm = { addable: [] }; }),
    committed: await runCase(r => { r.committed.add(primary); }),
    committedExact: await runCase(r => { r.committedExact.add(primary); }),
    listedGenuine: await runCase(r => { r.listedGenuine.add(primary); }),
    inFlight: await runCase(r => { r.add(primary); }),
    failure: await runCase(() => {}, 'plain'),
    nullNotice: await runCase(() => {}, 'null'),
    emptyNotice: await runCase(() => {}, 'empty'),
    classifiedNotice: await runCase(() => {}, 'classified'),
  };
  return raw;
}
})();
`));
  assert.equal(result.clear.saves, 1, 'positive control: an unblocked pick dispatches exactly one save');
  assert.ok(result.clear.registeredDuringSave > 0, 'the pick must register its identity in flight BEFORE the await');
  assert.equal(result.clear.registrySize, 0, 'the pick must release its in-flight keys on settle');
  assert.equal(result.latch.saves, 0, 'the sync ref must block a same-tick second click');
  assert.equal(result.saving.saves, 0, 'a pending form save must block the pick');
  assert.equal(result.batch.saves, 0, 'a running batch must block the pick');
  assert.equal(result.confirm.saves, 0, 'a pending batch confirmation must block the pick (the snapshot predates this save)');
  assert.equal(result.committed.saves, 0, 'a surviving committed booking must block the pick');
  assert.equal(result.committedExact.saves, 0, 'a committed exact-channel companion must block the pick');
  assert.equal(result.listedGenuine.saves, 0, 'a confirmed genuine identity in the mirror must block the pick');
  assert.equal(result.inFlight.saves, 0, 'an identity already in flight from another entry must block the pick');
  assert.equal(result.clear.latchDuringSave, true, 'the sync in-flight ref must be raised BEFORE the await (same-tick double click)');
  assert.deepEqual(result.clear.busyFlags, [true, false], 'the busy state must be raised before the await and cleared on settle');
  assert.equal(result.clear.latch, false, 'the in-flight ref must clear on settle');
  assert.equal(result.failure.latch, false, 'the in-flight ref must clear on the failure path too (a retry must stay possible)');
  assert.deepEqual(result.failure.busyFlags, [true, false], 'the busy state must clear on the failure path too');
  assert.equal(result.failure.registrySize, 0, 'the registry must release the keys on the failure path too');
  // Round-2 review (item 4): the endpoint-add single-row notice routes
  // through the shared saveFailureText localizer — a raw failure wraps once,
  // an empty/null rejection floors to saveModelUnknownError exactly once (no
  // "Save failed: Failed to save the model..." double wrap), and a classified
  // refusal renders its localized copy without an extra wrapper.
  assert.deepEqual(result.clear.notices[0], { ok: true, text: 'added 1', addedCount: 1 }, 'positive control: success notice unchanged');
  assert.equal(result.failure.notices[0].text, 'Save failed: pick failed', 'raw single-row failure wraps once');
  assert.equal(result.nullNotice.notices[0].text, 'save-unknown', 'a null single-row rejection renders the generic floor once, not double-wrapped');
  assert.equal(result.emptyNotice.notices[0].text, 'save-unknown', "an Error('') single-row rejection renders the generic floor once");
  assert.equal(result.classifiedNotice.notices[0].text, 'dup-localized', 'a classified single-row refusal renders localized copy without an extra "Save failed:" wrapper');
  assert.equal(result.classifiedNotice.notices[0].ok, false, 'the failure notice stays red');
});

test('endpoint-add batch catch notice localizes once and never double-wraps the floor', async () => {
  // Extract the shipped batch catch block (the reload attempt + notice) and
  // execute it in a vm realm so a revert to imageCapabilitySaveFailed(
  // saveFailureBody(...)) fails here behaviorally, not just on a source pin.
  const marker = '// 中途失败:已落库的前缀行保留';
  const markerAt = settingsViewSource.indexOf(marker);
  assert.ok(markerAt > 0, 'the batch catch notice marker must stay extractable');
  const catchOpen = settingsViewSource.lastIndexOf('} catch (e) {', markerAt);
  const catchClose = settingsViewSource.indexOf('        }\n        finally {', markerAt);
  assert.ok(catchOpen > 0 && catchClose > catchOpen, 'the batch catch block must stay extractable');
  const catchBody = settingsViewSource.slice(catchOpen + '} catch (e) {'.length, catchClose);
  const result = hostJson(await runWithPickerLogic(`
${REFUSAL_LOGIC_SRC}
const catchBody = ${JSON.stringify(catchBody)};
const copy = {
  imageCapabilitySaveFailed: body => 'Save failed: ' + body,
  saveModelUnknownError: 'save-unknown',
  modelSaveRefusals: { duplicate_identity: 'dup-localized' },
};
async function runCase(e) {
  const notices = [];
  let reloads = 0;
  const bridge = { models: { reloadSavedModels: async () => { reloads += 1; } } };
  const fn = new Function(
    'e', 'bridge', 'batchReloadAvailable', 'grantBatchClosingFloor', 'closing', 'settingsCopy', 'setEndpointAddResult',
    'return (async () => {\\n' + catchBody + '\\n})();',
  );
  await fn(e, bridge, true, () => {}, { seq: 0 }, copy, value => notices.push(value));
  return { notices, reloads };
}
this.result = (async () => ({
  plain: await runCase(new Error('save_model: batch boom')),
  nullRejection: await runCase(null),
  emptyRejection: await runCase(new Error('')),
  classified: await runCase(new Error('save_model: [refusal:duplicate_identity] raw detail')),
}))();
`));
  assert.equal(result.plain.reloads, 1, 'the batch catch still performs its best-effort reload');
  assert.equal(result.plain.notices[0].text, 'Save failed: batch boom', 'the batch catch strips the command prefix and wraps the raw detail once');
  assert.equal(result.nullRejection.notices[0].text, 'save-unknown', 'a null batch-catch rejection renders the generic floor once, never double-wrapped');
  assert.equal(result.emptyRejection.notices[0].text, 'save-unknown', "an Error('') batch-catch rejection renders the generic floor once");
  assert.equal(result.classified.notices[0].text, 'dup-localized', 'a classified batch-catch refusal renders localized copy without an extra "Save failed:" wrapper');
});

test('applyProbedFacts: fills only EMPTY fields, read from the latest-values ref at resolve time', () => {
  const src = extractShipped('function applyProbedFacts(result) {', '\n      }');
  const result = hostJson(runWithPickerLogic(`
const calls = [];
const envTarget = {
  latestFieldsRef: { current: { contextWindow: '', maxOutput: '' } },
  setContextWindow: value => calls.push('context=' + value),
  setMaxOutput: value => calls.push('output=' + value),
  setFilledFromEndpoint: value => calls.push('filled=' + value),
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
with (__env) {
${src}
  const runCase = (fields, probe) => {
    calls.length = 0;
    envTarget.latestFieldsRef = { current: fields };
    applyProbedFacts(probe);
    return calls.join(',');
  };
  const raw = {
    bothEmpty: runCase({ contextWindow: '', maxOutput: '' }, { ok: true, context_window_tokens: 4096, max_output_tokens: 512 }),
    contextTaken: runCase({ contextWindow: '128000', maxOutput: '' }, { ok: true, context_window_tokens: 4096, max_output_tokens: 512 }),
    bothTaken: runCase({ contextWindow: '128000', maxOutput: '256' }, { ok: true, context_window_tokens: 4096, max_output_tokens: 512 }),
    notOk: runCase({ contextWindow: '', maxOutput: '' }, { ok: false, context_window_tokens: 4096 }),
    legacyBackend: runCase({ contextWindow: '', maxOutput: '' }, { ok: true }),
    zeroProbe: runCase({ contextWindow: '', maxOutput: '' }, { ok: true, context_window_tokens: 0, max_output_tokens: -1 }),
    // Non-finite probes must be refused too: the '> 0' leg alone passes
    // Infinity, and writing "Infinity" into the numeric fields is the exact
    // degradation the Number.isFinite guard exists to prevent (round-39
    // review — the guard lost its source pin in the behavioural rewrite).
    infiniteProbe: runCase({ contextWindow: '', maxOutput: '' }, { ok: true, context_window_tokens: Infinity, max_output_tokens: Infinity }),
  };
  this.result = raw;
}
`));
  assert.equal(result.bothEmpty, 'context=4096,output=512,filled=true', 'empty fields take the probed facts and raise the filled hint');
  assert.equal(result.contextTaken, 'output=512,filled=true', 'a non-empty context field must NEVER be overwritten');
  assert.equal(result.bothTaken, '', 'nothing is written when both fields already carry a value');
  assert.equal(result.notOk, '', 'a failed probe writes nothing');
  assert.equal(result.legacyBackend, '', 'an older backend without the fact fields writes nothing');
  assert.equal(result.zeroProbe, '', 'a non-positive probe writes nothing');
  assert.equal(result.infiniteProbe, '', 'a non-finite probe writes nothing — Infinity passes `> 0` but must fail the Number.isFinite guard');
});

test('probe-state invalidation: base URL / model id / catalog / manual-local switches drop the stale probe state', () => {
  const baseUrlSrc = extractShipped('function handleBaseUrlChange(value) {', '\n      }');
  const modelIdSrc = extractShipped('function handleModelIdChange(value) {', '\n      }');
  const manualSrc = extractShipped('function startManualLocalModel() {', '\n      }');
  const catalogSrc = extractShipped('function applyCatalogItem(group, item) {', '\n      }');
  const result = hostJson(runWithPickerLogic(`
const calls = [];
const rec = name => (...args) => { calls.push(name + '=' + JSON.stringify(args[0] === undefined ? null : args[0])); };
const envTarget = {
  setBaseUrl: rec('setBaseUrl'), setBaseUrlPortError: rec('setBaseUrlPortError'),
  setModel: rec('setModel'), setName: rec('setName'), setPreset: rec('setPreset'),
  setContextWindow: rec('setContextWindow'), setMaxOutput: rec('setMaxOutput'),
  setApiKey: rec('setApiKey'), setKeyAction: rec('setKeyAction'),
  setLocalKeyEnabled: rec('setLocalKeyEnabled'), setNoAuth: rec('setNoAuth'),
  setCustomModel: rec('setCustomModel'), setPickerOpen: rec('setPickerOpen'),
  setProviderModelPickerOpen: rec('setProviderModelPickerOpen'),
  setProviderKey: rec('setProviderKey'), setProviderKind: rec('setProviderKind'),
  setVendor: rec('setVendor'), setEndpointMode: rec('setEndpointMode'),
  setReasoningEffort: rec('setReasoningEffort'),
  setEndpointListing: rec('setEndpointListing'), setEndpointPickerOpen: rec('setEndpointPickerOpen'),
  setAddAllModelsConfirm: rec('setAddAllModelsConfirm'), setEndpointAddResult: rec('setEndpointAddResult'),
  setFetchModelsMessage: rec('setFetchModelsMessage'), setFilledFromEndpoint: rec('setFilledFromEndpoint'),
  setImageCapability: rec('setImageCapability'),
  renormalizeReasoningEffort: rec('renormalizeReasoningEffort'),
  imageCapabilityForCatalogModel: () => 'auto',
  reasoningEffortForModelSwitch: () => 'low',
  imageCapabilityTouched: true, nameTouched: true,
  preset: 'openai_compatible', model: 'demo', vendor: '', baseUrl: 'https://old/v1', endpointMode: '',
  initial: { __new: true },
  settingsCopy: { localModelName: () => 'local' },
  t: {}, localVllmSupported: true,
  MODEL_PRESET_DEFS: { local_vllm: { baseUrl: 'http://127.0.0.1:8000/v1', model: '' }, deepseek: { baseUrl: 'https://api.deepseek.com', model: 'deepseek-chat' } },
  normalizedProviderBaseUrl: () => 'https://catalog/v1',
  PROVIDER_KIND_CUSTOM: 'custom', PROVIDER_KIND_OFFICIAL_API: 'official',
  presetProviderLabel: () => 'label',
};
const __env = new Proxy(envTarget, ${ENV_PROXY});
with (__env) {
${baseUrlSrc}
${modelIdSrc}
${manualSrc}
${catalogSrc}
  const run = fn => { calls.length = 0; fn(); return [...calls]; };
  this.result = {
    baseUrl: run(() => handleBaseUrlChange('https://new/v1')),
    modelId: run(() => handleModelIdChange('other')),
    manual: run(() => startManualLocalModel()),
    catalog: run(() => applyCatalogItem({ preset: 'openai_compatible', key: 'k', providerKind: 'custom', vendor: '' }, { model: 'm', title: 'T' })),
  };
}
`));
  const has = (list, entry) => list.includes(entry);
  assert.ok(has(result.baseUrl, 'setEndpointListing=null'), 'a base URL change must drop the probed listing');
  assert.ok(has(result.baseUrl, 'setEndpointPickerOpen=false'), 'a base URL change must close the picker');
  assert.ok(has(result.baseUrl, 'setAddAllModelsConfirm=null'), 'a base URL change must discard the pending batch');
  assert.ok(has(result.baseUrl, 'setEndpointAddResult=null'), 'a base URL change must drop the add notice');
  assert.ok(has(result.baseUrl, 'setFetchModelsMessage=null'), 'a base URL change must clear the stale fetch-failure message');
  assert.ok(has(result.modelId, 'setFilledFromEndpoint=false'), 'a manual model-ID edit must clear the filled-from-endpoint hint');
  assert.ok(has(result.manual, 'setEndpointListing=null'), 'the manual-local switch must drop the probed listing');
  assert.ok(has(result.manual, 'setEndpointPickerOpen=false'), 'the manual-local switch must close the picker');
  assert.ok(has(result.manual, 'setAddAllModelsConfirm=null'), 'the manual-local switch must discard the pending batch');
  assert.ok(has(result.manual, 'setEndpointAddResult=null'), 'the manual-local switch must drop the add notice');
  assert.ok(has(result.manual, 'setFetchModelsMessage=null'), 'the manual-local switch must clear the stale fetch-failure message');
  assert.ok(has(result.catalog, 'setEndpointListing=null'), 'a catalog switch must drop the probed listing');
  assert.ok(has(result.catalog, 'setEndpointPickerOpen=false'), 'a catalog switch must close the picker');
  assert.ok(has(result.catalog, 'setAddAllModelsConfirm=null'), 'a catalog switch must discard the pending batch');
  assert.ok(has(result.catalog, 'setEndpointAddResult=null'), 'a catalog switch must drop the add notice');
  assert.ok(has(result.catalog, 'setFetchModelsMessage=null'), 'a catalog switch must clear the stale fetch-failure message');
});

test('identity fold: the URL key, the official-OpenAI Responses arm and the DeepSeek override', () => {
  const result = hostJson(runWithPickerLogic(`
const key = (url, preset) => modelDuplicationKey('demo', url, '', preset || 'custom');
this.result = {
  tripleSuffix: key('https://a.com/v1/chat/completions/chat/completions/chat/completions') === key('https://a.com/v1'),
  doubleSlash: key('https://a.com/v1//chat/completions') === key('https://a.com/v1'),
  suffixCase: key('https://a.com/v1/Chat/Completions') === key('https://a.com/v1'),
  minimax: key('https://api.minimax.chat/v1') === key('https://api.minimaxi.com/v1'),
  minimaxNotOrigin: key('https://api.minimax.chatty/v1') !== key('https://api.minimaxi.com/v1'),
  pathCase: key('https://GW.test/v1/TenantA') === key('https://gw.test/v1/TenantA'),
  pathCaseKept: key('https://gw.test/v1/TenantA') !== key('https://gw.test/v1/tenanta'),
  defaultPort: key('https://a.com:443/v1') === key('https://a.com/v1'),
  userinfoCaseKept: key('https://User@GW.test/v1') !== key('https://user@gw.test/v1'),
  userinfoHostFolded: key('https://User@GW.TEST/v1') === key('https://User@gw.test/v1'),
  openaiOfficial: effectiveRouteKey('', 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1'),
  openaiNonGpt: effectiveRouteKey('', 'openai', 'llama-3', 'https://api.openai.com/v1'),
  openaiAggregator: effectiveRouteKey('', 'openai', 'gpt-6.1-sol', 'https://gw.test/v1'),
  explicitWins: effectiveRouteKey('chat', 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1'),
  deepseekOverride: savedModelEffectiveRoute({ base_url: 'https://api.deepseek.com/v1', vendor: 'claude', preset: 'openai_responses', endpoint_mode: 'openai_responses', model: 'gpt-6.1-sol' }),
  deepseekPlain: savedModelEffectiveRoute({ base_url: 'https://api.deepseek.com/beta', preset: 'deepseek' }),
  vendorStampedOpenai: savedModelEffectiveRoute({ base_url: 'https://api.openai.com/v1', vendor: 'openai', preset: 'openai_compatible', model: 'gpt-6.1-sol' }),
  draftMatchesRecord: draftEffectiveRoute('', 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1', '') === savedModelEffectiveRoute({ base_url: 'https://api.openai.com/v1', preset: 'openai', model: 'gpt-6.1-sol' }),
};
`));
  assert.equal(result.tripleSuffix, true, 'the /chat/completions suffix fold must be IDEMPOTENT (triple-suffix witness)');
  assert.equal(result.doubleSlash, true, 'the exposed separator must be re-trimmed before the next suffix check');
  assert.equal(result.suffixCase, true, 'the suffix match folds case on the suffix only');
  assert.equal(result.minimax, true, 'the legacy MiniMax origin must fold onto its migrated replacement');
  assert.equal(result.minimaxNotOrigin, true, 'a host that merely starts with the legacy origin must NOT fold');
  assert.equal(result.pathCase, true, 'scheme+host fold case');
  assert.equal(result.pathCaseKept, true, 'the path keeps its case (a tenant segment must not fold)');
  assert.equal(result.defaultPort, true, 'an explicit default port is the same transport endpoint');
  assert.equal(result.userinfoCaseKept, true, 'userinfo keeps its case (a credential segment must not fold)');
  assert.equal(result.userinfoHostFolded, true, 'the host after the userinfo still folds case');
  assert.equal(result.openaiOfficial, 'openai_responses', 'the official OpenAI catalog entry rides the Responses wire for catalog GPT ids');
  assert.equal(result.openaiNonGpt, '', 'a non-GPT id on the official host stays Chat');
  assert.equal(result.openaiAggregator, '', 'an aggregator host stays Chat');
  assert.equal(result.explicitWins, '', 'a recognized explicit endpoint_mode wins over the derived arm');
  assert.equal(result.deepseekOverride, '', 'the official DeepSeek override must run BEFORE the explicit endpoint_mode arm');
  assert.equal(result.deepseekPlain, '', 'every DeepSeek record shape converges on the Chat key');
  assert.equal(result.vendorStampedOpenai, 'openai_responses', 'the record fold carries the vendor-first openai leg');
  assert.equal(result.draftMatchesRecord, true, 'the draft fold and the record fold must agree for the same configuration');
});
