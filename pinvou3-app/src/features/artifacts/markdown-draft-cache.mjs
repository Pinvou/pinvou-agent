// 未保存 Markdown 草稿缓存（2026-11-27 评审 P2）。
//
// 全屏↔侧栏是 ChatView 的双实例条件渲染：切换即把面板连同编辑器成对卸载
// 重挂，卸载兜底保存遇持续失败（如大小拒绝）时草稿救不回。这里按 path
// 登记最近一次未落盘草稿，重挂的面板经 peekRestorableMarkdownDraft 恢复。
//
// 记录形状是 { text, baseline }：`text` 为未落盘草稿；`baseline` 为草稿
// 产生时编辑器最后确认的磁盘基线。恢复前用 baseline 与当前磁盘内容对账——
// 面板关闭期间文件被外部更新（或被其它路径写回）即作废记录，绝不用旧草稿
// 盖住更新的磁盘。干净预览不登记：基线==磁盘==草稿的记录没有「未保存」
// 语义，登记会让重开面板显示过期版本。
//
// 上限只防极端堆积（逐 path 覆盖，正常至多几个 Markdown 产物在编辑）。
const MARKDOWN_DRAFT_CACHE_LIMIT = 8;
const markdownDraftCache = new Map();

const rememberMarkdownDraft = (path, text, baseline) => {
  if (!path || typeof text !== 'string') return;
  markdownDraftCache.delete(path);
  markdownDraftCache.set(path, {
    text,
    baseline: typeof baseline === 'string' ? baseline : text,
  });
  while (markdownDraftCache.size > MARKDOWN_DRAFT_CACHE_LIMIT) {
    markdownDraftCache.delete(markdownDraftCache.keys().next().value);
  }
};

const discardMarkdownDraft = (path) => {
  if (!path) return;
  markdownDraftCache.delete(path);
};

const peekMarkdownDraftRecord = (path) => (
  path && markdownDraftCache.has(path) ? markdownDraftCache.get(path) : undefined
);

// 仅当登记时的磁盘基线仍与当前磁盘一致才可恢复；不一致说明面板关闭期间
// 发生过外部更新，作废并清除过期记录，返回 undefined（区分于空草稿 ''）。
const peekRestorableMarkdownDraft = (path, diskText) => {
  const record = peekMarkdownDraftRecord(path);
  if (!record) return undefined;
  if (record.baseline !== diskText) {
    markdownDraftCache.delete(path);
    return undefined;
  }
  return record.text;
};

export {
  rememberMarkdownDraft,
  discardMarkdownDraft,
  peekMarkdownDraftRecord,
  peekRestorableMarkdownDraft,
};
