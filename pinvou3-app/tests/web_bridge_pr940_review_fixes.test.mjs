import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const webBridgeRoot = path.join(root, 'src', 'platform', 'web');
const webSource = fs.readFileSync(path.join(webBridgeRoot, 'bridge.js'), 'utf8');
const tauriChatEventsSource = fs.readFileSync(
  path.join(root, 'src', 'platform', 'tauri', 'bridge', 'chat-events.js'), 'utf8');
const sharedHelpersSource = fs.readFileSync(
  path.join(root, 'src', 'shared', 'bridge-shared-helpers.js'), 'utf8');

// 取出某个具名函数体（到下一个顶层缩进的收尾大括号为止）。
function functionSlice(source, header) {
  const start = source.indexOf(header);
  assert.notEqual(start, -1, `${header} must exist`);
  const end = source.indexOf('\n  }\n', start);
  assert.notEqual(end, -1, `${header} must close at the lane indent`);
  return source.slice(start, end);
}

// ── 缺陷 1：{start:-1,end:-1} 哨兵守卫（web 消费方）──────────────────
{
  const slice = functionSlice(webSource, 'function mergeHydratedChatItems(liveChatItems, liveCurrentStreamId)');
  assert.match(slice, /if \(range && range\.start < 0\) return;/,
    'web mergeHydratedChatItems must drop the start=-1 interrupted-range sentinel (tauri parity)');
  assert.ok(
    slice.indexOf('if (range && range.start < 0) return;') < slice.indexOf('let existingIndex = -1;'),
    'the sentinel guard must run before the range/availableByKey branch');
}

// ── 缺陷 2：后台会话加载的批次序 + 在途转前台放弃 ────────────────────
{
  const slice = functionSlice(webSource, 'async function ensureSessionBufferLoaded(sid) {');
  assert.match(slice, /buf\.backgroundLoadSeq = \(buf\.backgroundLoadSeq \|\| 0\) \+ 1;/,
    'the web background load must take a batch sequence at issue time');
  assert.match(slice, /const loadSeq = buf\.backgroundLoadSeq;/);
  const latestGate = 'if (loadSeq !== buf.backgroundLoadSeq || sid === state.activeSessionId) return;';
  assert.equal(slice.split(latestGate).length - 1, 2,
    'both the pre-aux and post-aux windows must gate on the newest load + still-background session');
  const seqMark = 'if (loadSeq === buf.backgroundLoadSeq) buf.loadedFromDisk = true;';
  assert.equal(slice.split(seqMark).length - 1, 2,
    'both count early-returns must only mark loadedFromDisk for the newest load');
  // 三处写入：两处计数早退（受批次序保护）+ 末尾同步提交段（已过最终验收）。
  assert.equal(slice.split('buf.loadedFromDisk = true;').length - 1, 3,
    'loadedFromDisk must be written exactly at the two guarded early-returns and the final commit');
  const lastGate = slice.lastIndexOf(latestGate);
  const lastWrite = slice.lastIndexOf('buf.loadedFromDisk = true;');
  assert.ok(lastGate !== -1 && lastWrite > lastGate,
    'the final commit may only mark loadedFromDisk after the newest-load/foreground gate');
}

// ── 缺陷 3：启动批处理窗内的首帧 ────────────────────────────────────
{
  assert.match(webSource,
    /function isNotifySuppressed\(\) \{ return suppressNotify \|\| startupNotificationBatching; \}/,
    'the suppression probe must mirror immediateNotify() real short-circuit');
  const slice = functionSlice(webSource, 'function scheduleStreamNotify(sid, firstDelta) {');
  assert.match(slice, /firstDelta && !isNotifySuppressed\(\)/,
    'a first delta suppressed by the startup batching window must fall through to the coalesced frame');
  assert.doesNotMatch(slice, /!suppressNotify/,
    'the predicate must not read suppressNotify alone');
}

// ── 缺陷 4（源码钉）：web 设置写入走 publishSettings ─────────────────
{
  for (const header of ['async function saveSettings(patch) {', 'async function saveSearchSettings(search) {']) {
    const slice = functionSlice(webSource, header);
    assert.match(slice, /window\.PinvouBridgeShared\.publishSettings\(state, settings\);/,
      `${header} must publish through publishSettings (invalidates in-flight read tokens)`);
    assert.doesNotMatch(slice, /state\.settings = await invoke\(/,
      `${header} must not assign state.settings directly`);
  }
}

// ── 缺陷 5：远端准入剥离 provenance mark（两条 lane）──────────────────
for (const [label, source] of [['web', webSource], ['tauri chat-events', tauriChatEventsSource]]) {
  assert.match(source, /function remoteSceneBubbleText\(sceneText\) \{/, `${label} must define the strip helper`);
  const helper = functionSlice(source, 'function remoteSceneBubbleText(sceneText) {');
  assert.match(helper, /__PINVOU_SCENE_PAYLOAD__/);
  assert.match(helper, /stripSceneProvenanceMark/,
    `${label} must consume the published stripper`);
  assert.match(helper, /splitSessionMentionBlock/,
    `${label} must strip after the mention block (same order as history replay)`);
  assert.match(source, /text: sceneSplit \? remoteSceneBubbleText\(sceneSplit\.text\) : content/,
    `${label} remote admission must route the scene body through the strip helper`);
}

// ── 缺陷 4（行为腿）：在途 loadSettings 不得覆盖刚保存的设置 ──────────
const storage = new Map();
const localStorage = {
  getItem(key) { return storage.has(key) ? storage.get(key) : null; },
  setItem(key, value) { storage.set(key, String(value)); },
  removeItem(key) { storage.delete(key); },
};
const documentObject = {
  readyState: 'loading',
  addEventListener() {},
  createElement() { return { click() {}, remove() {}, style: {}, setAttribute() {} }; },
  body: { appendChild() {} },
};
let invokeResponse = async () => null;
const windowObject = {
  PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
  __TAURI__: {
    core: { invoke: (...args) => invokeResponse(...args) },
    event: { listen: async () => function () {} },
    dialog: { open: async () => null },
  },
  location: { search: '', href: 'https://example.test/pinvou3/remote/' },
  localStorage,
  crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
  performance: { now: () => 0 },
  btoa,
  atob,
  addEventListener() {},
  setTimeout,
  clearTimeout,
};
const context = vm.createContext({
  window: windowObject,
  document: documentObject,
  navigator: { mediaDevices: null },
  localStorage,
  console,
  setTimeout,
  clearTimeout,
  setInterval,
  clearInterval,
  btoa,
  atob,
  structuredClone,
  URL,
  URLSearchParams,
  Blob,
  Uint8Array,
  ArrayBuffer,
  TextEncoder,
  TextDecoder,
});
vm.runInContext(fs.readFileSync(path.join(root, 'src', 'shared', 'bridge-shared-helpers.js'), 'utf8'),
  context, { filename: 'shared/bridge-shared-helpers.js' });
vm.runInContext(webSource, context, { filename: 'platform/web/bridge.js' });
const flat = windowObject.TauriBridge;

let getSettingsIssued = false;
let releaseGetSettings;
const inFlightGetSettings = new Promise((resolve) => { releaseGetSettings = resolve; });
invokeResponse = async (command) => {
  if (command === 'get_settings') { getSettingsIssued = true; return inFlightGetSettings; }
  if (command === 'web_access_update_settings') return { language: 'en', marker: 'saved' };
  return null;
};

// setActiveModel → loadSettings 是可达路径：读在途时用户保存设置。
const switching = flat.setActiveModel('model-1');
for (let guard = 0; !getSettingsIssued && guard < 200; guard += 1) {
  await new Promise((resolve) => { setImmediate(resolve); });
}
assert.equal(getSettingsIssued, true, 'setActiveModel must reach the in-flight get_settings read');
assert.equal(await flat.saveSettings({ language: 'en' }), true);
releaseGetSettings({ language: 'zh-Hans', marker: 'stale' });
await switching;

assert.equal(flat.getState().settings.marker, 'saved',
  'an in-flight get_settings must not overwrite settings the user just saved');

console.log('web bridge PR #940 review fixes passed');

// ── round-7 审 B-2：模型解析失败清掉陈旧的生效配置快照 ────────────────
{
  const slice = functionSlice(sharedHelpersSource, 'async function loadEffectiveModelConfig(sessionId) {');
  assert.match(slice, /model_selection_unavailable/,
    'the resolution failure must be distinguished from transport failures');
  assert.match(slice, /state\.effectiveModelConfig = null;/,
    'an unavailable model selection must clear the stale snapshot instead of pinning the deleted model');
  assert.match(slice, /if \(String\(error && error\.message \|\| error\)\.includes\('model_selection_unavailable'\)\) \{\n\s*state\.effectiveModelConfig = null;\n\s*notify\(\);\n\s*\}\n\s*return false;/,
    'the unavailable branch clears and notifies; all other failures keep the snapshot untouched');
}

// ── round-8 follow-ups:steered 气泡不入 ui_turn_index;桌面权威刷新让位新本地锚点 ──
{
  const chatSource = fs.readFileSync(
    path.join(root, 'src', 'platform', 'tauri', 'bridge', 'chat.js'), 'utf8');
  const counterSlice = functionSlice(sharedHelpersSource, 'function visibleUserTurnIndex() {');
  assert.match(counterSlice, /!item\.steeredMidTurn/,
    'the shared ui_turn_index counter must exclude steered injection bubbles (the projection excludes them, counting them silently degrades exact pairing)');
  const anchorCount = chatSource.match(
    /ui_turn_index: Math\.max\(0, state\.chatItems\.filter\(function \(item\) \{ return item && item\.type === "user" && !item\.steeredMidTurn; \}\)\.length - 1\)/);
  assert.ok(anchorCount,
    'the local send anchor must count only non-steered user bubbles');
  const refreshSlice = functionSlice(tauriChatEventsSource, 'function refreshAuthoritativeTurnTimeline(sessionId) {');
  assert.match(refreshSlice, /const readStartedAt = Date\.now\(\);/,
    'the authoritative refresh must stamp its read start');
  assert.match(refreshSlice, /freshLocalStart/,
    'a local user_start newer than the read must defer the wholesale replace (native lane epoch discipline)');
  assert.match(refreshSlice, /if \(freshLocalStart\) return;/,
    'the fresh-local gate must sit before the commit');
}
