// Markdown 重读控制器（2026-11-27 评审 P2；2026-11-28 评审 P2-②⑤ 深化；
// 同日评审 P2-①② 第二轮再深化）。
//
// 把 EditableMarkdownPreview.reloadFromDisk 的异步流程抽成与 React 解耦的
// 状态机，两个异步等待（读文本、取元信息）窗口内的竞态在这里集中裁决：
// - 入口即脏（草稿 ≠ 已保存基线，或存在仅存于编辑区、尚未转成 Markdown 的
//   输入）不做重读——除非 force；
// - 代际令牌（P2-②）：通过入口检查、真正启动读取的每一轮自增一代。令牌
//   存放在调用方（编辑器实例）持有的稳定槽里（generationRef，P2-① 第二
//   轮）：面板每次渲染都会创建新的重读回调，编辑器随之更换控制器实例，
//   闭包内的代际会跟着重置失效；槽随编辑器实例存续，跨重渲的所有控制器
//   按同一代际排序，换文件（当前选择变化）时由编辑器推进一步作废旧选择
//   的在途读取。路径与干净状态核对只能判断「值是否过期」，约束不了
//   「同一文件两次读取的先后」——先开始、后完成的读取不得覆盖其间已采用
//   的结果，提交点由代际共同约束；入口即被拒绝的调用没有在途读取，不计代；
// - 保存版本核对（P2-② 第二轮）：读取已取得旧正文、还在等元信息的窗口内
//   用户可能完成一次保存——编辑器随之重新变干净，位置与脏检查全部通过，
//   旧正文却会把刚保存的内容从界面上撤回、下一次编辑从旧文本开始。保存
//   基线每次推进（保存提交、换文件重挂）都由编辑器推进保存版本号，提交
//   前核对窗口内是否变化，变化即按 'stale' 作废（编辑器已持有更新的内容，
//   这轮读取无关紧要，横幅保持原状，后续事件会触发新一轮重读）；
// - 文件通知序号核对（2026-11-28 评审 P2）：等待窗口内出现过更新的磁盘
//   通知时，即使该通知因脏稿没有发起新一轮读取（入口早退不推进代际，
//   代际与保存版本核对都发现不了它），已取得旧正文、还在等元信息的读取
//   也已过期——磁盘真相已推进到从未读到的内容，采用旧结果会用旧正文
//   顶掉磁盘更新并清掉较新的冲突横幅。通知序号由面板登记（命中当前
//   文件的通知，无论是否成功发起重读），经编辑器以 notifySeqRef 注入；
//   提交前序号推进即按 'stale' 作废，横幅保持早退通知已呈现的状态。
//   未提供 notifySeqRef 时（无通知通道的调用方）跳过核对，行为不变。
// - 写入在飞核对（CR 6102416659 P2）：保存写入已发出、尚未确认（成败未
//   知）时，读取拿到的正文可能已是这次写入落盘的内容，而撤回编辑可以让
//   草稿回到基线、位置与脏检查全部通过——提交点若不核对，写入内容盖回
//   编辑区，随后的写入确认结算又按「草稿已落定」清掉草稿缓存，撤回内容
//   从编辑状态与缓存中双双被替换。提交点核对编辑器注入的 writeInFlight
//   （写入发出→确认窗口），在飞即按 'stale' 作废，横幅保持原状（读取故
//   障横幅与就地重试入口不被顶掉）；写入确认后保存版本已推进，由保存版
//   本核对接管。标记只覆盖「发出→确认」：写入确认与保存收尾结算之间的
//   重读采用语义由 settleMarkdownSaveOutcome 的交付核对定义，不在本核对
//   的封锁范围。
// - 两个等待都结束之后、替换内容之前最后一次核对「当前文件」与「当前草稿」：
//   等待窗口内用户可能已输入（含未投影的编辑区输入），文件也可能已切换；
// - 读取故障一律返回 'read_failed'（P2-⑤）：读失败没有「保存」语义，等待
//   窗口内落地的未保存编辑保持自身的脏状态（由草稿流程呈现），不被读故障
//   改写成「保存失败」或外部更新冲突。
//
// 返回契约见 markdown-reload-result.mjs。
export const createMarkdownReload = ({
  readText,
  fetchInfo,
  snapshot,
  adopt,
  fallbackInfo = null,
  // 代际令牌槽：{ current: number } 形状的稳定引用（编辑器的 useRef），
  // 随编辑器实例存续；缺省退化为工厂内槽（供直接调用工厂的测试使用）。
  generationRef,
  // 文件通知序号槽：{ current: number } 形状的稳定引用（面板的 useRef），
  // 记录命中当前文件的最新磁盘更新通知序号——无论该通知是否成功发起新
  // 一轮读取（脏稿早退的通知同样推进）。缺省（未提供）跳过序号核对。
  notifySeqRef,
}) => {
  const generation = generationRef || { current: 0 };
  return async function reloadFromDisk({ force = false } = {}) {
    const before = snapshot();
    if (!before.path || !before.canRead) return false;
    if (!force && (before.domPending || before.dirty)) return false;
    const gen = ++generation.current;
    // 读取发起时刻已知的最新通知序号：之后的每个命中通知（含未能发起
    // 读取的）都使本轮结果过期。
    const notifySeqAtStart = notifySeqRef ? notifySeqRef.current : null;
    try {
      const text = await readText(before.path);
      let info = fallbackInfo;
      try {
        info = (await fetchInfo(before.path)) || fallbackInfo;
      } catch {
        info = fallbackInfo;
      }
      // 两个异步等待都结束后、替换内容前的最后核对：当前文件已切换 → 本次
      // 重读作废（'stale'，横幅保持原状）；已有更新的重读在途/已采用 → 同样
      // 作废；窗口内发生保存提交（保存版本推进）→ 读到的正文已过期，同样
      // 作废，绝不把刚保存的内容从界面上撤回；保存写入仍在飞（已发出、未
      // 确认，CR 6102416659 P2）→ 读到的正文可能是这次写入已落盘的内容而
      // 撤回编辑又让脏检查通过，同样作废——绝不把写入内容盖回编辑区、再由
      // 随后的写入结算清掉撤回草稿；窗口内出现过更新的磁盘通知（含因脏稿
      // 未发起读取的）→ 读到的正文已过期，同样作废；草稿已变脏（含
      // domPending 的编辑区输入）→ 编辑冲突（false），绝不覆盖未保存输入。
      if (gen !== generation.current) return 'stale';
      const now = snapshot();
      if (now.path !== before.path) return 'stale';
      if (now.savedVersion !== before.savedVersion) return 'stale';
      // 写入在飞核对在脏检查之前：在飞期间磁盘真相未定，冲突判定（false →
      // 「外部更新未应用」横幅）与事实同样无关，且会把读取故障横幅连同就地
      // 重试入口一起顶掉——按 'stale' 让位，横幅保持原状，写入结算后的下一
      // 轮读取由保存版本核对裁决。
      if (now.writeInFlight) return 'stale';
      if (notifySeqRef && notifySeqAtStart != null && notifySeqRef.current !== notifySeqAtStart) return 'stale';
      if (now.domPending || now.dirty) return false;
      adopt(text || '', info);
      return true;
    } catch {
      // 读取故障（P2-⑤）：统一按 'read_failed' 交调用方呈现重试入口，不再
      // 按编辑器是否脏分流。作废代际、已切换文件与窗口内保存提交同样静默
      // 让位——这轮读取已与编辑器持有的内容无关。round-12 L14-2：通知序
      // 号核对与成功路径同构——重试读取在飞时来了更新的磁盘通知（脏稿早
      // 退的那条），故障返回不得顶掉面板刚呈现的「外部更新未应用」冲突
      // 横幅；按 'stale' 让位，横幅保持原状。
      if (gen !== generation.current) return 'stale';
      const now = snapshot();
      if (now.path !== before.path) return 'stale';
      if (now.savedVersion !== before.savedVersion) return 'stale';
      if (notifySeqRef && notifySeqAtStart != null && notifySeqRef.current !== notifySeqAtStart) return 'stale';
      return 'read_failed';
    }
  };
};
