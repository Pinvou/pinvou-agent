import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

import { deferred } from './helpers/deferred.mjs';

const source = (relative) => fs.readFileSync(new URL(`../src/${relative}`, import.meta.url), 'utf8');

/** Run the real lane and shared loaders; only the command transport is held. */
function boot(platform) {
  const listeners = new Map();
  const heldCommands = new Map();
  const failedCommands = new Set();
  const calls = [];
  // Search provider values must stay inside the native `SearchProvider` serde
  // enum (snake_case: bing | metaso | bocha | baidu | tavily), otherwise the
  // save would not survive a real native `update_search_settings` round trip.
  let persisted = {
    sidebar: { date_grouping: true }, search: { provider: 'bing' },
    memory_enabled: false,
    pet: { enabled: false, selected_pet: 'kept' },
    computer_use: { enabled: false }, global_shortcut_enabled: false,
  };
  // serde fidelity for the two settings-write commands: both patch structs
  // deserialize with deny_unknown_fields (GeneralSettingsPatch at
  // src-tauri/src/app/commands/settings.rs:2154, WebSettingsPatch at :2168),
  // and the web variant accepts ONLY memory_enabled and search — sidebar and
  // the rest are desktop authority the real web_access_update_settings
  // rejects (remote_control.rs web_access_update_settings). Nested structs
  // merge like the Rust fold: notifications field-by-field, sidebar/chat and
  // web search wholesale.
  const generalPatchKeys = ['theme', 'color_scheme', 'language', 'memory_enabled', 'notifications', 'sidebar', 'chat', 'advanced'];
  const webPatchKeys = ['memory_enabled', 'search'];
  const applySettingsPatch = (patchKeys, patch) => {
    for (const key of Object.keys(patch)) {
      if (!patchKeys.includes(key)) {
        throw new Error(`unknown field \`${key}\`, expected one of ${patchKeys.map(name => `\`${name}\``).join(', ')}: patch rejected`);
      }
    }
    const merged = { ...persisted };
    for (const key of patchKeys) {
      if (patch[key] !== undefined) merged[key] = patch[key];
    }
    if (patch.notifications !== undefined) {
      merged.notifications = { ...persisted.notifications, ...patch.notifications };
    }
    return merged;
  };
  let state;
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (failedCommands.delete(command)) throw new Error('fixture write failed');
    let value;
    if (command === 'get_settings') value = structuredClone(persisted);
    else if (command === 'update_settings') {
      persisted = applySettingsPatch(generalPatchKeys, args.patch);
      value = structuredClone(persisted);
    } else if (command === 'web_access_update_settings') {
      persisted = applySettingsPatch(webPatchKeys, args.patch);
      value = structuredClone(persisted);
    } else if (command === 'update_search_settings') {
      persisted = { ...persisted, search: args.search };
      value = structuredClone(persisted);
    } else if (command === 'set_global_shortcut_config') {
      value = { status: args.enabled ? 'registered' : 'disabled', accelerator: args.accelerator };
    } else if (command === 'list_models') value = { models: [], active_model_id: 'model' };
    else if (command === 'get_effective_model_config') value = { model: 'model' };
    else throw new Error(`Unexpected fixture command: ${command}`);
    const held = heldCommands.get(command)?.shift();
    if (!held) return value;
    held.entered.resolve(value);
    return held.response.promise;
  };
  const localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
  const window = {
    PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
    __TAURI__: {
      core: { invoke },
      event: { listen(name, handler) { listeners.set(name, handler); return Promise.resolve(() => {}); } },
      dialog: { open: async () => null },
    },
    localStorage, location: { search: '', href: 'https://example.test/' },
    performance: { now: () => 0 }, addEventListener() {}, setTimeout, clearTimeout,
  };
  const context = vm.createContext({
    window, localStorage, console: { warn() {}, error() {}, log() {} }, setTimeout, clearTimeout,
    setInterval: () => 0, clearInterval() {},
    document: { readyState: 'loading', addEventListener() {} }, navigator: {}, URL, URLSearchParams,
    // Capture trick: this method closes over the Node realm, so its inner
    // `structuredClone` resolves to the host global (no recursion). Bridge
    // code inside the VM calls the sandboxed method; `state` then holds the
    // exact live object the bridge handed to structuredClone (see
    // snapshotState in platform/web/bridge.js).
    structuredClone(value) { state = value; return structuredClone(value); },
  });
  vm.runInContext(source('shared/bridge-shared-helpers.js'), context);
  let settings;
  if (platform === 'tauri') {
    state = { settings: structuredClone(persisted), computerUse: { enabled: false } };
    vm.runInContext(source('platform/tauri/bridge/settings.js'), context);
    settings = window.__PINVOU_TAURI_BRIDGE_FEATURES__.settings({
      state, invoke, notify() {}, listen(name, handler) { listeners.set(name, handler); },
    });
  } else {
    vm.runInContext(source('platform/web/bridge.js'), context);
    settings = window.TauriBridge;
    settings.getState();
    state.settings = structuredClone(persisted);
  }
  // A second cluster on the same real state must participate in read ordering.
  const other = window.PinvouBridgeShared.create(platform === 'tauri' ? 'web' : 'tauriSettings', {
    state, invoke, notify() {},
  });
  return {
    state, settings, calls, listeners,
    refresh: () => listeners.get('models:changed')({ payload: {} }),
    read: () => other.loadSettings(),
    writeCommand: platform === 'tauri' ? 'update_settings' : 'web_access_update_settings',
    searchCommand: platform === 'tauri' ? 'update_search_settings' : 'web_access_update_settings',
    failNext(command) { failedCommands.add(command); },
    holdNext(command = 'get_settings') {
      const entered = deferred();
      const response = deferred();
      const held = { entered, response };
      heldCommands.set(command, [...(heldCommands.get(command) || []), held]);
      return { entered: entered.promise, resolve: response.resolve, reject: response.reject };
    },
  };
}

// Every test below parks on a `holdNext(...).entered` promise that settles ONLY
// when production actually issues the held command. `node --test` has no default
// per-test timeout and neither package.json (`test:node`) nor
// .github/workflows/pr-check.yml passes `--test-timeout`, so a regression anywhere
// in the `models:changed` -> `loadSettings` chain (e.g. dropping the
// `await loadSettings();` in refreshChangedModels, src/platform/tauri/bridge/
// settings.js:111) would turn a red test into a hung CI job that never reports.
// The explicit `{ timeout: 10000 }` on every test is what converts that hang back
// into a failure. Observed passing durations are single-digit milliseconds, so
// 10 s leaves several orders of magnitude of headroom for loaded CI runners.
//
// The models:changed refresh family runs on the tauri lane only: web/bridge.js
// ships the B form without the events models:changed listener (access-policy
// verdict strips it), so its refresh legs were removed during open sync.
for (const platform of ['tauri']) {
  for (const failure of [false, true]) {
    test(`${platform}: delayed model refresh settings ${failure ? 'error' : 'response'} preserves a newer saved sidebar preference`, { timeout: 10000 }, async () => {
      const harness = boot(platform);
      const old = harness.holdNext();
      const refresh = harness.refresh();
      const previous = await old.entered;
      assert.equal(await harness.settings.saveSettings({ sidebar: { date_grouping: false } }), true,
        'a background settings read must not block the write queue');
      assert.equal(harness.state.settings.sidebar.date_grouping, false);
      if (failure) old.reject(new Error('old transport failure'));
      else old.resolve(previous);
      await refresh;
      assert.equal(harness.state.settings.sidebar.date_grouping, false);
    });
  }

  test(`${platform}: a successful search save also invalidates the old model refresh snapshot`, { timeout: 10000 }, async () => {
    const harness = boot(platform);
    const old = harness.holdNext();
    const refresh = harness.refresh();
    const previous = await old.entered;
    assert.equal(await harness.settings.saveSearchSettings({ provider: 'metaso' }), true);
    old.resolve(previous);
    await refresh;
    assert.equal(harness.state.settings.search.provider, 'metaso');
  });

  test(`${platform}: settings reads across clusters keep the newer snapshot`, { timeout: 10000 }, async () => {
    const harness = boot(platform);
    const first = harness.holdNext();
    const refresh = harness.refresh();
    const previous = await first.entered;
    const second = harness.holdNext();
    const read = harness.read();
    await second.entered;
    second.resolve({ sidebar: { date_grouping: false } });
    await read;
    const latest = harness.state.settings;
    first.resolve(previous);
    await refresh;
    assert.equal(harness.state.settings, latest);
    assert.equal(latest.sidebar.date_grouping, false);
  });

  test(`${platform}: failed non-initial settings read keeps live settings and discards superseded reads`, { timeout: 10000 }, async () => {
    const harness = boot(platform);
    const seeded = {
      ...structuredClone(harness.state.settings),
      theme: 'aurora',
      color_scheme: 'dark',
      language: 'en',
      sidebar: { date_grouping: false },
      pet: { enabled: true, selected_pet: 'mochi' },
    };
    harness.state.settings = seeded;
    const first = harness.holdNext();
    const refresh = harness.refresh();
    await first.entered;
    const second = harness.holdNext();
    const read = harness.read();
    await second.entered;
    second.reject(new Error('current transport failure'));
    await read;
    assert.equal(harness.state.settings, seeded, 'failed background read must not replace live settings');
    assert.equal(harness.state.settings.language, 'en', 'live language must not reset to zh-Hans');
    assert.equal(harness.state.settings.theme, 'aurora');
    assert.equal(harness.state.settings.color_scheme, 'dark');
    assert.equal(harness.state.settings.sidebar.date_grouping, false);
    assert.equal(harness.state.settings.pet.enabled, true);
    assert.equal(harness.state.settings.pet.selected_pet, 'mochi');
    first.resolve({ ...seeded, language: 'ja', theme: 'genesis', color_scheme: 'system' });
    await refresh;
    assert.equal(harness.state.settings, seeded, 'the superseded older response must still be discarded');
    assert.equal(harness.state.settings.language, 'en');
  });

  test(`${platform}: cold-start initial settings failure still publishes the fallback`, { timeout: 10000 }, async () => {
    for (const uninitialized of [null, {}]) {
      const harness = boot(platform);
      harness.state.settings = uninitialized;
      harness.failNext('get_settings');
      await harness.read();
      assert.equal(harness.state.settings.theme, 'genesis');
      assert.equal(harness.state.settings.color_scheme, 'system');
      assert.equal(harness.state.settings.language, 'zh-Hans');
    }
  });

  test(`${platform}: an older settings failure cannot replace a newer successful read`, { timeout: 10000 }, async () => {
    const harness = boot(platform);
    const old = harness.holdNext();
    const refresh = harness.refresh();
    await old.entered;
    const next = harness.holdNext();
    const read = harness.read();
    await next.entered;
    next.resolve({ sidebar: { date_grouping: false } });
    await read;
    old.reject(new Error('old transport failure'));
    await refresh;
    assert.equal(harness.state.settings.sidebar.date_grouping, false);
  });

  for (const method of ['saveSettings', 'saveSearchSettings']) {
    test(`${platform}: failed ${method} retains failure semantics and does not suppress a pending read`, { timeout: 10000 }, async () => {
      const harness = boot(platform);
      const old = harness.holdNext();
      const refresh = harness.refresh();
      await old.entered;
      harness.failNext(method === 'saveSettings' ? harness.writeCommand : harness.searchCommand);
      assert.equal(await harness.settings[method]({}), false);
      old.resolve({ sidebar: { date_grouping: false } });
      await refresh;
      assert.equal(harness.state.settings.sidebar.date_grouping, false);
    });
  }

}

// Write serialization does not touch the stripped web events lane; keep both
// platform legs. The web lane reaches web_access_update_settings, whose
// WebSettingsPatch contract denies unknown fields — sidebar is desktop
// authority and the real command would reject it — so the web leg drives the
// same ordered writes through memory_enabled instead.
for (const platform of ['tauri', 'web']) {
  test(`${platform}: settings writes remain serialized while background reads run independently`, { timeout: 10000 }, async () => {
    const harness = boot(platform);
    const [firstPatch, secondPatch, finalValue] = platform === 'tauri'
      ? [{ sidebar: { date_grouping: false } }, { sidebar: { date_grouping: true } }, () => harness.state.settings.sidebar.date_grouping]
      : [{ memory_enabled: false }, { memory_enabled: true }, () => harness.state.settings.memory_enabled];
    const held = harness.holdNext(harness.writeCommand);
    const first = harness.settings.saveSettings(firstPatch);
    const response = await held.entered;
    const second = harness.settings.saveSettings(secondPatch);
    await harness.read();
    assert.equal(harness.calls.filter(({ command }) => command === harness.writeCommand).length, 1);
    held.resolve(response);
    assert.equal(await first, true);
    assert.equal(await second, true);
    assert.equal(finalValue(), true);
  });
}

test('web: saveSettings honors the WebSettingsPatch accept/deny contract', { timeout: 10000 }, async () => {
  const harness = boot('web');
  // serde deny_unknown_fields: a real web_access_update_settings rejects
  // sidebar (desktop authority outside WebSettingsPatch), so the bridge must
  // surface failure and persisted settings must stay untouched.
  assert.equal(await harness.settings.saveSettings({ sidebar: { date_grouping: false } }), false,
    'the web lane must not report success for a field the WebSettingsPatch contract denies');
  assert.equal(harness.state.settings.sidebar.date_grouping, true, 'a denied patch must not touch persisted settings');
  assert.equal(await harness.settings.saveSettings({ memory_enabled: true }), true,
    'memory_enabled is inside the WebSettingsPatch contract and must save');
  assert.equal(harness.state.settings.memory_enabled, true);
});

for (const failure of [false, true]) {
  test(`tauri: pet events protect the new partial setting from a delayed ${failure ? 'error' : 'response'}`, { timeout: 10000 }, async () => {
    const harness = boot('tauri');
    const old = harness.holdNext();
    const refresh = harness.refresh();
    const previous = await old.entered;
    const original = harness.state.settings;
    harness.listeners.get('pet:enabled_changed')({ payload: { enabled: true } });
    if (failure) old.reject(new Error('old transport failure'));
    else old.resolve(previous);
    await refresh;
    assert.equal(harness.state.settings.pet.enabled, true);
    assert.equal(harness.state.settings.pet.selected_pet, 'kept');
    assert.equal(original.pet.enabled, false, 'event publication must not mutate an older snapshot');
  });
}

test('tauri: dedicated shortcut saves protect their partial settings mirror', { timeout: 10000 }, async () => {
  const harness = boot('tauri');
  const old = harness.holdNext();
  const refresh = harness.refresh();
  const previous = await old.entered;
  const result = await harness.settings.setGlobalShortcutConfig(true, 'CommandOrControl+Shift+P');
  assert.equal(result.status, 'registered');
  old.resolve(previous);
  await refresh;
  assert.equal(harness.state.settings.global_shortcut_enabled, true);
  assert.equal(harness.state.settings.global_shortcut_accelerator, 'CommandOrControl+Shift+P');
  assert.equal(harness.state.settings.sidebar.date_grouping, true);
});
