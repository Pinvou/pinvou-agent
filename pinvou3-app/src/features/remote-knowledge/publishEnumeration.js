// Publish enumeration over a local collection's documents (limits-audit
// review P2): pages `kb_documents` by advancing a (name, id) keyset cursor,
// not a positional OFFSET.
//
// Why not OFFSET: every `kb_documents` call is an independent autocommit
// snapshot, so a concurrent deletion of an already-read row shifts every
// later row up one rank in the stable (name, id) order. The next OFFSET page
// then serves the rows that moved into the read window and skips the
// survivor that fell into the gap — the loop's short-page stop still
// "proves" completeness because the omitted live row and the stale deleted
// row cancel out in the count (count right, membership wrong). A keyset
// cursor advances by sort key: deleting read rows cannot move unread rows'
// keys, so no unread row can fall into a gap. Concurrent insertions are not
// ordered against the enumeration either way — the same snapshot semantics
// OFFSET pages already had.

/**
 * Enumerate every document of a collection for publish, page by page.
 *
 * @param {(cursor: {name: string, id: number} | null) => Array<{name: string, id: number}> | Promise<Array<{name: string, id: number}>>} fetchPage
 *   Returns (or resolves with) one page for the given cursor (`null` = first
 *   page, no keyset predicate) or a falsy/throwing transport failure. The
 *   production transport is the Tauri invoke (`kb_documents`), a Promise —
 *   every page is awaited.
 * @param {{pageSize: number, cap: number}} limits
 *   `pageSize` is the confirmed-full-page length, `cap` the runaway guard.
 *   Both must be the audited literals the component pins (200 / 100).
 * @returns {Promise<{documents: Array, capped: boolean}>}
 *   Resolves once a CONFIRMED short page proves the enumeration complete —
 *   only the caller decides how a capped result fails.
 */
export async function enumerateForPublish(fetchPage, { pageSize, cap }) {
  const documents = [];
  let cursor = null;
  let capped = true;
  for (let pages = 0; pages < cap; pages += 1) {
    // The only production caller passes the async Tauri invoke: await the
    // page before spreading, or the first valid page throws on a Promise.
    const page = (await fetchPage(cursor)) || [];
    documents.push(...page);
    if (page.length < pageSize) {
      capped = false;
      break;
    }
    // Keyset advance: sort-key position, independent of row shifts. The
    // predicate is value-based, so deleting the cursor row itself between
    // pages still leaves every unread row reachable.
    const last = page[page.length - 1];
    cursor = { name: last.name, id: last.id };
  }
  return { documents, capped };
}
