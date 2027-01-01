// reloadFromDisk 返回值的横幅映射（2026-11-27 评审 P2；2026-11-28 P2-⑤）。
//
// EditableMarkdownPreview.reloadFromDisk 的返回契约：
// - `true`         重读成功并已应用 → 清除外部更新横幅；
// - `false`        编辑冲突（草稿脏，或存在仅存于编辑区、尚未转成 Markdown
//                  的输入）→ 呈现「外部更新未应用」冲突横幅；
// - `'read_failed'` 读取故障（无论编辑器当时是否干净——读取失败没有「保存」
//                  语义，也不把等待窗口内落地的未保存编辑误标成冲突）→
//                  呈现读取故障横幅并保留就地重试入口；
// - `'stale'`      等待窗口内当前文件已切换，或已有更新的重读在途/已采用
//                  （代际落后）→ 本次重读作废，横幅保持原状。
//
// 修复前调用方用 `ok ? ... : ...` 先判真假——`'read_failed'` 是真值字符串，
// 读取故障反而清掉横幅，用户看到旧预览且无法在当前面板重试。映射必须
// 逐值相等比较，禁止真值短路。
export const mapMarkdownReloadResult = (result) => {
  if (result === true) return 'clear';
  if (result === 'read_failed') return 'read_failed';
  if (result === false) return 'modified';
  return 'keep';
};
