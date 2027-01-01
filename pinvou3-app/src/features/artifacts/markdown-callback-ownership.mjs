// 保存/重读回调的归属核对（2026-11-28 评审 P2-① 第三轮）。
//
// 面板的三个提交点（保存/重读成功回调、artifactChange 观察者、读取故障
// 重试）在异步等待结束后都要核对「发起方是否仍是当前预览的所有者」，两把
// 钥匙缺一不可：
//
// - 编辑器会话号（liveSession）：面板每次装载预览（编辑器随 loading 重挂）
//   自增一次；会话号在编辑器挂载期间稳定，普通重渲染不改变它。同文件重开
//   与换文件都会开新会话，旧实例的迟到回调据此整体作废。同一会话内的普通
//   重渲染不产生新会话号，首次失败横幅、重试入口等合法结果不再被误伤——
//   旧实现按 ref 对象判断实例，而 useImperativeHandle 在依赖变化时会重建
//   ref.current（React imperativeHandleEffect：每次依赖变化都执行 create()
//   并覆盖 ref.current），面板每次渲染都更换 onSaved/onReloaded → saveNow →
//   句柄，在途结果在等待窗口内的任何重渲染后都会被误判成「换了实例」丢弃。
//
// - 选中文件的原始路径（livePath）：路径字符串逐字相等，不做大小写归一。
//   大小写敏感文件系统上，两份仅文件名大小写不同的文件是两个不同产物；
//   sameArtifactPath 的小写归一是给展示层查找（如按 preferredArtifactPath
//   定位产物）用的，不能当归属依据。同文件重开的会话核对之外补上路径
//   核对，sel 已清空（livePath 为 undefined）时一律不认账。
export const isOwnedByCurrentEditor = ({ callbackSession, liveSession, callbackPath, livePath }) =>
  callbackSession === liveSession && callbackPath === livePath;
