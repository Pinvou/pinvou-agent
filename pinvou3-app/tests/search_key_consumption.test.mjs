// 行为级测试（review round-32 982 P2）：第二次搜索保存不得重放第一次已提交的
// 凭据动作。OS keyring 不可用（file fallback 生效）时，重放的 Replace 会被
// 后端按「未验证替换」整单拒绝——即便本次只改默认 provider。修复语义：
// 只消费「已提交且在途未变」的动作；新编辑仍然照发。
// 纯判定走 search-key-actions.js，接线形态用源码扫描钉住（与
// codex_picker_request_consumption 同款）。
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  committedSearchKeyIntents,
  effectiveSearchKeyAction,
  isCommittedSearchKeyIntent,
  mergeCommittedSearchKeyIntents,
} from '../src/features/settings/search-key-actions.js';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (...segments) => fs.readFileSync(path.join(root, ...segments), 'utf8');

// Host model: main.jsx's search-key states + the committed-intents ref, and
// a buildPayload mirroring buildSearchSettingsPayload's credential loop.
// Round-38 982 P2: the builder also consults the live snapshot's credential
// evidence (bs.settings.search.credentials) — a committed intent may only be
// consumed while the snapshot still agrees with what that save wrote. The
// host mirrors the backend's returned safe prefs: a committed Replace leaves
// has_secret, a committed Delete clears it.
function makeHost() {
  const SEARCH_KEY_PROVIDERS = ['bing', 'bocha', 'tavily', 'metaso'];
  const drafts = {};
  const actions = {};
  const snapshots = {};
  let committed = {};
  return {
    SEARCH_KEY_PROVIDERS,
    setIntent(provider, action, draft) {
      drafts[provider] = draft;
      actions[provider] = action;
    },
    setSnapshot(provider, evidence) {
      snapshots[provider] = evidence;
    },
    commitPayload(search) {
      committed = mergeCommittedSearchKeyIntents(committed, committedSearchKeyIntents(search.credentials));
      for (const [provider, entry] of Object.entries(search.credentials || {})) {
        if (entry && entry.credential_action === 'replace') {
          snapshots[provider] = { ...(snapshots[provider] || {}), has_secret: true };
        } else if (entry && entry.credential_action === 'delete') {
          snapshots[provider] = { has_secret: false, credential_ref: undefined };
        }
      }
    },
    committed() { return committed; },
    buildPayload() {
      const credentials = {};
      for (const provider of this.SEARCH_KEY_PROVIDERS) {
        const pendingAction = actions[provider] || 'keep_existing';
        const draft = drafts[provider] || '';
        const action = effectiveSearchKeyAction(committed[provider], pendingAction, draft, snapshots[provider]);
        if (action === 'delete' || (action === 'replace' && draft.trim())) {
          credentials[provider] = {
            ...(credentials[provider] || {}),
            api_key: action === 'replace' ? draft.trim() : '',
            credential_action: action,
          };
        }
      }
      return { provider: 'bing', credentials };
    },
  };
}

test('second save does not replay the first committed replace (round-32 982 P2)', () => {
  const host = makeHost();
  // Save 1: add Bocha with a key (file fallback lane; the save succeeds).
  host.setIntent('bocha', 'replace', 'sk-bocha-key-1');
  const first = host.buildPayload();
  assert.equal(first.credentials.bocha.credential_action, 'replace');
  assert.equal(first.credentials.bocha.api_key, 'sk-bocha-key-1');
  host.commitPayload(first);

  // Save 2: only the default provider changed — the committed intent has not
  // changed in flight, so it must NOT be replayed into the payload.
  const second = host.buildPayload();
  assert.equal(second.credentials.bocha, undefined,
    'the committed replace must collapse to keep_existing and drop out of the payload');
  assert.deepEqual(Object.keys(second.credentials), [],
    'the second payload carries no credential transaction at all');
});

test('a genuine in-flight edit is still sent (the refusal survives for it)', () => {
  const host = makeHost();
  host.setIntent('bocha', 'replace', 'sk-bocha-key-1');
  host.commitPayload(host.buildPayload());
  // The user edits the key while/in after the save: a different draft is a
  // genuine replacement and must reach the backend (which keeps its
  // unverified-replacement refusal for it).
  host.setIntent('bocha', 'replace', 'sk-bocha-key-2');
  const payload = host.buildPayload();
  assert.equal(payload.credentials.bocha.credential_action, 'replace');
  assert.equal(payload.credentials.bocha.api_key, 'sk-bocha-key-2');
});

test('committed intents are cumulative across saves', () => {
  const host = makeHost();
  host.setIntent('bocha', 'replace', 'sk-bocha-key-1');
  host.commitPayload(host.buildPayload());
  // Save 2 carries no action for bocha (consumed): the prior committed
  // intent must survive — a save 3 that replays the same intent stays
  // consumed, and only a NEW draft is sent.
  const second = host.buildPayload();
  host.commitPayload(second);
  assert.equal(host.committed().bocha.action, 'replace',
    'a save that did not re-send the action keeps the prior committed intent');
  assert.equal(host.buildPayload().credentials.bocha, undefined,
    'the third save still does not replay the consumed intent');
  host.setIntent('bocha', 'replace', 'sk-bocha-key-3');
  assert.equal(host.buildPayload().credentials.bocha.api_key, 'sk-bocha-key-3');
});

test('delete commits and re-adds follow the same consume rule', () => {
  const host = makeHost();
  host.setIntent('bocha', 'delete', '');
  const first = host.buildPayload();
  assert.equal(first.credentials.bocha.credential_action, 'delete');
  host.commitPayload(first);
  assert.equal(host.buildPayload().credentials.bocha, undefined,
    'a committed delete is not replayed');
  // Re-adding with a key: a different action + draft is a genuine change.
  host.setIntent('bocha', 'replace', 'sk-readded');
  const payload = host.buildPayload();
  assert.equal(payload.credentials.bocha.credential_action, 'replace');
});

test('pure predicates: exact intent match only, trimmed draft comparison', () => {
  const committed = { action: 'replace', draft: 'sk-key' };
  const secretSnapshot = { has_secret: true };
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', 'sk-key', secretSnapshot), true);
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', '  sk-key  ', secretSnapshot), true,
    'the draft compares trimmed, mirroring the payload text');
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', 'sk-other', secretSnapshot), false);
  assert.equal(isCommittedSearchKeyIntent(committed, 'delete', 'sk-key', secretSnapshot), false);
  assert.equal(isCommittedSearchKeyIntent(undefined, 'replace', 'sk-key', secretSnapshot), false);
  assert.equal(effectiveSearchKeyAction(undefined, '', '', secretSnapshot), 'keep_existing',
    'an absent pending action stays keep_existing');
  assert.deepEqual(committedSearchKeyIntents({
    bocha: { credential_action: 'replace', api_key: ' sk-key ' },
    bing: { credential_action: 'keep_existing', api_key: '' },
    tavily: { credential_ref: 'ref' },
  }), {
    bocha: { action: 'replace', draft: 'sk-key' },
  }, 'only the non-keep actions commit, with the trimmed payload text');
});

// Wiring pins: main.jsx must consult the helper inside the payload builder
// and record the committed intents ONLY after a successful save. Round-38
// 982 P2: payload construction must serialize through the pending-save gate,
// and the consumption check must see the snapshot credential evidence.
test('main.jsx wiring: builder consumes committed intents, both save handlers commit on success and serialize', () => {
  const main = read('src', 'app', 'main.jsx');
  assert.ok(
    main.includes("from '../features/settings/search-key-actions.js'"),
    'main.jsx must import the search key action helpers',
  );
  assert.ok(
    main.includes('searchCommittedKeyIntentsRef = useRef({})'),
    'the committed-intent map lives in a ref (fresh reads at build time, no stale closure)',
  );
  assert.ok(
    main.includes('searchSaveGateRef = useRef('),
    'the pending-save gate lives in a ref (round-38 982 P2: payload construction serializes through the successful commit)',
  );
  const builderAt = main.indexOf('function buildSearchSettingsPayload()');
  assert.ok(builderAt > 0, 'the payload builder exists');
  const builderBody = main.slice(builderAt, main.indexOf('scheduledRunLabel', builderAt));
  assert.ok(
    builderBody.includes('effectiveSearchKeyAction('),
    'the builder must collapse committed-and-unchanged intents to keep_existing',
  );
  assert.ok(
    builderBody.includes('baseSearch.credentials[provider]'),
    'the builder must pass the snapshot credential evidence into the consumption check (round-38 982 P2)',
  );
  const gateAt = main.indexOf('async function runSerializedSearchSave(');
  assert.ok(gateAt > 0, 'the serialization helper exists');
  const gateBody = main.slice(gateAt, main.indexOf('async function handleConfirmSearchConfig()'));
  assert.ok(
    gateBody.includes('await previous'),
    'the gate must await the pending save before running the next',
  );
  for (const handler of ['async function handleConfirmSearchConfig()', 'async function handleSaveSearchConfig()']) {
    const at = main.indexOf(handler);
    assert.ok(at > 0, `${handler} exists`);
    const body = main.slice(at, at + 1600);
    assert.ok(
      body.includes('runSerializedSearchSave('),
      `${handler} must serialize its payload construction through the pending-save gate`,
    );
    const failAt = body.indexOf('saved === false');
    const commitAt = body.indexOf('mergeCommittedSearchKeyIntents(');
    assert.ok(failAt > 0 && commitAt > failAt,
      `${handler} must record the committed intents only AFTER the saved === false guard`);
  }
});

// ── Round-38 982 P2: the evidence gate ─────────────────────────────────
// The committed-intent map describes DISK, not just the last save: the
// desktop CLI can clear the stored credential while an open session still
// holds the committed intent from its own earlier save. Re-entering the
// same key is then an EXPLICIT re-entry — the edit must be sent, not
// collapsed into keep_existing.
test('a committed intent is consumed only while the snapshot evidence still agrees', () => {
  const committed = { action: 'replace', draft: 'sk-A' };
  assert.equal(
    effectiveSearchKeyAction(committed, 'replace', 'sk-A', { has_secret: true }),
    'keep_existing',
    'retained round-32 case: the evidence still agrees, the replay collapses',
  );
  assert.equal(
    effectiveSearchKeyAction(committed, 'replace', 'sk-A', { has_secret: true, credential_ref: 'ref' }),
    'keep_existing',
  );
  assert.equal(
    effectiveSearchKeyAction(committed, 'replace', 'sk-A', { credential_ref: 'ref' }),
    'keep_existing',
    'a stored pointer alone is credential evidence too (file fallback)',
  );
  assert.equal(
    effectiveSearchKeyAction(committed, 'replace', 'sk-A', { has_secret: false }),
    'replace',
    'the CLI cleared the credential: the explicit re-entry must be sent',
  );
  assert.equal(
    effectiveSearchKeyAction(committed, 'replace', 'sk-A', undefined),
    'replace',
    'no snapshot evidence at all: never collapse',
  );
  const committedDelete = { action: 'delete', draft: '' };
  assert.equal(
    effectiveSearchKeyAction(committedDelete, 'delete', '', { has_secret: false }),
    'keep_existing',
    'a committed delete whose evidence still shows no secret collapses',
  );
  assert.equal(
    effectiveSearchKeyAction(committedDelete, 'delete', '', { has_secret: true }),
    'delete',
    'a secret reappeared after the committed delete: the delete must be re-sent',
  );
});

// ── Round-38 982 P2: overlapping submissions ───────────────────────────
// Reviewer scenario: save A; submit B and, while that save is pending,
// explicitly edit back to A and save. The second payload used to be built
// against the PRE-B committed map, so the A re-entry collapsed to
// keep_existing, the bridge queued that already-built payload, and after B
// committed the stored key stayed B — both saves succeeded while the final
// setting differed from what the user submitted. Payload construction now
// serializes through the successful commit. The duplicate-submit window
// (Later then Restart Now, both orderings) rides the same gate: the second
// Replace no longer replays into the file-fallback unverified-replacement
// refusal after the first save landed.

// Extract the shipped serialization helper + both save handlers verbatim
// and run them against an ordering host (same convention as the
// loadFeature/extractFunctionBlock harnesses in settings_race.test.mjs).
function extractMainSearchSaveBlock() {
  const main = read('src', 'app', 'main.jsx');
  const confirmAt = main.indexOf('async function handleConfirmSearchConfig()');
  const saveAt = main.indexOf('async function handleSaveSearchConfig()');
  const endAt = main.indexOf('function handleSetLanguage(', saveAt);
  assert.ok(confirmAt > 0 && saveAt > confirmAt && endAt > saveAt,
    'the search save handlers must stay extractable');
  const helperAt = main.indexOf('async function runSerializedSearchSave(');
  const startAt = helperAt > 0 ? helperAt : confirmAt;
  return main.slice(startAt, endAt);
}

function makeOrderingHost() {
  const drafts = {};
  const actions = {};
  const snapshots = {};
  let committed = {};
  const committedRef = { current: committed };
  const calls = [];
  const order = [];
  const deferreds = [];
  let buildCount = 0;
  // Mirrors the backend's commit effects: the returned safe prefs refresh the
  // snapshot evidence, and a successful save merges the committed intents.
  const applyCommit = (search) => {
    committed = mergeCommittedSearchKeyIntents(committed, committedSearchKeyIntents(search.credentials));
    committedRef.current = committed;
    for (const [provider, entry] of Object.entries(search.credentials || {})) {
      if (entry && entry.credential_action === 'replace') {
        snapshots[provider] = { ...(snapshots[provider] || {}), has_secret: true };
      } else if (entry && entry.credential_action === 'delete') {
        snapshots[provider] = { has_secret: false, credential_ref: undefined };
      }
    }
  };
  const deferredSave = (name) => async (search) => {
    const d = {};
    d.promise = new Promise((resolve) => { d.resolve = resolve; });
    deferreds.push(d);
    calls.push({ name, payload: search, deferred: d });
    order.push(`call-${calls.length}:${name}`);
    const outcome = await d.promise;
    order.push(`resolve-${calls.length}`);
    if (outcome === true) applyCommit(search);
    return outcome;
  };
  return {
    committedRef,
    calls,
    order,
    deferreds,
    toasts: [],
    setIntent(provider, action, draft) {
      drafts[provider] = draft;
      actions[provider] = action;
    },
    buildPayload() {
      buildCount += 1;
      order.push(`build-${buildCount}`);
      const credentials = {};
      for (const provider of ['bocha']) {
        const pendingAction = actions[provider] || 'keep_existing';
        const draft = drafts[provider] || '';
        const action = effectiveSearchKeyAction(committed[provider], pendingAction, draft, snapshots[provider]);
        if (action === 'delete' || (action === 'replace' && draft.trim())) {
          credentials[provider] = {
            api_key: action === 'replace' ? draft.trim() : '',
            credential_action: action,
          };
        }
      }
      return { provider: 'bing', credentials };
    },
    bridge: {
      available: true,
      settings: {
        saveSearchSettings: deferredSave('saveSearchSettings'),
        saveSearchSettingsAndRestart: deferredSave('saveSearchSettingsAndRestart'),
      },
    },
  };
}

function loadSearchSaveFns(host, gateRef) {
  const block = extractMainSearchSaveBlock();
  const factory = new Function(
    'bridge', 'isWeb', 'buildSearchSettingsPayload', 'searchCommittedKeyIntentsRef', 'searchSaveGateRef',
    'committedSearchKeyIntents', 'mergeCommittedSearchKeyIntents', 'setSettingsToast', 't',
    `${block}\nreturn { handleConfirmSearchConfig, handleSaveSearchConfig };`,
  );
  return factory(
    host.bridge,
    false, // desktop host: the confirm handler rides saveSearchSettingsAndRestart
    () => host.buildPayload(),
    host.committedRef,
    gateRef,
    committedSearchKeyIntents,
    mergeCommittedSearchKeyIntents,
    (message) => host.toasts.push(message),
    { uiMainApp: { searchSaveFailed: 'search-save-failed' } },
  );
}

async function startBaselineSaveA(fns, host) {
  host.setIntent('bocha', 'replace', 'sk-A');
  const baseline = fns.handleSaveSearchConfig();
  host.deferreds[0].resolve(true);
  await baseline;
  assert.equal(host.calls[0].payload.credentials.bocha.api_key, 'sk-A');
  assert.deepEqual(host.committedRef.current.bocha, { action: 'replace', draft: 'sk-A' });
}

test('a re-entry edited in while a save is pending is built only after that save commits (Later → Restart Now)', async () => {
  const host = makeOrderingHost();
  const fns = loadSearchSaveFns(host, { current: null });
  await startBaselineSaveA(fns, host);

  // Submission 1 (Restart Now): the user submits B; the dialog closes
  // immediately and the save is pending. The first microtask lets the
  // submission acquire the gate and build its payload — a real second click
  // is a separate event that can only land after that.
  host.setIntent('bocha', 'replace', 'sk-B');
  const restart = fns.handleConfirmSearchConfig();
  await Promise.resolve();
  // Submission 2 (while pending): the user explicitly edits BACK to A and
  // saves through the Later path before the restart save commits.
  host.setIntent('bocha', 'replace', 'sk-A');
  const later = fns.handleSaveSearchConfig();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 2,
    'while the first save is pending only the baseline and submission 1 exist — submission 2 may not race it');
  // The first save commits; only now may the second payload be built.
  host.deferreds[1].resolve(true);
  await restart;
  assert.equal(host.calls.length, 3, 'the second submission sends only after the first commit');
  assert.equal(host.calls[2].payload.credentials.bocha.credential_action, 'replace',
    'the A re-entry is a genuine replace against the committed B');
  assert.equal(host.calls[2].payload.credentials.bocha.api_key, 'sk-A');
  assert.ok(host.order.indexOf('build-3') > host.order.indexOf('resolve-2'),
    'the re-entry payload is built strictly after the B save resolved');
  assert.equal(host.calls[1].name, 'saveSearchSettingsAndRestart',
    'Restart Now rides the restart command');
  // Both saves succeed; the final stored value is what the user submitted LAST.
  host.deferreds[2].resolve(true);
  await later;
  assert.deepEqual(host.committedRef.current.bocha, { action: 'replace', draft: 'sk-A' });
  assert.equal(host.toasts.length, 0, 'neither save may surface a failure toast');
});

test('a newer edit submitted behind a pending restart save still lands (Restart Now → Later)', async () => {
  const host = makeOrderingHost();
  const fns = loadSearchSaveFns(host, { current: null });
  await startBaselineSaveA(fns, host);

  host.setIntent('bocha', 'replace', 'sk-B');
  const restart = fns.handleConfirmSearchConfig();
  await Promise.resolve(); // submission 1 builds (separate real-world click event)
  host.setIntent('bocha', 'replace', 'sk-C');
  const later = fns.handleSaveSearchConfig();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 2,
    'the overlapping orderings serialize the same way: submission 2 waits behind the pending one');
  host.deferreds[1].resolve(true);
  await restart;
  assert.equal(host.calls[2].payload.credentials.bocha.api_key, 'sk-C',
    'the newest edit must be sent, not collapsed against the stale committed map');
  host.deferreds[2].resolve(true);
  await later;
  assert.deepEqual(host.committedRef.current.bocha, { action: 'replace', draft: 'sk-C' });
});

test('Later then Restart Now with an unchanged draft: the second submission collapses instead of replaying the Replace', async () => {
  const host = makeOrderingHost();
  const fns = loadSearchSaveFns(host, { current: null });
  await startBaselineSaveA(fns, host);

  // Save B pending (Later), then Restart Now clicked before it commits —
  // same draft, no edit in between.
  host.setIntent('bocha', 'replace', 'sk-B');
  const later = fns.handleSaveSearchConfig();
  await Promise.resolve(); // submission 1 builds (separate real-world click event)
  const restart = fns.handleConfirmSearchConfig();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 2, 'no second submission may race the pending one');
  host.deferreds[1].resolve(true);
  await later;
  assert.equal(host.calls.length, 3);
  assert.equal(host.calls[2].name, 'saveSearchSettingsAndRestart',
    'Restart Now still saves (the collapsed payload) and restarts');
  assert.equal(host.calls[2].payload.credentials.bocha, undefined,
    'the second Replace must collapse once the first commit landed — under the file fallback a replayed Replace is refused as an unverified replacement and the restart never runs');
  host.deferreds[2].resolve(true);
  await restart;
  assert.equal(host.toasts.length, 0);
});

test('a failed pending save neither consumes intents nor blocks the next submission', async () => {
  const host = makeOrderingHost();
  const fns = loadSearchSaveFns(host, { current: null });
  await startBaselineSaveA(fns, host);

  host.setIntent('bocha', 'replace', 'sk-B');
  const later = fns.handleSaveSearchConfig();
  await Promise.resolve(); // submission 1 builds (separate real-world click event)
  host.setIntent('bocha', 'replace', 'sk-B2');
  const restart = fns.handleConfirmSearchConfig();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 2, 'the second submission waits behind the pending one');
  host.deferreds[1].resolve(false); // the pending save FAILS
  await later;
  assert.deepEqual(host.toasts, ['search-save-failed'], 'the failure surfaces');
  assert.deepEqual(host.committedRef.current.bocha, { action: 'replace', draft: 'sk-A' },
    'a failed save commits nothing new — the baseline intent is retained');
  assert.equal(host.calls.length, 3,
    'the gate releases on failure too: the next submission proceeds');
  assert.equal(host.calls[2].name, 'saveSearchSettingsAndRestart');
  assert.equal(host.calls[2].payload.credentials.bocha.api_key, 'sk-B2',
    'the next submission still sends its edit (not a replay of the failed one)');
  host.deferreds[2].resolve(true);
  await restart;
});

test('the shipped builder consults snapshot evidence: the CLI-clear re-entry is sent, the retained replay still collapses', () => {
  const main = read('src', 'app', 'main.jsx');
  const start = main.indexOf('function buildSearchSettingsPayload()');
  const endCandidate = main.indexOf('scheduledRunLabel', start);
  const end = main.lastIndexOf('}', endCandidate);
  assert.ok(start > 0 && end > start, 'the shipped payload builder must stay extractable');
  const block = main.slice(start, end + 1);
  const committed = { bocha: { action: 'replace', draft: 'sk-A' } };
  const build = (snapshot) => {
    const factory = new Function(
      'bs', 'SEARCH_KEY_PROVIDERS', 'searchProviderKeyAction', 'searchKeyDrafts', 'searchKeyActions',
      'searchCommittedKeyIntentsRef', 'effectiveSearchKeyAction', 'searchProvider', 'enabledSearchProviders',
      `${block}\nreturn buildSearchSettingsPayload();`,
    );
    return factory(
      { settings: { search: { credentials: { bocha: snapshot } } } },
      ['bocha'],
      (provider) => (provider === 'bocha' ? 'replace' : 'keep_existing'),
      { bocha: 'sk-A' },
      { bocha: 'replace' },
      { current: committed },
      effectiveSearchKeyAction,
      'bing',
      [],
    );
  };
  const cleared = build({ has_secret: false });
  assert.equal(cleared.credentials.bocha.credential_action, 'replace',
    'the snapshot says the credential is gone (CLI clear in an open session): the explicit re-entry of A must be sent');
  const retained = build({ has_secret: true });
  assert.equal(retained.credentials.bocha && retained.credentials.bocha.credential_action, undefined,
    'retained case: the unchanged committed replay still collapses to keep_existing — the payload keeps only the passthrough snapshot entry, no credential transaction (round-32 semantics kept)');
});
