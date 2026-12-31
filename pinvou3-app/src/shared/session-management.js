function sessionRoute(chat) {
  if (chat && chat.taskKind === 'codex') return 'codex';
  if (chat && chat.scheduledRun) return 'scheduled';
  return 'chat';
}

async function runSessionBatch(items, action, handlers) {
  const rows = Array.isArray(items) ? items.filter(item => item && item.id) : [];
  const operations = rows.map(item => async () => {
    if (action === 'archive' && sessionRoute(item) === 'codex') {
      if (typeof handlers.archiveCodex !== 'function') return false;
      return handlers.archiveCodex(item.id);
    }
    const handler = handlers && handlers[action];
    if (typeof handler !== 'function') return false;
    return handler(item.id);
  });
  const settled = await Promise.allSettled(operations.map(operation => operation()));
  const failed = settled.filter(result => result.status === 'rejected' || result.value === false).length;
  // PR #1025 review P2: an archive operation may end as a retention
  // eviction (the bridge returns 'evicted' instead of true). It is
  // neither a failure nor something that should light the Archived-list
  // toast; count it separately so callers can present it distinctly.
  const evicted = settled.filter(result => result.status === 'fulfilled' && result.value === 'evicted').length;
  return {
    total: settled.length,
    succeeded: settled.length - failed - evicted,
    failed,
    evicted,
  };
}

// PR #1025 review P2 (round 16): the batch-archive summary must combine the
// eviction and failure counts into ONE settings toast — the previous
// sequential setSettingsToast calls let the failure reporter immediately
// replace the eviction notice that was just set, so a batch with one
// eviction plus one failure hid the eviction entirely. `t` is the active
// i18n dictionary; the combined copy lives in all three locales. The
// Archived-list toast (`archiveToast`) stays independent: it lights whenever
// any session archived successfully, with or without a retained archive.
function archiveBatchNotice(result, t) {
  const { succeeded = 0, failed = 0, evicted = 0 } = result || {};
  let settingsToast = null;
  if (evicted > 0 && failed > 0) {
    settingsToast = typeof t.archiveBatchEvictedAndFailed === 'function'
      ? t.archiveBatchEvictedAndFailed(evicted, failed)
      : t.archiveRetentionBatchRemoved(evicted);
  } else if (evicted === 1) {
    settingsToast = t.archiveRetentionRemoved;
  } else if (evicted > 1) {
    settingsToast = t.archiveRetentionBatchRemoved(evicted);
  } else if (failed > 0) {
    settingsToast = t.sessionBatchFailed(failed);
  }
  return { archiveToast: succeeded > 0, settingsToast };
}

export { archiveBatchNotice, runSessionBatch, sessionRoute };
