// 冷加载窗口的界限等待策略（审阅 P2）：输入已落在 contentEditable DOM、
// 懒转换器（turndown 动态 import）尚未就绪时，saveNow 既无法投影也无法
// 登记草稿缓存；直接返回 false 会让 Close/全屏的尽力 flush 落空并卸载编辑
// 器，只存在于旧实例的输入丢失。此 helper 在真实就绪 promise 与固定上限
// 之间取先到者：就绪 → saveNow 沿常规路径投影/缓存/落盘（turndown 就绪
// 回调自带补投影与按磁盘基线的缓存登记）；超时 → 如实报告未保存，导航
// 不被困守（与全屏退出不困守保存闸门同一口径）。import 失败（promise 以
// null 结算）按「已结算」返回，调用方随后仍以 turndownRef 的实际可用性
// 为准，不会误报已保存。
export const TURNDOWN_READY_WAIT_MS = 2000;

export async function waitTurndownReady(turndownReady, waitMs = TURNDOWN_READY_WAIT_MS) {
  if (!turndownReady) return false;
  let timerId;
  try {
    const outcome = await Promise.race([
      turndownReady.then(() => 'ready', () => 'ready'),
      new Promise((resolve) => {
        timerId = setTimeout(() => resolve('timeout'), waitMs);
      }),
    ]);
    return outcome === 'ready';
  } finally {
    clearTimeout(timerId);
  }
}
