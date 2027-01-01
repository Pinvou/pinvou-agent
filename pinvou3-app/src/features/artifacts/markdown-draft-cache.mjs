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
// Session dimension (PR #940 round-6 review P1): a web artifact's path is
// workspace-relative, so two sessions can hold the same relative path —
// keying by path alone would let the second session's peek delete the first
// session's only rescue draft (baseline mismatch) or restore it into the
// wrong file (baseline coincidence). Relative-form keys are always scoped to
// the owning session (the scope prefix goes into the key, so same-named
// records of two sessions coexist without seeing each other); desktop
// absolute paths are globally unique and keep the legacy path-only keys (the
// tracker's rel→abs rekey contract and existing regressions are unaffected).
//
// Owner token (PR #940 round-6 review P1): an editor instance registers its
// draft with an owner token; a late settlement after unmount may only hand a
// fresh baseline to the successor draft it registered itself (see the owner
// check in rebaseMarkdownDraftBaseline) and never touches a record a newer
// instance rewrote under the same path.
//
// The limit only guards against extreme accumulation (per-key overwrite; in
// normal use at most a few Markdown artifacts are being edited at once).
const MARKDOWN_DRAFT_CACHE_LIMIT = 8;
const markdownDraftCache = new Map();

// Desktop absolute paths (POSIX `/`, Windows drive/UNC) are globally unique;
// the rest (web workspace-relative forms) are only meaningful within their
// owning session, so the key must carry the session scope.
const isAbsoluteArtifactPath = (path) =>
  /^[/\\]/.test(path) || /^[a-zA-Z]:[/\\]/.test(path);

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
// scope (PR #940 round-6) only affects the key computation for relative
// forms; the production rekey sites (artifact-tracker and
// mergeHydratedArtifacts, both absolute target forms) stay verbatim
// untouched and pass no scope today. The scoped form is a dormant surface
// kept for web relative-form moves — no open-tree caller passes a scope
// yet; the F2 regression in fix940_md_draft_baseline.test.mjs pins the
// scoped-rekey semantics so a web caller can adopt it without reshaping
// the hook.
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
  peekMarkdownDraftRecord,
  peekRestorableMarkdownDraft,
  peekRestorableMarkdownDraftHtml,
  migrateMarkdownDraftKey,
};
