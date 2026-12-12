#!/usr/bin/env node
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const source = readFileSync(
  path.join(here, '..', 'src', 'features', 'knowledge', 'KnowledgeView.jsx'),
  'utf8',
);

// r15 review: the docs continuation is stamped with the collection that
// produced its offset. The indexing-completion poll used to reload docs
// through the effect's captured collection; if the user switched
// collections mid-indexing, that stale reset landed as the newest
// generation — the generation guard passes by construction — and the next
// load-more click sent the LIVE collection id against the STALE
// collection's offset, making that collection's first page unreachable
// with no error and no repair until the next reset. Three parts hold the
// fix: the reset stamps collId, the click refuses an identity mismatch,
// and the request itself carries the stamped id (the r5 search-continuation
// fix, ported to the per-collection docs table). The poll reads the live
// ref, not the closure.
assert.match(
  source,
  /setDocsPaging\(\{ gen: generation, collId: cid, offset: page\.length, hasMore: page\.length >= KB_DOCS_PAGE_SIZE, loading: false \}\);/,
  'loadDocs reset must stamp the collection id into docsPaging',
);
// r18+ review (paging race): the reset's ENTRY stamp marks the refresh
// in-flight. The spread keeps the previous offset (say 400) while
// upgrading the generation, so without `loading: true` a same-collection
// refresh left a window where every load-more guard passed — generation
// equal, collId equal, loading false — and the click fired the OLD offset
// under the NEW generation. With the replacement page landing first, that
// continuation appended 400.. onto the fresh 200 (rows 200..400 hidden,
// hasMore later collapsed with them undisplayed). The entry flag
// invalidates the footer for the whole window; the landed replacement
// publishes the real next offset (pinned above).
assert.match(
  source,
  /setDocsPaging\(\(p\) => \(\{ \.\.\.p, gen: generation, collId: cid, loading: true \}\)\);/,
  'the reset entry stamp must mark the refresh in-flight so load-more is refused for the whole window',
);
assert.match(
  source,
  /if \(docsPaging\.collId !== cid\) return;/,
  'load-more must refuse a continuation whose stamped collection differs from the focused one',
);
assert.match(
  source,
  /const page = await invokeTauri\('kb_documents', \{ collectionId: collId, limit: KB_DOCS_PAGE_SIZE, offset: docsPaging\.offset \}\)/,
  'the continuation request must target the stamped collection, not the live one',
);
assert.match(
  source,
  /setDocsPaging\(\{ gen: generation, collId, offset: docsPaging\.offset \+ page\.length, hasMore: page\.length >= KB_DOCS_PAGE_SIZE, loading: false \}\);/,
  'the landed continuation page must re-stamp the collection id',
);

// r18 review: the paging values themselves had no pin — 200→2 or any other
// drift shipped green because every assertion above is written against the
// constant. Pin the audited value (GUI docs page 200).
assert.match(
  source,
  /const KB_DOCS_PAGE_SIZE = 200;/,
  'the docs page size must stay at its audited 200-row value',
);
// The completion poll must refresh the REAL current selection (review
// r6): index status is a global task — with B importing, the user can
// switch to B while A's status request is pending; B's switch-path load
// lands only the incomplete first batch, and when the final status
// returns, polling stops, so B would keep an incomplete list with no
// pagination footer unless THIS poll refreshes it. The live ref (read
// after the await) is the authority — a switched-away collection is
// never the current selection, so the r5 stale write-back stays closed.
// Both directions are pinned on the same clock by the gated kb_smoke
// case ⑫ (currentRefreshed for B, staleReloaded false for A).
assert.match(
  source,
  /const currentId = activeCollRef\.current\?\.id;\s*if \(currentId\) loadDocs\(currentId\);/,
  'the completion poll must refresh whatever the real current selection is after the await (never the tick-captured stale one)',
);

// r18+ review (retry path): a FAILED selected-collection refresh collapses
// hasMore — the footer then returns null, leaving the retained rows looking
// exhausted with the remaining documents unreachable until a reselect.
// Round-34 review extends the reachability: the empty-list early return sat
// BEFORE the footer, so a failed page-zero read (fresh selection with zero
// owned rows, or a refresh that retained nothing) rendered only the empty
// copy and never reached the error notice or retry. The empty branch now
// renders the same visible notice + FIRST-PAGE retry (through loadDocs
// itself, so the generation guards stay in force; the live ref picks the
// real current selection), and the copy is localized in all three languages.
const retryTestSource = readFileSync(
  path.join(here, '..', 'src', 'features', 'knowledge', 'KnowledgeView.jsx'),
  'utf8',
);
assert.match(
  retryTestSource,
  /if \(generation === docsGenerationRef\.current\) \{\s*\n\s*setDocsPaging\(\(p\) => \(\{ \.\.\.p, loading: false, hasMore: false \}\)\);\s*\n\s*setDocsLoadError\(true\);/,
  'a current-generation refresh failure must mark the visible error state',
);
{
  const emptyStart = retryTestSource.indexOf('if (rows.length === 0) {');
  assert.ok(emptyStart >= 0, 'the empty-list early return must exist');
  const window = retryTestSource.slice(emptyStart, emptyStart + 1600);
  assert.match(
    window,
    /data-testid="kb-docs-retry-refresh"[\s\S]*?const id = activeCollRef\.current && activeCollRef\.current\.id; if \(id\) loadDocs\(id\);/,
    'the EMPTY-LIST branch must render a visible retry that re-enters loadDocs for the live selection (failed first page stays recoverable at zero rows)',
  );
  assert.match(window, /kbDocsRefreshFailed/, 'the empty-branch retry must carry the incomplete-list notice');
}
{
  const footerStart = retryTestSource.indexOf('const paging = activeColl ? docsPaging : allDocsPaging;');
  assert.ok(footerStart >= 0, 'the row footer paging gate must exist');
  const footerWindow = retryTestSource.slice(footerStart, footerStart + 1200);
  assert.match(
    footerWindow,
    /if \(activeColl && docsLoadError\) \{[\s\S]*?data-testid="kb-docs-retry-refresh"[\s\S]*?const id = activeCollRef\.current && activeCollRef\.current\.id; if \(id\) loadDocs\(id\);/,
    'the footer must render a visible retry over retained rows that re-enters loadDocs for the live selection',
  );
}
assert.match(
  retryTestSource,
  /setAllDocsPaging\(\(p\) => \(\{ \.\.\.p, loading: false, hasMore: false \}\)\);\s*\n\s*setAllDocsLoadError\(true\);/,
  'a current-generation All Documents reset failure must mark the all-docs error state (round-34 review P2)',
);
assert.match(
  retryTestSource,
  /setAllDocsLoadError\(false\);/,
  'a new loadColls attempt must clear the previous all-docs error state',
);
{
  const emptyStart = retryTestSource.indexOf('if (rows.length === 0) {');
  assert.ok(emptyStart >= 0, 'the empty-list early return must exist');
  const emptyAllWindow = retryTestSource.slice(emptyStart, emptyStart + 3600);
  assert.match(
    emptyAllWindow,
    /!activeColl && allDocsLoadError[\s\S]*?data-testid="kb-docs-retry-refresh"[\s\S]*?onClick=\{\(\) => loadColls\(\)\}/,
    'the EMPTY-LIST branch must render the all-docs failure notice and a loadColls page-zero retry',
  );
}
{
  const footerStart = retryTestSource.indexOf('const paging = activeColl ? docsPaging : allDocsPaging;');
  const footerAllWindow = retryTestSource.slice(footerStart, footerStart + 2600);
  assert.match(
    footerAllWindow,
    /!activeColl && allDocsLoadError[\s\S]*?data-testid="kb-docs-retry-refresh"[\s\S]*?onClick=\{\(\) => loadColls\(\)\}/,
    'the footer must render the all-docs failure notice and retry over retained rows',
  );
}
assert.match(
  retryTestSource,
  /setDocsLoadError\(false\);/,
  'a new attempt must clear the previous refresh error state',
);
for (const lang of ['zh', 'en', 'ja']) {
  const copy = readFileSync(
    path.join(here, '..', 'src', 'shared', 'i18n', `${lang}.js`),
    'utf8',
  );
  assert.match(copy, /kbDocsRefreshFailed:/, `${lang} must carry the refresh-failure copy`);
  assert.match(copy, /kbDocsRetryRefresh:/, `${lang} must carry the retry copy`);
}
