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

// round-12 M-F：路径形不敏感查找。登记/查找两侧的 path 字符串可能携带
// 不同「形」——artifact-tracker 对同名产物「新绝对路径替换旧相对路径」
// （write_file 跟踪相对路径、disk watcher 推绝对路径），全屏↔侧栏重挂
// 后重建的 sel 携带新形，逐字等值查找会漏掉旧形键下的草稿——恰在草稿
// 救援的目标场景（持续保存失败）丢草稿。匹配规则：`\`→`/` + 小写归一后
// 逐字相等，或一方以 `/另一方` 结尾（绝对形与同一文件的相对形互为后缀
// 关系——tracker 的替换语义正是这一对）。缓存是查找辅助，不是归属判定
// （归属仍用逐字等值，见 markdown-callback-ownership 的契约注释）。
const normalizeDraftPath = (path) => String(path || '').replaceAll('\\', '/').toLowerCase();

const sameDraftPath = (registered, requested) => {
  const a = normalizeDraftPath(registered);
  const b = normalizeDraftPath(requested);
  if (!a || !b) return false;
  return a === b || a.endsWith(`/${b}`) || b.endsWith(`/${a}`);
};

// 先逐字等值（快路径，语义不变），未命中再按后缀关系扫描——缓存帽 8，
// 扫描成本可忽略。
const peekMarkdownDraftRecord = (path) => {
  if (!path) return undefined;
  const exact = markdownDraftCache.get(path);
  if (exact) return { key: path, record: exact };
  for (const [key, record] of markdownDraftCache) {
    if (sameDraftPath(key, path)) {
      return { key, record };
    }
  }
  return undefined;
};

// 仅当登记时的磁盘基线仍与当前磁盘一致才可恢复；不一致说明面板关闭期间
// 发生过外部更新，作废并清除过期记录，返回 undefined（区分于空草稿 ''）。
// 作废删除必须落在实际命中的键上（形不敏感命中可能是另一形的键）。
const peekRestorableMarkdownDraft = (path, diskText) => {
  const found = peekMarkdownDraftRecord(path);
  if (!found) return;
  const { key, record } = found;
  if (record.baseline !== diskText) {
    markdownDraftCache.delete(key);
    return;
  }
  return record.text;
};

export {
  rememberMarkdownDraft,
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
};
