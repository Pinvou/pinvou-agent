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
  // PR #1025 评审 P2:归档操作可能以「保留策略淘汰」收场(bridge 返回 'evicted'
  // 而非 true)。它既不是失败也不该点亮指向已收纳列表的 toast,单独计数让调用
  // 方区分呈现。
  const evicted = settled.filter(result => result.status === 'fulfilled' && result.value === 'evicted').length;
  return {
    total: settled.length,
    succeeded: settled.length - failed - evicted,
    failed,
    evicted,
  };
}

export { runSessionBatch, sessionRoute };
