// Save-confirmation plan.
//
// writeArtifactText persists the content snapshot taken when the save started;
// during the write wait the user may have typed more: either the draft advanced
// (latestDraft != persisted text) or only unprojected editor input remains
// (pendingDomEdit). Save confirmation must handle the two separately:
// - Draft settled (this write covered the current draft and no unprojected input):
//   clear the draft cache, show "saved", and redraw the editor with the saved
//   content (which also replays lazy languages);
// - Draft advanced: keep the newer edits and dirty state — do not clear the cache
//   (re-record it against the just-persisted content as baseline instead), do not
//   show "saved", and never redraw the editor — redrawing stale text when an old
//   save completes would erase what the user is typing from the DOM, and the next
//   projection of continued typing would then overwrite the newer draft in cache;
// - Unprojected DOM input only: likewise keep the dirty state and skip redraw,
//   but advance the cache baseline to the content just persisted (the caller runs
//   a baseline-only CAS preserving pendingHtml, and the turndown-ready callback
//   finishes projection).
//
// Pure and decoupled from React: takes the two state flags at save confirmation
// and returns the four-way action plan.
export const planMarkdownSaveConfirmation = ({ draftAdvanced, domPending }) => {
  const advanced = !!draftAdvanced;
  const pending = !!domPending;
  return {
    // 草稿与磁盘一致：本次保存确实覆盖了「当前」草稿 → 缓存可清。
    draftSettled: !advanced && !pending,
    // Either an advanced draft or unprojected DOM input requires rebasing the
    // cache baseline to the content just persisted.
    rebaseDraft: advanced || pending,
    // 旧文本重绘只允许发生在草稿已落定时。
    redraw: !advanced && !pending,
    // 有新输入（含未投影）时保持未保存态，绝不呈现「已保存」。
    saveState: advanced || pending ? 'dirty' : 'saved',
  };
};

// flush 返回值语义（2026-11-28 评审 P2-③ 第二轮）。
//
// flush（关闭/切换前的兜底保存）的写入同样只覆盖发起那一刻的快照：写入
// 等待窗口内继续输入时，最新草稿并未落盘。关闭/切换以 flush 的返回值为
// 准继续——报告成功却留着未保存草稿，用户会离开还能呈现失败的编辑器，
// 卸载后的兜底保存一旦失败就无人看见。因此 flush 只有在「本轮写入确成且
// 当前草稿已落定（未推进、无未投影输入）」时才能报告成功，判定复用上面
// 保存确认的落定口径。
export const isMarkdownFlushSettled = ({ saveOk, draftAdvanced, domPending }) =>
  !!saveOk && planMarkdownSaveConfirmation({ draftAdvanced, domPending }).draftSettled;

// 结算时的草稿缓存清退许可（2026-11-28 评审 P2-② 第三轮）。
//
// 旧结算口径只比较编辑器自己的草稿（plan.draftSettled），不问这个编辑器
// 实例是否还是该路径的活动所有者。布局切换（侧栏↔全屏）是双实例条件渲
// 染：旧实例的在途保存若在新实例装载、用户续写之后才结算，按路径清缓存
// 就会把新实例的新稿一并清掉；新稿随后保存失败时，再次切换重挂可能因基
// 线已被旧写入推进的磁盘甩开而被 peek 淘汰。因此清退必须同时满足：这次
// 写入确已落定「当前」草稿，且编辑器仍是挂载中的活动实例。卸载后的迟到
// 结算跳过清退没有副作用——它自己留下的缓存记录若已过期，peek 的磁盘基
// 线对账自会淘汰。
export const mayDiscardMarkdownDraft = ({ draftSettled, editorMounted }) =>
  !!draftSettled && !!editorMounted;

// 保存收尾的交付结算（2026-11-28 评审 第六轮 P2：旧保存收尾会撤销同一
// Markdown 较新重读的状态）。
//
// 写入确认推进保存版本之后、保存侧元信息返回之前，同文件的外部更新可以
// 先完成一轮重读：成功采用（编辑器基线与面板已随新磁盘内容更新），或读
// 取故障（面板呈现读取故障横幅与就地重试入口）；重读也可能仍在途——它
// 带着写入确认之后的快照，提交核对不受本轮保存影响，随后会按新磁盘内容
// 落地。这轮保存的收尾若照常回填面板与缓存，会：
// - 用旧保存快照顶掉已采用的新重读正文与元信息——编辑器正文保持新内容，
//   界面却误报「未保存」（草稿以旧快照为参照被判成「已推进」），面板正
//   文与元信息退回旧保存结果；
// - 清掉读取故障横幅，抹掉那轮重读的就地重试入口；
// - 把缓存基线续记回旧保存快照，而磁盘真相已随重读推进。
// 因此收尾分两层处置：
// - 编辑器自身的保存语义（「已保存/未保存」呈现、落定后重绘、落定清缓
//   存）照常结算，但落定口径以「活动已保存基线」为参照（与 flush 同口
//   径）：重读采用后基线即磁盘真相，不再拿本次落盘快照当参照；
// - 面板回填与缓存续记（rebase）以「写入确认以来没有新重读启动」为交付
//   前提——有新重读时磁盘真相由重读侧上报（成功走 onReloaded，失败走读
//   取故障横幅），旧保存快照不再是磁盘真相，让位即可；重绘对象改为当前
//   落定草稿（由调用方传 latestDraftRef），对已采用内容幂等。
export const settleMarkdownSaveOutcome = ({ draftAdvanced, domPending, reloadedSinceWrite }) => {
  const plan = planMarkdownSaveConfirmation({ draftAdvanced, domPending });
  const isSuperseded = !!reloadedSinceWrite;
  return {
    ...plan,
    deliverToPanel: !isSuperseded,
    rebaseDraft: plan.rebaseDraft && !isSuperseded,
  };
};
