// Publish preparation consumes ONE backend snapshot (limits-audit review
// P2): the whole enumeration is a single `kb_documents_for_publish` query,
// not client-side paging.
//
// Why one query: every page of a paged enumeration is an independent
// autocommit snapshot. The original positional OFFSET paging skipped the
// survivor of a concurrent delete (count right, membership wrong); the
// keyset advance fixed that skip but still read membership page by page, so
// a removal + re-import between pages could keep the removed source in the
// queue while including or omitting its replacement — and the loop's
// short-page stop still "proved" completeness. A single query, executed
// under the store's own write mutex, is a consistent snapshot by
// construction: no inter-page window, no membership drift. The backend
// reports `capped` when its bound is exceeded and the consumer refuses
// instead of preparing an incomplete publish.

// Publish enumeration runaway guard, shared with the Rust command's
// `KB_PUBLISH_SNAPSHOT_MAX_CAP` (pinned equal by
// tests/kb_switch_publish_contracts.test.mjs): the audited maximum for one
// publish snapshot (20,000 rows). Remote knowledge is a desktop-only
// surface — the web relay RPC policy denies `kb_documents_for_publish`
// (anti-pinned in tests/web_access_contract.test.mjs) — so the cap is the
// audited desktop bound, no longer derived from the retired 2 MiB Web RPC
// response ceiling.
export const KB_PUBLISH_SNAPSHOT_CAP = 20000;

/**
 * Consume ONE backend snapshot as the publish upload queue's source list,
 * refusing empty and truncated results.
 *
 * @param {(command: string, args: object) => Promise<{documents: Array, capped: boolean} | undefined>} invoke
 *   The Tauri transport; the production caller passes `invokeTauri`. A
 *   falsy/undefined response counts as an empty snapshot — it refuses
 *   rather than faking completeness.
 * @param {{collectionId: number, cap: number, emptyMessage: string, cappedMessage: string}} options
 *   `cap` is the audited total-row bound the component pins (runaway
 *   guard). The messages are the already-translated i18n copies;
 *   `{count}` / `{cap}` in `cappedMessage` are substituted here.
 * @returns {Promise<Array>} The snapshot's documents, publish-ready.
 * @throws {Error} `cappedMessage` (with `{count}` = truncated row count,
 *   `{cap}` = the bound) when the backend reports the bound was exceeded
 *   (including a zero-row capped snapshot from a `cap: 0` request);
 *   `emptyMessage` only for a complete, genuinely empty snapshot.
 */
export async function preparePublishQueue(invoke, {
  collectionId,
  cap,
  emptyMessage,
  cappedMessage,
}) {
  const { documents = [], capped = false } = (await invoke('kb_documents_for_publish', {
    collectionId,
    cap,
  })) || {};
  if (capped) {
    throw new Error(cappedMessage
      .split('{count}').join(String(documents.length))
      .split('{cap}').join(String(cap)));
  }
  if (!documents.length) throw new Error(emptyMessage);
  return documents;
}
