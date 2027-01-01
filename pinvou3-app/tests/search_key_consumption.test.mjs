// Behavioral tests (review round-32/38/43, #982 P2): search credential
// actions must be neither wrongly replayed nor wrongly swallowed.
//
// round-32: a second search save must not replay the first save's committed
// credential action (when the OS keyring is unavailable, the replayed
// Replace is rejected wholesale by the backend as an unverified
// replacement).
// round-38: overlapping submissions must serialize through the successful
// commit; payload building must be checked against the post-commit state.
// round-43 (this round): user edits are ledgered per provider. A save that
// commits successfully consumes only "the one edit this payload actually
// carried":
//   - an old draft that was not edited again never enters the payload
//     again — an unrelated save (for example changing only the default
//     provider) must not write the CLI-cleared old Replace back, and must
//     not let a stale Delete remove a value newly configured externally;
//   - an explicit re-entry is "a new edit" and must be sent as-is — the
//     committed-intent mapping cannot distinguish "the disk still holds the
//     value this session wrote" from "the disk was rewritten by the CLI to
//     something else" (the snapshot evidence only has has_secret /
//     credential_ref, which is value-insensitive; the file fallback stores
//     only a pointer);
//   - a queued submission (Later, then Restart Now) must re-read the
//     current state at execution time (latest-ref) and must not rebuild the
//     payload from the stale render snapshot captured in its closure — in
//     the first-addition scenario the old empty snapshot would replay the
//     committed Replace as a second write; under the file fallback that
//     replay is rejected by the backend, and the restart would never run.
// Pure decisions live in search-key-actions.js; wiring shape is pinned by
// source scans, and behavior is driven by verbatim-extracted main.jsx code
// blocks (the same harness as settings_race.test.mjs).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  committedSearchKeyIntents,
  effectiveSearchKeyAction,
  mergeCommittedSearchKeyIntents,
} from '../src/features/settings/search-key-actions.js';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (...segments) => fs.readFileSync(path.join(root, ...segments), 'utf8');

// ── Pure predicates ──────────────────────────────────────────────────────

test('effectiveSearchKeyAction: the per-provider edit ledger decides', () => {
  assert.equal(effectiveSearchKeyAction('replace', true), 'replace',
    'an unconsumed user edit is sent verbatim');
  assert.equal(effectiveSearchKeyAction('delete', true), 'delete',
    'an unconsumed delete edit is sent verbatim');
  assert.equal(effectiveSearchKeyAction('keep_existing', true), 'keep_existing');
  assert.equal(effectiveSearchKeyAction('', true), 'keep_existing',
    'an absent pending action stays keep_existing');
  assert.equal(effectiveSearchKeyAction('replace', false), 'keep_existing',
    'an untouched draft is never a pending change: no unconsumed edit, no credential transaction');
  assert.equal(effectiveSearchKeyAction('delete', false), 'keep_existing',
    'a stale delete without a new edit collapses');
  assert.equal(effectiveSearchKeyAction('replace'), 'keep_existing',
    'an absent ledger entry collapses');
});

test('committed intents record only the non-keep actions, with the trimmed payload text', () => {
  assert.deepEqual(committedSearchKeyIntents({
    bocha: { credential_action: 'replace', api_key: ' sk-key ' },
    bing: { credential_action: 'keep_existing', api_key: '' },
    tavily: { credential_ref: 'ref' },
  }), {
    bocha: { action: 'replace', draft: 'sk-key' },
  }, 'only the non-keep actions commit, with the trimmed payload text');
  assert.deepEqual(mergeCommittedSearchKeyIntents({ a: 1 }, { b: 2 }), { a: 1, b: 2 },
    'merges are cumulative: an entry a save did not re-send still describes disk');
});

// ── Host-level wiring semantics (mirror of main.jsx) ─────────────────────
// The host mirrors the shipped wiring: drafts/actions state, the per-provider
// edit ledger ref, the committed-intent ref, and a buildPayload mirroring
// buildSearchSettingsPayload's credential loop. The shipped-code extraction
// tests below are the born-red proof; these document the host contract.
function makeHost() {
  const SEARCH_KEY_PROVIDERS = ['bing', 'bocha', 'tavily', 'metaso'];
  const drafts = {};
  const actions = {};
  const snapshots = {};
  const editsRef = { current: {} };
  const submittedRef = { current: {} };
  let editSeq = 0;
  let committed = {};
  return {
    SEARCH_KEY_PROVIDERS,
    editsRef,
    submittedRef,
    // A user edit (keystroke, modal save, provider delete): the ledger marks
    // the provider unconsumed with a fresh edit sequence number.
    edit(provider, action, draft) {
      drafts[provider] = draft;
      actions[provider] = action;
      editSeq += 1;
      editsRef.current = { ...editsRef.current, [provider]: editSeq };
    },
    // An external CLI change only refreshes the snapshot evidence — no UI
    // edit happens.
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
      // The save consumed exactly the edit instances its payload carried.
      const remaining = { ...editsRef.current };
      Object.keys(submittedRef.current).forEach((provider) => {
        if (remaining[provider] === submittedRef.current[provider]) delete remaining[provider];
      });
      editsRef.current = remaining;
    },
    committed() { return committed; },
    buildPayload() {
      const credentials = {};
      const submittedEdits = {};
      for (const provider of this.SEARCH_KEY_PROVIDERS) {
        const draft = drafts[provider] || '';
        const action = effectiveSearchKeyAction(actions[provider] || 'keep_existing', !!editsRef.current[provider]);
        if (action === 'delete' || (action === 'replace' && draft.trim())) {
          credentials[provider] = {
            ...(credentials[provider] || {}),
            api_key: action === 'replace' ? draft.trim() : '',
            credential_action: action,
          };
          submittedEdits[provider] = editsRef.current[provider];
        }
      }
      submittedRef.current = submittedEdits;
      return { provider: 'bing', credentials };
    },
  };
}

test('an unrelated save does not replay the committed replace after a CLI clear (round-43 982 P2)', () => {
  const host = makeHost();
  // Save 1: add Bocha with a key; the save succeeds and consumes the edit.
  host.edit('bocha', 'replace', 'sk-bocha-key-1');
  const first = host.buildPayload();
  assert.equal(first.credentials.bocha.credential_action, 'replace');
  host.commitPayload(first);

  // The CLI clears the provider and the settings snapshot refreshes; the
  // user changes only the default provider and saves again.
  host.setSnapshot('bocha', { has_secret: false });
  const second = host.buildPayload();
  assert.equal(second.credentials.bocha === undefined || second.credentials.bocha.credential_action === undefined,
    true, 'the untouched stale draft must not be written back — the CLI-cleared state stays');
});

test('an explicit re-entry after an external rewrite is sent, not collapsed (round-43 982 P2)', () => {
  const host = makeHost();
  host.edit('bocha', 'replace', 'sk-A');
  host.commitPayload(host.buildPayload());
  // The CLI rewrites the stored key (A→B); the snapshot evidence cannot tell
  // the rewrite from a retained value (has_secret stays true). The user
  // explicitly re-enters A after the refresh.
  host.setSnapshot('bocha', { has_secret: true, credential_ref: { service: 'pinvou', account: 'bocha' } });
  host.edit('bocha', 'replace', 'sk-A');
  const payload = host.buildPayload();
  assert.equal(payload.credentials.bocha.credential_action, 'replace',
    'a new user edit is a genuine replacement — the backend stays the referee');
  assert.equal(payload.credentials.bocha.api_key, 'sk-A');
});

test('a stale delete does not remove a newly configured value (round-43 982 P2)', () => {
  const host = makeHost();
  host.edit('bocha', 'delete', '');
  host.commitPayload(host.buildPayload());
  // The CLI configures a NEW value afterwards; the user saves for an
  // unrelated reason.
  host.setSnapshot('bocha', { has_secret: true, credential_ref: { service: 'pinvou', account: 'bocha' } });
  const payload = host.buildPayload();
  assert.equal(payload.credentials.bocha === undefined || payload.credentials.bocha.credential_action === undefined,
    true, 'the consumed delete must not be re-run over the externally configured value');
});

test('round-32 semantics kept: the untouched committed replace never replays, a new edit is sent', () => {
  const host = makeHost();
  host.edit('bocha', 'replace', 'sk-bocha-key-1');
  host.commitPayload(host.buildPayload());
  const second = host.buildPayload();
  host.commitPayload(second);
  assert.equal(host.committed().bocha.action, 'replace',
    'a save that did not re-send the action keeps the prior committed intent');
  assert.equal(second.credentials.bocha === undefined || second.credentials.bocha.credential_action === undefined,
    true, 'the second save does not replay the consumed intent');
  host.edit('bocha', 'replace', 'sk-bocha-key-3');
  assert.equal(host.buildPayload().credentials.bocha.api_key, 'sk-bocha-key-3');
});

test('delete commits and re-adds follow the same ledger rule', () => {
  const host = makeHost();
  host.edit('bocha', 'delete', '');
  const first = host.buildPayload();
  assert.equal(first.credentials.bocha.credential_action, 'delete');
  host.commitPayload(first);
  assert.equal(host.buildPayload().credentials.bocha, undefined,
    'a committed delete is not replayed');
  // Re-adding with a key: a new edit is a genuine change.
  host.edit('bocha', 'replace', 'sk-readded');
  const payload = host.buildPayload();
  assert.equal(payload.credentials.bocha.credential_action, 'replace');
});

// ── Wiring pins ──────────────────────────────────────────────────────────
// main.jsx must run the payload builder on latest-ref reads (a submission
// queued behind a pending save executes after newer renders happened), keep
// the per-provider edit ledger, record the edits each payload carries, and
// consume exactly those on a successful save.
test('main.jsx wiring: ledger refs, execution-time reads, and per-save consumption', () => {
  const main = read('src', 'app', 'main.jsx');
  assert.ok(
    main.includes("from '../features/settings/search-key-actions.js'"),
    'main.jsx must import the search key action helpers',
  );
  assert.ok(
    main.includes('searchCommittedKeyIntentsRef = useRef({})'),
    'the committed-intent map lives in a ref',
  );
  assert.ok(
    main.includes('searchKeyEditsRef = useRef({})'),
    'the per-provider edit ledger lives in a ref (round-43 982 P2)',
  );
  assert.ok(
    main.includes('searchSubmittedEditsRef = useRef({})'),
    'the submitted-edits record lives in a ref (round-43 982 P2)',
  );
  assert.ok(
    main.includes('searchSaveGateRef = useRef('),
    'the pending-save gate lives in a ref (round-38 982 P2)',
  );
  // Latest-ref mirrors: the builder must read CURRENT state at execution
  // time, not the render snapshot its closure captured.
  for (const mirror of [
    'searchKeyDraftsRef.current = searchKeyDrafts',
    'searchKeyActionsRef.current = searchKeyActions',
    'searchProviderRef.current = searchProvider',
    'enabledSearchProvidersRef.current = enabledSearchProviders',
  ]) {
    assert.ok(main.includes(mirror), `missing latest-ref mirror: ${mirror}`);
  }
  // The ledger is marked on genuine user edits only.
  const keyEditAt = main.indexOf('function handleSetSearchApiKey(');
  assert.ok(keyEditAt > 0, 'handleSetSearchApiKey exists');
  const keyEditBody = main.slice(keyEditAt, main.indexOf('\n      }', keyEditAt) + 1);
  assert.ok(keyEditBody.includes('markSearchKeyEdit('),
    'typing a key marks the provider edit unconsumed');
  const deleteAt = main.indexOf('function handleDeleteSearchProvider(');
  assert.ok(deleteAt > 0, 'handleDeleteSearchProvider exists');
  const deleteBody = main.slice(deleteAt, main.indexOf('\n      }', deleteAt) + 1);
  assert.ok(deleteBody.includes('markSearchKeyEdit('),
    'deleting a provider marks the provider edit unconsumed');
  const initAt = main.indexOf('const initSearchConfigFromSettings = (settings) => {');
  assert.ok(initAt > 0, 'initSearchConfigFromSettings exists');
  const initBody = main.slice(initAt, main.indexOf('const initUiPrefsFromSettings', initAt));
  assert.ok(initBody.includes('searchKeyEditsRef'),
    'the one-shot init resets the ledger and seeds only the legacy migration edit');

  const builderAt = main.indexOf('function buildSearchSettingsPayload()');
  assert.ok(builderAt > 0, 'the payload builder exists');
  const builderBody = main.slice(builderAt, main.indexOf('scheduledRunLabel', builderAt));
  assert.ok(
    builderBody.includes('effectiveSearchKeyAction('),
    'the builder must consult the ledger-backed helper',
  );
  assert.ok(
    builderBody.includes('searchKeyEditsRef.current['),
    'the builder must consult the per-provider edit ledger (round-43 982 P2)',
  );
  assert.ok(
    builderBody.includes('searchSubmittedEditsRef.current = submittedEdits'),
    'the builder must record the edits its payload carries (round-43 982 P2)',
  );
  assert.ok(
    builderBody.includes('bsRef.current'),
    'the builder must read the live snapshot at execution time, not the closure capture (round-43 982 P2)',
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
    const body = main.slice(at, at + 1800);
    assert.ok(
      body.includes('runSerializedSearchSave('),
      `${handler} must serialize its payload construction through the pending-save gate`,
    );
    const failAt = body.indexOf('saved === false');
    const consumeAt = body.indexOf('consumeSubmittedSearchKeyEdits()');
    const commitAt = body.indexOf('mergeCommittedSearchKeyIntents(');
    assert.ok(failAt > 0 && consumeAt > failAt,
      `${handler} must consume the submitted edits only AFTER the saved === false guard`);
    assert.ok(failAt > 0 && commitAt > failAt,
      `${handler} must record the committed intents only AFTER the saved === false guard`);
  }
});

// ── Shipped-builder scenarios (round-43 982 P2) ──────────────────────────
// Extract the shipped builder verbatim and drive the reviewer's scenarios.
// Each "render" freezes the snapshot/draft/action bindings its closure sees,
// exactly like a React render; the refs are shared across renders. The
// shipped builder's contract decides which bindings it actually reads.

function extractShippedSearchBuilderBlock() {
  const main = read('src', 'app', 'main.jsx');
  const start = main.indexOf('function searchProviderKeyAction(');
  const endCandidate = main.indexOf('scheduledRunLabel', start);
  const end = main.lastIndexOf('}', endCandidate);
  assert.ok(start > 0 && end > start, 'the shipped payload builder must stay extractable');
  return main.slice(start, end + 1);
}

function makeShippedBuilderRunner() {
  const committedRef = { current: {} };
  const editsRef = { current: {} };
  const submittedRef = { current: {} };
  const bsRef = { current: null };
  const draftsRef = { current: {} };
  const actionsRef = { current: {} };
  const providerRef = { current: 'bing' };
  const enabledRef = { current: [] };
  return {
    committedRef, editsRef, submittedRef, bsRef, draftsRef, actionsRef, providerRef, enabledRef,
    // Freeze one render's bindings and return that render's builder. A
    // render also updates the latest-ref mirrors (a React render keeps them
    // pointing at the latest committed state), so the FIXED builder — which
    // reads the refs at execution time — sees this render's state, while the
    // frozen bindings stay in place to catch closure staleness.
    render({ bs, drafts, actions, searchProvider = 'bing', enabledSearchProviders = [] }) {
      bsRef.current = bs;
      draftsRef.current = drafts;
      actionsRef.current = actions;
      providerRef.current = searchProvider;
      enabledRef.current = enabledSearchProviders;
      const block = extractShippedSearchBuilderBlock();
      const factory = new Function(
        'bs', 'SEARCH_KEY_PROVIDERS', 'searchProviderKeyAction', 'searchKeyDrafts', 'searchKeyActions',
        'searchCommittedKeyIntentsRef', 'effectiveSearchKeyAction', 'searchProvider', 'enabledSearchProviders',
        'bsRef', 'searchKeyDraftsRef', 'searchKeyActionsRef', 'searchProviderRef', 'enabledSearchProvidersRef',
        'searchKeyEditsRef', 'searchSubmittedEditsRef',
        `${block}\nreturn buildSearchSettingsPayload;`,
      );
      return factory(
        bs, ['bocha'], null, drafts, actions,
        committedRef, effectiveSearchKeyAction, searchProvider, enabledSearchProviders,
        bsRef, draftsRef, actionsRef, providerRef, enabledRef, editsRef, submittedRef,
      );
    },
  };
}

test('shipped builder: an untouched stale draft is not re-sent after an external CLI clear', () => {
  const runner = makeShippedBuilderRunner();
  // Save 1 committed a Replace of sk-A and consumed the edit; then the CLI
  // cleared the provider and the snapshot refreshed to empty. The user now
  // changes only the default provider and saves.
  runner.committedRef.current = { bocha: { action: 'replace', draft: 'sk-A' } };
  runner.editsRef.current = {};
  const refreshed = { settings: { search: { credentials: {} } } };
  runner.bsRef.current = refreshed;
  const build = runner.render({
    bs: { settings: { search: { credentials: {} } } },
    drafts: { bocha: 'sk-A' },
    actions: { bocha: 'replace' },
  });
  const payload = build();
  assert.equal(payload.credentials.bocha && payload.credentials.bocha.credential_action, undefined,
    'the old Replace draft survived its own successful save; an unrelated save must not write it back over the CLI-cleared state');
  assert.deepEqual(runner.submittedRef.current, {},
    'no edit was submitted, so nothing may be consumed on success');
});

test('shipped builder: an explicit re-entry after an external rewrite is sent, not collapsed', () => {
  const runner = makeShippedBuilderRunner();
  // Save 1 committed Replace sk-A; the CLI rewrote the stored key (A→B); the
  // refresh shows only value-blind evidence (has_secret/credential_ref). The
  // user explicitly re-enters A — a NEW edit.
  runner.committedRef.current = { bocha: { action: 'replace', draft: 'sk-A' } };
  const refreshed = { settings: { search: { credentials: { bocha: { has_secret: true, credential_ref: { service: 'pinvou', account: 'bocha' } } } } } };
  runner.bsRef.current = refreshed;
  runner.editsRef.current = { bocha: true };
  const build = runner.render({
    bs: refreshed,
    drafts: { bocha: 'sk-A' },
    actions: { bocha: 'replace' },
  });
  const payload = build();
  assert.equal(payload.credentials.bocha.credential_action, 'replace',
    'the re-entry is a genuine pending edit: both values count as present only in the old collapse logic — it must be sent');
  assert.equal(payload.credentials.bocha.api_key, 'sk-A');
  assert.deepEqual(runner.submittedRef.current, { bocha: true },
    'the re-entry is the submitted edit');
});

test('shipped builder: a stale delete does not remove a newly configured value', () => {
  const runner = makeShippedBuilderRunner();
  // A committed Delete was consumed; the CLI configured a NEW value
  // afterwards; the user saves for an unrelated reason.
  runner.committedRef.current = { bocha: { action: 'delete', draft: '' } };
  runner.editsRef.current = {};
  const refreshed = { settings: { search: { credentials: { bocha: { has_secret: true, credential_ref: { service: 'pinvou', account: 'bocha' } } } } } };
  runner.bsRef.current = refreshed;
  const build = runner.render({
    bs: refreshed,
    drafts: { bocha: '' },
    actions: { bocha: 'delete' },
  });
  const payload = build();
  assert.equal(payload.credentials.bocha && payload.credentials.bocha.credential_action, undefined,
    'the consumed delete must not be re-run over the externally configured value');
});

test('shipped builder: retained round-32 case — an untouched committed replay still drops', () => {
  const runner = makeShippedBuilderRunner();
  runner.committedRef.current = { bocha: { action: 'replace', draft: 'sk-A' } };
  runner.editsRef.current = {};
  const refreshed = { settings: { search: { credentials: { bocha: { has_secret: true } } } } };
  runner.bsRef.current = refreshed;
  const build = runner.render({
    bs: refreshed,
    drafts: { bocha: 'sk-A' },
    actions: { bocha: 'replace' },
  });
  const payload = build();
  assert.equal(payload.credentials.bocha && payload.credentials.bocha.credential_action, undefined,
    'the ledger keeps the round-32 semantics: no unconsumed edit, no replayed credential transaction');
});

// ── Overlapping submissions (round-38, ledger-wired) ─────────────────────
// Reviewer scenario: save A; submit B and, while that save is pending,
// explicitly edit back to A and save. Payload construction serializes through
// the successful commit, and each save consumes exactly the edits it carried.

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
  const editsRef = { current: {} };
  const submittedRef = { current: {} };
  const calls = [];
  const order = [];
  const deferreds = [];
  let buildCount = 0;
  let editSeq = 0;
  // Mirrors the backend's commit effects: the returned safe prefs refresh the
  // snapshot evidence, and a successful save merges the committed intents.
  // The ledger consumption is owned by the extracted save handlers.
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
    editsRef,
    submittedRef,
    calls,
    order,
    deferreds,
    toasts: [],
    setIntent(provider, action, draft) {
      drafts[provider] = draft;
      actions[provider] = action;
      editSeq += 1;
      editsRef.current = { ...editsRef.current, [provider]: editSeq };
    },
    buildPayload() {
      buildCount += 1;
      order.push(`build-${buildCount}`);
      const credentials = {};
      const submittedEdits = {};
      for (const provider of ['bocha']) {
        const pendingAction = actions[provider] || 'keep_existing';
        const draft = drafts[provider] || '';
        const action = effectiveSearchKeyAction(pendingAction, !!editsRef.current[provider]);
        if (action === 'delete' || (action === 'replace' && draft.trim())) {
          credentials[provider] = {
            api_key: action === 'replace' ? draft.trim() : '',
            credential_action: action,
          };
          submittedEdits[provider] = editsRef.current[provider];
        }
      }
      submittedRef.current = submittedEdits;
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
    'searchKeyEditsRef', 'searchSubmittedEditsRef',
    'committedSearchKeyIntents', 'mergeCommittedSearchKeyIntents', 'setSettingsToast', 't',
    `${block}\nreturn { handleConfirmSearchConfig, handleSaveSearchConfig };`,
  );
  return factory(
    host.bridge,
    false, // desktop host: the confirm handler rides saveSearchSettingsAndRestart
    () => host.buildPayload(),
    host.committedRef,
    gateRef,
    host.editsRef,
    host.submittedRef,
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
  assert.deepEqual(host.editsRef.current, {},
    'the successful save consumed the submitted edit');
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

test('a failed pending save neither consumes edits nor blocks the next submission', async () => {
  const host = makeOrderingHost();
  const fns = loadSearchSaveFns(host, { current: null });
  await startBaselineSaveA(fns, host);

  host.setIntent('bocha', 'replace', 'sk-B');
  const later = fns.handleSaveSearchConfig();
  await Promise.resolve(); // submission 1 builds (separate real-world click event)
  const bEditId = host.editsRef.current.bocha;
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
  assert.ok(host.editsRef.current.bocha,
    'a failed save consumes nothing — the edit stays unconsumed');
  assert.notEqual(host.editsRef.current.bocha, bEditId,
    'the failed save did not consume the newer re-edit instance (it stays pending for the next submission)');
  assert.equal(host.calls.length, 3,
    'the gate releases on failure too: the next submission proceeds');
  assert.equal(host.calls[2].name, 'saveSearchSettingsAndRestart');
  assert.equal(host.calls[2].payload.credentials.bocha.api_key, 'sk-B2',
    'the next submission still sends its edit (not a replay of the failed one)');
  host.deferreds[2].resolve(true);
  await restart;
});

// ── First addition + Restart Now (round-43 982 P2) ───────────────────────
// Previously EMPTY provider: click Later, then Restart Now while the first
// write is pending. Both controls stay available, so the Restart Now save
// queues behind the pending one. Each render freezes its OWN snapshot — the
// queued callback used to rebuild its payload from the original empty render
// snapshot and repeat the Replace; under the file fallback the stored pointer
// makes the backend refuse that replay before the restart runs.

function makeFirstAdditionHost() {
  const committedRef = { current: {} };
  const editsRef = { current: {} };
  const submittedRef = { current: {} };
  const gateRef = { current: null };
  const bsRef = { current: { settings: { search: { credentials: {} } } } };
  const draftsRef = { current: {} };
  const actionsRef = { current: {} };
  const providerRef = { current: 'bing' };
  const enabledRef = { current: [] };
  const calls = [];
  const toasts = [];
  // Backend model: the OS keyring is unavailable, the file fallback is
  // active. A Replace with a non-empty key is refused while a stored pointer
  // exists (commands/settings.rs capture_search_credential_restores); the
  // FIRST addition on an empty provider has no pointer and succeeds, and its
  // commit stores the pointer + refreshes the returned safe prefs.
  let pointerStored = false;
  const backendAccepts = (search) => {
    for (const entry of Object.values(search.credentials || {})) {
      const action = entry && entry.credential_action;
      if (action === 'replace' && (entry.api_key || '').trim() && pointerStored) return false;
    }
    return true;
  };
  const commitEffects = (search) => {
    for (const [provider, entry] of Object.entries(search.credentials || {})) {
      if (entry && entry.credential_action === 'replace' && (entry.api_key || '').trim()) {
        pointerStored = true;
        bsRef.current = {
          settings: {
            search: {
              credentials: {
                [provider]: { has_secret: true, credential_ref: { service: 'pinvou', account: provider } },
              },
            },
          },
        };
      } else if (entry && entry.credential_action === 'delete') {
        pointerStored = false;
        bsRef.current = { settings: { search: { credentials: {} } } };
      }
    }
  };
  const deferredSave = (name) => async (search) => {
    let resolvePromise;
    const d = { name, payload: search };
    d.promise = new Promise((resolve) => { resolvePromise = resolve; });
    // Resolving with true runs the backend's commit effects first (the
    // stored pointer lands and the returned safe prefs refresh), then lets
    // the awaiting handler continue — mirroring the real bridge order.
    d.resolve = (outcome) => {
      if (outcome === true) commitEffects(search);
      resolvePromise(outcome);
    };
    calls.push(d);
    return d.promise;
  };
  const bridge = {
    available: true,
    settings: {
      saveSearchSettings: deferredSave('saveSearchSettings'),
      saveSearchSettingsAndRestart: deferredSave('saveSearchSettingsAndRestart'),
    },
  };
  const builderBlock = extractShippedSearchBuilderBlock();
  const handlersBlock = extractMainSearchSaveBlock();
  return {
    committedRef, editsRef, submittedRef, gateRef, bsRef, calls, toasts, backendAccepts,
    // Freeze one render's bindings and return that render's handlers — the
    // queued Restart Now submission is a DIFFERENT render than the Later
    // one. A render also updates the latest-ref mirrors (a React render
    // keeps them pointing at the latest committed state); the bridge commit
    // below refreshes bsRef afterwards, mirroring the notify → re-render.
    makeRender({ bs, drafts, actions }) {
      bsRef.current = bs;
      draftsRef.current = drafts;
      actionsRef.current = actions;
      const builderFactory = new Function(
        'bs', 'SEARCH_KEY_PROVIDERS', 'searchProviderKeyAction', 'searchKeyDrafts', 'searchKeyActions',
        'searchCommittedKeyIntentsRef', 'effectiveSearchKeyAction', 'searchProvider', 'enabledSearchProviders',
        'bsRef', 'searchKeyDraftsRef', 'searchKeyActionsRef', 'searchProviderRef', 'enabledSearchProvidersRef',
        'searchKeyEditsRef', 'searchSubmittedEditsRef',
        `${builderBlock}\nreturn buildSearchSettingsPayload;`,
      );
      const buildPayload = builderFactory(
        bs, ['bocha'], null, drafts, actions,
        committedRef, effectiveSearchKeyAction, 'bing', [],
        bsRef, draftsRef, actionsRef, providerRef, enabledRef, editsRef, submittedRef,
      );
      const handlersFactory = new Function(
        'bridge', 'isWeb', 'buildSearchSettingsPayload', 'searchCommittedKeyIntentsRef', 'searchSaveGateRef',
        'searchKeyEditsRef', 'searchSubmittedEditsRef',
        'committedSearchKeyIntents', 'mergeCommittedSearchKeyIntents', 'setSettingsToast', 't',
        `${handlersBlock}\nreturn { handleConfirmSearchConfig, handleSaveSearchConfig };`,
      );
      return handlersFactory(
        bridge, false, buildPayload, committedRef, gateRef,
        editsRef, submittedRef,
        committedSearchKeyIntents, mergeCommittedSearchKeyIntents,
        (message) => toasts.push(message),
        { uiMainApp: { searchSaveFailed: 'search-save-failed' } },
      );
    },
  };
}

test('first addition: Later then Restart Now writes once and restarts (separate render snapshots)', async () => {
  const host = makeFirstAdditionHost();
  // Render 1: previously EMPTY provider; the user typed a key in the modal
  // (handleSetSearchApiKey marked the edit) and clicked Later.
  const render1 = host.makeRender({
    bs: { settings: { search: { credentials: {} } } },
    drafts: { bocha: 'sk-first-key' },
    actions: { bocha: 'replace' },
  });
  host.editsRef.current = { bocha: true };
  const later = render1.handleSaveSearchConfig();
  await Promise.resolve(); // submission 1 acquires the gate and builds (a separate real-world click)
  assert.equal(host.calls.length, 1, 'the Later save is pending');
  assert.equal(host.calls[0].payload.credentials.bocha.api_key, 'sk-first-key',
    'the first addition is a genuine Replace');

  // Render 2: the first write is still pending — the snapshot has NOT
  // refreshed, so this render freezes the SAME empty snapshot and the
  // untouched draft. The user clicks Restart Now.
  const render2 = host.makeRender({
    bs: { settings: { search: { credentials: {} } } },
    drafts: { bocha: 'sk-first-key' },
    actions: { bocha: 'replace' },
  });
  const restart = render2.handleConfirmSearchConfig();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 1, 'the Restart Now submission waits behind the pending save');

  // The first write commits (the stored pointer lands, the safe prefs
  // refresh); the queued restart save then builds against post-commit state.
  host.calls[0].resolve(true);
  await later;
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(host.calls.length, 2, 'the queued Restart Now save sends only after the first commit');
  assert.equal(host.calls[1].name, 'saveSearchSettingsAndRestart',
    'Restart Now still rides the restart command');
  const writes = host.calls
    .filter((call) => call.payload.credentials.bocha && call.payload.credentials.bocha.credential_action)
    .length;
  assert.equal(writes, 1, 'verify a single write: the committed first addition must not be replayed');
  assert.equal(host.calls[1].payload.credentials.bocha && host.calls[1].payload.credentials.bocha.credential_action,
    undefined, 'the second payload carries no credential transaction');
  const secondVerdict = host.backendAccepts(host.calls[1].payload);
  assert.equal(secondVerdict, true,
    'the restart save must not hit the file-fallback unverified-replacement refusal');
  host.calls[1].resolve(secondVerdict);
  await restart;
  assert.deepEqual(host.toasts, [], 'neither save may surface a failure toast');
});
