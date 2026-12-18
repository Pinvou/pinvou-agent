import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { KB_PUBLISH_SNAPSHOT_CAP, preparePublishQueue } from '../src/features/remote-knowledge/publishEnumeration.js';

const read = (...segments) =>
  readFileSync(new URL(`../${segments.join('/')}`, import.meta.url), 'utf8');

const knowledgeView = read('src', 'features', 'knowledge', 'KnowledgeView.jsx');
const remoteView = read('src', 'features', 'remote-knowledge', 'RemoteKnowledgeView.jsx');
const publishQueue = read('src', 'features', 'remote-knowledge', 'publishEnumeration.js');
const knowledgeMod = read('src-tauri', 'src', 'features', 'knowledge', 'mod.rs');
const knowledgeL1 = read('src-tauri', 'src', 'features', 'knowledge', 'l1.rs');
const remoteControlManager = read(
  'src-tauri',
  'src',
  'features',
  'remote_control',
  'manager',
  'mod.rs',
);

test('review P2 stale rows: loadDocs stamps the in-flight target at entry', () => {
  assert.match(
    knowledgeView,
    /const loadDocs = async \(cid\) => \{\s*\n\s*const generation = \+\+docsGenerationRef\.current;\s*\n\s*\/\/ Stamp the in-flight target at entry[\s\S]{0,1600}?setDocsPaging\(\(p\) => \(\{ \.\.\.p, gen: generation, collId: cid, loading: true \}\)\);/,
    'loadDocs must stamp gen+collId at entry (loading: true invalidates load-more for the refresh window) so a failed switch cannot leave the previous collection\'s rows under the new heading',
  );
});

test('review P2 stale rows: rows paint only for the collection that actually landed', () => {
  // Loaded identity (set only when a reset page lands) gates the render —
  // the in-flight stamp alone would admit the old rows under the new
  // heading (stamp B while docs holds A) and a rejected B request would
  // leave them there indefinitely.
  assert.match(
    knowledgeView,
    /const rows = activeColl\s*\n\s*\? \(docsLoadedCollId === activeColl\.id \? docs : \[\]\)\s*\n\s*: allDocs;/,
    'foreign rows must never paint under the focused heading (failed switch shows the honest empty state)',
  );
  assert.match(
    knowledgeView,
    /setDocsLoadedCollId\(cid\);/,
    'the loaded identity moves only with landed rows',
  );
});

test('review P2 publish: the capped refusal stays wired in the snapshot consumer', () => {
  assert.match(
    publishQueue,
    /if \(capped\) \{\s*\n\s*throw new Error\(cappedMessage/,
    'hitting the backend cap must raise the explicit overflow error instead of preparing a supposedly complete publish',
  );
});

test('limits-audit P2: preparePublish consumes ONE kb_documents_for_publish snapshot', () => {
  // Paged enumerations (positional OFFSET, then the keyset cursor) read
  // each page as an independent snapshot; a removal + re-import between
  // pages could keep the removed source in the queue while including or
  // omitting its replacement, yet still report the enumeration complete
  // (count right, membership wrong). The whole enumeration must be one
  // backend query — a consistent snapshot by construction.
  assert.match(
    remoteView,
    /preparePublishQueue\(invokeTauri, \{/,
    'preparePublish must go through the single-snapshot consumer',
  );
  assert.match(
    remoteView,
    /cap: KB_PUBLISH_SNAPSHOT_CAP,/,
    'the snapshot request must carry the shared total-row cap',
  );
  assert.match(
    remoteView,
    /emptyMessage: t\.remoteKbPublishEmpty,/,
    'the empty-collection refusal must keep its i18n copy',
  );
  assert.match(
    remoteView,
    /cappedMessage: t\.remoteKbPublishEnumerationCapped,/,
    'the capped refusal must keep its i18n copy',
  );
  assert.doesNotMatch(
    remoteView,
    /enumerateForPublish|afterName|afterId|invokeTauri\('kb_documents'/,
    'the paged keyset enumeration must be gone from the publish path (each page was an independent snapshot)',
  );
  assert.doesNotMatch(
    publishQueue,
    /for \(|while \(|afterName|cursor/,
    'the consumer must carry no page loop or keyset cursor (one query, no inter-page write window)',
  );
  assert.match(
    publishQueue,
    /invoke\('kb_documents_for_publish'/,
    'the consumer must call the dedicated one-shot snapshot command',
  );

  // r18 review: the enumeration values themselves had no pin (every shape
  // assertion is written against the constants), so 200→2 / 100→1 shipped
  // green. The old 200×100 product duplicated the Rust cap; now the derived
  // cap is shared across JS/Rust and pinned against the 2 MiB RPC budget.
  assert.equal(
    KB_PUBLISH_SNAPSHOT_CAP,
    7936,
    'the publish snapshot cap must match the Rust-derived Web-safe bound',
  );
  assert.match(
    remoteView,
    /import \{ KB_PUBLISH_SNAPSHOT_CAP, preparePublishQueue \} from '\.\/publishEnumeration\.js';/,
    'RemoteKnowledgeView must consume the shared publish cap instead of duplicating 20,000',
  );
  assert.match(
    publishQueue,
    /export const KB_PUBLISH_SNAPSHOT_CAP = 7936;/,
    'the shared JS cap must equal the Rust derivation (7,936 rows)',
  );
  assert.match(
    remoteControlManager,
    /const MAX_RPC_RESPONSE_BYTES: usize = 2 \* 1024 \* 1024;/,
    'the RPC response ceiling mirrored by the snapshot budget must stay 2 MiB',
  );
  assert.match(
    knowledgeMod,
    /const KB_PUBLISH_SNAPSHOT_RPC_RESPONSE_BUDGET_BYTES: usize = 2 \* 1024 \* 1024;/,
    'the snapshot budget must mirror the 2 MiB RPC response ceiling',
  );
  assert.match(
    knowledgeMod,
    /const KB_PUBLISH_SNAPSHOT_WIRE_BUDGET_BYTES: usize =\n\s*KB_PUBLISH_SNAPSHOT_RPC_RESPONSE_BUDGET_BYTES - 64 \* 1024;/,
    'the snapshot wire budget must leave 64 KiB of envelope headroom under the RPC ceiling',
  );
  assert.match(
    knowledgeMod,
    /const KB_PUBLISH_SNAPSHOT_ROW_WIRE_BYTES: usize = 256;/,
    'the conservative per-row serialized budget must stay pinned',
  );
  assert.match(
    knowledgeMod,
    /const KB_PUBLISH_SNAPSHOT_MAX_CAP: usize =\n\s*KB_PUBLISH_SNAPSHOT_WIRE_BUDGET_BYTES \/ KB_PUBLISH_SNAPSHOT_ROW_WIRE_BYTES;/,
    'the row cap must be derived from the Web RPC wire budget',
  );
  assert.match(
    knowledgeL1,
    /pub\(super\) const MAX_DOCUMENTS_SNAPSHOT_ROWS: usize = super::KB_PUBLISH_SNAPSHOT_MAX_CAP;/,
    'the storage layer must share the command ceiling instead of duplicating a literal',
  );
  assert.equal(
    ((2 * 1024 * 1024) - (64 * 1024)) / 256,
    KB_PUBLISH_SNAPSHOT_CAP,
    'the JS cap must equal (2 MiB - envelope headroom) / row budget',
  );
});

// ── Behavior pins (limits-audit P2): preparePublishQueue against the
// single-snapshot contract, with the Tauri transport mocked. The backend
// answers with the whole collection (its `capped` flag honest), so the
// consumer's only jobs are: exactly one transport call, refuse empty, and
// refuse truncated — never queue a partial snapshot as complete.

const snap = n => Array.from({ length: n }, (_, i) => ({
  id: i + 1,
  path: `/tmp/doc-${String(i).padStart(6, '0')}.md`,
  name: `doc-${String(i).padStart(6, '0')}.md`,
}));

test('preparePublishQueue: the whole enumeration is ONE kb_documents_for_publish call', async () => {
  const documents = snap(3);
  const calls = [];
  const result = await preparePublishQueue(async (command, args) => {
    calls.push({ command, args });
    return { documents, capped: false };
  }, { collectionId: 7, cap: KB_PUBLISH_SNAPSHOT_CAP, emptyMessage: 'EMPTY', cappedMessage: 'CAPPED' });
  assert.deepEqual(result, documents, 'the queue is exactly the snapshot\u2019s documents');
  assert.equal(calls.length, 1, 'the whole enumeration must be one transport call (a second call re-opens the inter-page write window)');
  assert.deepEqual(
    calls[0],
    { command: 'kb_documents_for_publish', args: { collectionId: 7, cap: KB_PUBLISH_SNAPSHOT_CAP } },
    'the snapshot request must carry the collection id and the audited cap',
  );
});

test('preparePublishQueue: an empty snapshot refuses with the empty copy', async () => {
  await assert.rejects(
    preparePublishQueue(async () => ({ documents: [], capped: false }), {
      collectionId: 1,
      cap: 10,
      emptyMessage: 'EMPTY',
      cappedMessage: 'CAPPED',
    }),
    /EMPTY/,
    'no documents must refuse the publish instead of silently queueing nothing',
  );
});

test('preparePublishQueue: a falsy transport response counts as empty (no fake completeness)', async () => {
  // The paged enumeration tolerated a falsy page; the snapshot consumer
  // must treat an absent payload the same way — refuse, never pretend the
  // collection was enumerated.
  await assert.rejects(
    preparePublishQueue(async () => null, {
      collectionId: 1,
      cap: 10,
      emptyMessage: 'EMPTY',
      cappedMessage: 'CAPPED',
    }),
    /EMPTY/,
  );
});

test('preparePublishQueue: a capped snapshot refuses with {count} and {cap} substituted', async () => {
  const documents = snap(200);
  await assert.rejects(
    preparePublishQueue(async () => ({ documents, capped: true }), {
      collectionId: 1,
      cap: KB_PUBLISH_SNAPSHOT_CAP,
      emptyMessage: 'EMPTY',
      cappedMessage: 'stopped after {count} documents (cap {cap})',
    }),
    error => {
      assert.equal(
        error.message,
        'stopped after 200 documents (cap 7936)',
        'the capped refusal must quote the truncated row count and the total cap',
      );
      return true;
    },
  );
});

test('preparePublishQueue: a capped zero-row snapshot reports capped, not empty (Some(0) semantics)', async () => {
  // cap=0 over a non-empty collection returns documents: [] with capped:true.
  // The capped refusal is authoritative even when the row count is zero.
  await assert.rejects(
    preparePublishQueue(async () => ({ documents: [], capped: true }), {
      collectionId: 1,
      cap: 0,
      emptyMessage: 'EMPTY',
      cappedMessage: 'stopped after {count} documents (cap {cap})',
    }),
    error => {
      assert.equal(
        error.message,
        'stopped after 0 documents (cap 0)',
        'a capped zero-row snapshot must report the capped refusal, not the empty copy',
      );
      return true;
    },
  );
});

test('preparePublishQueue: an uncapped snapshot passes through at full size', async () => {
  const documents = snap(200);
  const result = await preparePublishQueue(async () => ({ documents, capped: false }), {
    collectionId: 2,
    cap: KB_PUBLISH_SNAPSHOT_CAP,
    emptyMessage: 'EMPTY',
    cappedMessage: 'CAPPED',
  });
  assert.deepEqual(result, documents, 'a complete snapshot queues verbatim');
});
