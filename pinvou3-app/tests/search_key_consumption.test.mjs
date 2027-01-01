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
function makeHost() {
  const SEARCH_KEY_PROVIDERS = ['bing', 'bocha', 'tavily', 'metaso'];
  const drafts = {};
  const actions = {};
  let committed = {};
  return {
    SEARCH_KEY_PROVIDERS,
    setIntent(provider, action, draft) {
      drafts[provider] = draft;
      actions[provider] = action;
    },
    commitPayload(search) {
      committed = mergeCommittedSearchKeyIntents(committed, committedSearchKeyIntents(search.credentials));
    },
    committed() { return committed; },
    buildPayload() {
      const credentials = {};
      for (const provider of this.SEARCH_KEY_PROVIDERS) {
        const pendingAction = actions[provider] || 'keep_existing';
        const draft = drafts[provider] || '';
        const action = effectiveSearchKeyAction(committed[provider], pendingAction, draft);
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
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', 'sk-key'), true);
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', '  sk-key  '), true,
    'the draft compares trimmed, mirroring the payload text');
  assert.equal(isCommittedSearchKeyIntent(committed, 'replace', 'sk-other'), false);
  assert.equal(isCommittedSearchKeyIntent(committed, 'delete', 'sk-key'), false);
  assert.equal(isCommittedSearchKeyIntent(undefined, 'replace', 'sk-key'), false);
  assert.equal(effectiveSearchKeyAction(undefined, '', ''), 'keep_existing',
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
// and record the committed intents ONLY after a successful save.
test('main.jsx wiring: builder consumes committed intents, both save handlers commit on success', () => {
  const main = read('src', 'app', 'main.jsx');
  assert.ok(
    main.includes("from '../features/settings/search-key-actions.js'"),
    'main.jsx must import the search key action helpers',
  );
  assert.ok(
    main.includes('searchCommittedKeyIntentsRef = useRef({})'),
    'the committed-intent map lives in a ref (fresh reads at build time, no stale closure)',
  );
  const builderAt = main.indexOf('function buildSearchSettingsPayload()');
  assert.ok(builderAt > 0, 'the payload builder exists');
  const builderBody = main.slice(builderAt, main.indexOf('scheduledRunLabel', builderAt));
  assert.ok(
    builderBody.includes('effectiveSearchKeyAction('),
    'the builder must collapse committed-and-unchanged intents to keep_existing',
  );
  for (const handler of ['async function handleConfirmSearchConfig()', 'async function handleSaveSearchConfig()']) {
    const at = main.indexOf(handler);
    assert.ok(at > 0, `${handler} exists`);
    const body = main.slice(at, at + 1600);
    const failAt = body.indexOf('saved === false');
    const commitAt = body.indexOf('mergeCommittedSearchKeyIntents(');
    assert.ok(failAt > 0 && commitAt > failAt,
      `${handler} must record the committed intents only AFTER the saved === false guard`);
  }
});
