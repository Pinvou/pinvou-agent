import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { enumerateForPublish } from '../src/features/remote-knowledge/publishEnumeration.js';

const read = (...segments) =>
  readFileSync(new URL(`../${segments.join('/')}`, import.meta.url), 'utf8');

const knowledgeView = read('src', 'features', 'knowledge', 'KnowledgeView.jsx');
const remoteView = read('src', 'features', 'remote-knowledge', 'RemoteKnowledgeView.jsx');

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

test('review P2 publish enumeration: exhausting the page cap fails loudly', () => {
  assert.match(
    remoteView,
    /if \(capped\) \{\s*\n\s*throw new Error\(t\.remoteKbPublishEnumerationCapped/,
    'hitting the page cap must raise the explicit overflow error instead of preparing a supposedly complete publish',
  );
});

test('limits-audit P2: preparePublish enumerates kb_documents by keyset cursor', () => {
  // Every kb_documents call is an independent snapshot; a positional OFFSET
  // skips the survivor of a concurrent delete of an already-read row (count
  // right, membership wrong). The publish request must carry the (name, id)
  // keyset cursor instead, and the positional advance must be gone from the
  // publish path.
  assert.match(
    remoteView,
    /enumerateForPublish\(\s*cursor => invokeTauri\('kb_documents', \{[\s\S]{0,300}?afterName: cursor\.name, afterId: cursor\.id/,
    'preparePublish must page kb_documents with the (name, id) keyset cursor (afterName/afterId), never a positional offset',
  );
  assert.match(
    remoteView,
    /\.\.\.\(cursor \? \{ afterName: cursor\.name, afterId: cursor\.id \} : \{\}\),/,
    'the first page must carry no cursor predicate (null cursor = plain first page)',
  );
  assert.doesNotMatch(
    remoteView,
    /offset \+= page\.length/,
    'the positional advance must be gone from publish preparation (independent-snapshot OFFSET pages skip rows shifted by a concurrent delete)',
  );
  assert.match(
    remoteView,
    /\{ pageSize: KB_PUBLISH_PAGE_SIZE, cap: KB_PUBLISH_PAGE_CAP \}/,
    'the enumeration must run under the pinned audited page size and cap',
  );

  // r18 review: the enumeration values themselves had no pin (every shape
  // assertion is written against the constants), so 200→2 / 100→1 shipped
  // green. Pin the audited values.
  assert.match(
    remoteView,
    /const KB_PUBLISH_PAGE_SIZE = 200;/,
    'publish enumeration page size must stay at its audited 200-row value',
  );
  assert.match(
    remoteView,
    /const KB_PUBLISH_PAGE_CAP = 100;/,
    'publish enumeration runaway cap must stay at its audited 100-page value',
  );
  // The pure function must advance by sort key, not by position.
  const enumerator = read('src', 'features', 'remote-knowledge', 'publishEnumeration.js');
  assert.match(
    enumerator,
    /cursor = \{ name: last\.name, id: last\.id \};/,
    'the keyset advance must be sort-key based (deleting read rows cannot move unread rows\u2019 keys)',
  );
  assert.doesNotMatch(
    enumerator,
    /offset/,
    'the pure enumeration must carry no positional-offset logic',
  );
});

// ── Behavior pins (limits-audit P2): enumerateForPublish against real
// keyset semantics, with a concurrent delete of an already-read row between
// pages. Mirrors SQL: ORDER BY d.name, d.id, first page = no predicate, next
// pages = (name, id) > cursor, page size 200, stop at first short page.

const PAGE = 200;

function makeRows(n) {
  const rows = [];
  for (let i = 0; i < n; i += 1) {
    // Zero-padded names so lexicographic == numeric; unique id tiebreaker.
    rows.push({ id: i + 1, name: `doc-${String(i).padStart(6, '0')}` });
  }
  return rows;
}

// The actual SELECT semantics: value-based keyset predicate over the *live*
// set — deleting the cursor row itself between pages still leaves every
// unread row reachable.
const keysetFetchPage = (db, pageSize = PAGE) => cursor => {
  const after = !cursor
    ? db
    : db.filter(r => r.name > cursor.name || (r.name === cursor.name && r.id > cursor.id));
  return after.slice(0, pageSize);
};

test('enumerateForPublish: a concurrent delete of an already-read row omits no live row', async () => {
  const db = makeRows(500);
  const enumerated = [];
  let pages = 0;
  const { capped } = await enumerateForPublish(async cursor => {
    if (pages === 1) {
      // Concurrent delete of rank-5 (already read in page 0), autocommit:
      // the next SELECT sees the new snapshot.
      const victim = db.find(r => r.id === 6);
      db.splice(db.indexOf(victim), 1);
    }
    pages += 1;
    const page = keysetFetchPage(db)(cursor);
    enumerated.push(...page.map(r => r.id));
    return page;
  }, { pageSize: PAGE, cap: 100 });
  assert.equal(capped, false, 'the short final page must prove completeness');
  const enumeratedSet = new Set(enumerated);
  const live = new Set(db.map(r => r.id));
  const missing = [...live].filter(id => !enumeratedSet.has(id));
  const stale = [...enumeratedSet].filter(id => !live.has(id));
  assert.deepEqual(missing, [], 'no live document may be omitted from the publish queue (the OFFSET trap)');
  // A row read while live and deleted afterwards still appears — inherent
  // snapshot semantics (the row was queued at read time); the fix targets
  // OMISSIONS, and per-item upload failures already tolerate this.
  assert.deepEqual(stale, [6], 'the read-then-deleted row is queued because it was live when read');
});

test('enumerateForPublish: the production transport is a Promise (invokeTauri)', async () => {
  // The only production caller passes `cursor => invokeTauri('kb_documents',
  // ...)`, a Promise — the helper must await every page or the first valid
  // page throws TypeError on the spread (round-19 JensenChen28 P1).
  const page = [{ name: 'a', id: 1 }, { name: 'b', id: 2 }];
  let calls = 0;
  const { documents, capped } = await enumerateForPublish(async cursor => {
    calls += 1;
    await new Promise(resolve => {
      setTimeout(resolve, 0);
    });
    return cursor ? [] : page;
  }, { pageSize: 2, cap: 10 });
  assert.deepEqual(documents, page, 'the promised first page must enumerate intact');
  assert.equal(capped, false, 'the promised short page must prove completeness');
  assert.equal(calls, 2, 'the loop must advance onto the promised second page');
});
test('enumerateForPublish control group: positional OFFSET paging under the same delete skips a live row', () => {
  // The pre-fix shape, on the identical fixture: advance by returned length.
  const db = makeRows(500);
  const enumerated = [];
  let offset = 0;
  let pages = 0;
  for (;;) {
    if (pages === 1) {
      const victim = db.find(r => r.id === 6);
      db.splice(db.indexOf(victim), 1);
    }
    pages += 1;
    const page = db.slice(offset, offset + PAGE);
    enumerated.push(...page.map(r => r.id));
    if (page.length < PAGE) break;
    offset += page.length;
  }
  const enumeratedSet = new Set(enumerated);
  const live = new Set(db.map(r => r.id));
  assert.equal(enumeratedSet.size, live.size, 'the counts cancel (the old trap: count right)');
  const missing = [...live].filter(id => !enumeratedSet.has(id));
  const stale = [...enumeratedSet].filter(id => !live.has(id));
  assert.deepEqual(missing, [201], 'the survivor that fell into the read gap is silently omitted');
  assert.deepEqual(stale, [6], 'the deleted row stays in the queue');
});

test('enumerateForPublish: cap exhaustion reports capped instead of fake completeness', async () => {
  // A collection larger than cap * pageSize with full pages throughout: the
  // loop must end with capped=true (the caller's overflow error decides).
  const db = makeRows(300);
  const { documents, capped } = await enumerateForPublish(
    async cursor => keysetFetchPage(db, 100)(cursor),
    { pageSize: 100, cap: 2 },
  );
  assert.equal(capped, true, 'cap exhaustion must stay capped (no short page seen)');
  assert.equal(documents.length, 200, 'exactly cap * pageSize rows enumerated');
});

test('enumerateForPublish: a deleted cursor row does not strand the enumeration', async () => {
  // Value-based predicates keep unread rows reachable even when the cursor
  // row itself is deleted between pages.
  const db = makeRows(50);
  const { documents, capped } = await enumerateForPublish(async cursor => {
    if (cursor && cursor.name === 'doc-000009') {
      const victim = db.find(r => r.name === cursor.name);
      db.splice(db.indexOf(victim), 1);
    }
    return keysetFetchPage(db)(cursor);
  }, { pageSize: 10, cap: 100 });
  assert.equal(capped, false);
  const live = new Set(db.map(r => r.id));
  const enumeratedSet = new Set(documents.map(r => r.id));
  assert.deepEqual(
    [...live].filter(id => !enumeratedSet.has(id)),
    [],
    'deleting the cursor row must not skip the successor row',
  );
});
