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
// 查找一律**逐字等值**（round-13 F-12）：round-12 M-F 的后缀关系回退
// （lowercase + `/` 锚定互为后缀）会把草稿绑到**别的文件**——缓存是
// 模块级全局、没有会话维度，`notes.md`（相对形）会命中一切以
// `/notes.md` 结尾的绝对键（任意会话/工作区），大小写变体文件在大小写
// 敏感文件系统上经小写折叠互相命中；基线巧合时把别人的未保存草稿恢复
// 进当前编辑器并由 1s 自动保存写进错误文件，基线不符时把别人唯一的
// 救援草稿当过期作废。路径形的迁移改在**换形发生点**做：
// migrateMarkdownDraftKey 由 artifact-tracker 的 rel→abs 替换与
// mergeHydratedArtifacts 的同型合并经
// `window.__PINVOU_MARKDOWN_DRAFT_REKEY__` 钩子调用（本模块被面板/编辑器
// 静态引用，装载即自注册——草稿只可能存在于面板装载过之后，钩子缺位时
// 无需救援，两个方向都自洽）。换形发生点天然知道「同一产物」这一归属
// 事实，跨文件误绑从根上消失；F-13 的换形后 stale 键幽灵（discard 逐字
// 删不掉旧形键、撤销被反复吞掉）也随之消失——键迁移后
// remember/discard/peek 三方回到同一逐字键。归属判定仍归
// markdown-callback-ownership（逐字等值契约注释不变）。
//
// 会话维度（PR #940 round-6 评审 P1）：Web 产物的 path 是工作区相对形，
// 两个会话可持有同名相对路径——仅按 path 做键会让第二个会话的 peek 删掉
// 第一个会话唯一的救援草稿（基线不符）或把它恢复进错误文件（基线巧合）。
// 相对形键一律加会话作用域（scope 前缀进键，两个会话的同名记录并存互不
// 可见）；桌面绝对路径全局唯一，保持旧 path-only 键不动（tracker 的
// rel→abs 换形契约与既有回归不受影响）。
//
// 归属令牌（PR #940 round-6 评审 P1）：编辑器实例登记草稿时携带 owner
// 令牌；卸载后的迟到结算只允许对自己登记的后继草稿做基线 CAS 交接
// （见 rebaseMarkdownDraftBaseline 的 owner 校验），绝不触碰新实例按同
// path 重写的记录。
//
// 上限只防极端堆积（逐键覆盖，正常至多几个 Markdown 产物在编辑）。
const MARKDOWN_DRAFT_CACHE_LIMIT = 8;
const markdownDraftCache = new Map();

// 桌面绝对路径（POSIX `/`、Windows 盘符/UNC）全局唯一；其余（Web 工作区
// 相对形）只有在所属会话内有意义，键必须带会话作用域。
const isAbsoluteArtifactPath = (path) =>
  /^[/\\]/.test(path) || /^[a-zA-Z]:[/\\]/.test(path) || /^\\\\/.test(path);

const markdownDraftCacheKey = (path, scope) => (
  scope && !isAbsoluteArtifactPath(String(path))
    ? `${scope}\u0000${path}`
    : path
);

const trimCacheOverflow = () => {
  while (markdownDraftCache.size > MARKDOWN_DRAFT_CACHE_LIMIT) {
    markdownDraftCache.delete(markdownDraftCache.keys().next().value);
  }
};

const rememberMarkdownDraft = (path, text, baseline, owner, scope) => {
  if (!path || typeof text !== 'string') return;
  const key = markdownDraftCacheKey(path, scope);
  markdownDraftCache.delete(key);
  markdownDraftCache.set(key, {
    text,
    baseline: typeof baseline === 'string' ? baseline : text,
    owner: owner || undefined,
  });
  trimCacheOverflow();
};

const discardMarkdownDraft = (path, scope) => {
  if (!path) return;
  markdownDraftCache.delete(markdownDraftCacheKey(path, scope));
};

// 未投影 DOM 编辑缓存（审阅 P2 @3c0a43d01 跟进）：懒转换器超时/不可用时，
// 只存在于 contenteditable 的输入无法投影成 markdown，导航又必须保持自由
// ——登记编辑器的原始 DOM 状态，重挂实例按 pendingHtml 还原并置未投影
// 标记，转换器就绪后由既有投影回调补投影并升级为普通草稿记录。
// baseline 对账与普通记录同一纪律：磁盘被外部更新即作废。
const rememberPendingHtmlDraft = (path, html, baseline, owner, scope) => {
  if (!path || typeof html !== 'string') return;
  const key = markdownDraftCacheKey(path, scope);
  markdownDraftCache.delete(key);
  markdownDraftCache.set(key, {
    text: typeof baseline === 'string' ? baseline : '',
    baseline: typeof baseline === 'string' ? baseline : '',
    pendingHtml: html,
    owner: owner || undefined,
  });
  trimCacheOverflow();
};

// Baseline CAS for save-confirmation settlement: after an in-flight save lands
// and advances disk content, a pendingHtml record in the cache may still carry
// the old baseline if unprojected DOM input arrived during the write window.
// Advance the baseline atomically only when the current baseline still equals
// expectedBaseline. A pendingHtml record keeps its text === baseline invariant
// (text advances to newBaseline too, with pendingHtml preserved verbatim); a
// plain markdown record keeps its text unchanged and updates only baseline.
// Do nothing if a newer instance has already rewritten or deleted the record,
// so a late stale settlement cannot overwrite a concurrent newer draft.
//
// Owner-checked handoff (PR #940 round-6 review P1): a settlement running
// after the editor unmounted passes the instance token; the CAS then also
// requires record.owner === owner, so the late settlement may only advance
// the successor draft its own instance registered — never a newer record
// another instance wrote under the same path.
const rebaseMarkdownDraftBaseline = (path, expectedBaseline, newBaseline, owner, scope) => {
  if (!path || typeof expectedBaseline !== 'string' || typeof newBaseline !== 'string') return false;
  const key = markdownDraftCacheKey(path, scope);
  const record = markdownDraftCache.get(key);
  if (!record || record.baseline !== expectedBaseline) return false;
  if (owner && record.owner !== owner) return false;
  markdownDraftCache.set(key, record.pendingHtml === undefined
    ? { ...record, baseline: newBaseline }
    : { ...record, text: newBaseline, baseline: newBaseline });
  return true;
};

const peekMarkdownDraftRecord = (path, scope) => {
  if (!path) return;
  const key = markdownDraftCacheKey(path, scope);
  const record = markdownDraftCache.get(key);
  return record ? { key, record } : undefined;
};

// 仅当登记时的磁盘基线仍与当前磁盘一致才可恢复；不一致说明面板关闭期间
// 发生过外部更新，作废并清除过期记录，返回 undefined（区分于空草稿 ''）。
const peekRestorableMarkdownDraft = (path, diskText, scope) => {
  const found = peekMarkdownDraftRecord(path, scope);
  if (!found) return;
  if (found.record.baseline !== diskText) {
    markdownDraftCache.delete(found.key);
    return;
  }
  return found.record.text;
};

// pendingHtml 半边（与 peekRestorableMarkdownDraft 同一基线对账；先调用
// text 半边时过期记录已删，这里自然返回 undefined）。
const peekRestorableMarkdownDraftHtml = (path, diskText, scope) => {
  const found = peekMarkdownDraftRecord(path, scope);
  if (!found) return;
  if (found.record.baseline !== diskText) {
    markdownDraftCache.delete(found.key);
    return;
  }
  return found.record.pendingHtml;
};

// round-13 F-12：路径形迁移（rel→abs 替换的换形发生点调用）。旧形键下
// 的记录整体搬到新形键；新形键已有记录时以新形为准（重挂后的编辑器在
// 新形下登记的是当前会话的最新草稿）。任一端缺省或两端相同则不动。
// scope（PR #940 round-6）只影响相对形的键计算；桌面换形发生点（绝对
// 目标形）保持逐字不动。
const migrateMarkdownDraftKey = (fromPath, toPath, scope) => {
  if (!fromPath || !toPath || fromPath === toPath) return;
  const fromKey = markdownDraftCacheKey(fromPath, scope);
  const toKey = markdownDraftCacheKey(toPath, scope);
  const record = markdownDraftCache.get(fromKey);
  if (!record) return;
  markdownDraftCache.delete(fromKey);
  if (!markdownDraftCache.has(toKey)) {
    markdownDraftCache.set(toKey, record);
    trimCacheOverflow();
  }
};

// 换形发生点钩子（artifact-tracker 的 trackArtifact 与 shared 的
// mergeHydratedArtifacts 调用）。本模块被面板/编辑器静态引用——草稿
// 存在的唯一前提正是面板装载过，装载即注册，因此钩子缺位 ⟺ 无草稿可
// 迁移，两个方向都自洽。
if (typeof window !== 'undefined') {
  window.__PINVOU_MARKDOWN_DRAFT_REKEY__ = migrateMarkdownDraftKey;
}

export {
  rememberMarkdownDraft,
  rememberPendingHtmlDraft,
  rebaseMarkdownDraftBaseline,
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
  peekRestorableMarkdownDraftHtml,
  migrateMarkdownDraftKey,
};
