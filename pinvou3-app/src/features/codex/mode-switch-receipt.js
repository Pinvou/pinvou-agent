// Mode 切换失败回执的三臂判别（Code 视图）纯逻辑。契约与主 chat 车道
// shared/bridge-shared-helpers.js 的 `handleModeSwitchFailure` 对齐（评审
// item 3）：mode 命令的后端 Err 只有两类——(a) 写入**之前**的拒绝
// （`ensure_mode_target_session` 的会话校验 / store.load 失败，如点击与会
// 命令执行之间会话被并发删除），(b) 内存写入**之后**的引擎热同步失败
// （`sync_engine_safety_posture`）。而 `get_mode_state` 对缺失会话永不
// Err（返回 resolved 默认兜底），所以「命令失败 + 重读成功」不足以证明
// 切换已生效——只有回读值**离开切换前档位**才证明写已落地；回读不变时
// （同档请求或写前拒绝）一律按普通失败回执渲染，绝不声称"已生效"。
// 事实源在后端；这里只放判别，供 CodexAcpView 与测试共用。

/// 判别结果（渲染臂）：
/// - 'rejected'   写前拒绝实证（requested ≠ preMode 且回读仍为 preMode）
/// - 'effective'  写已落地、仅热同步失败（回读 == requested）→ 唯一允许渲染
///                "已生效但同步失败"回执（durabilityNotice）的臂
/// - 'ambiguous'  回读无法归因于本切换（回读不变，或回读是第三档位——那是
///                另一次切换的落地，与本失败无关；JensenChen28 10:52Z P2：
///                旧臂对任何 ≠ preMode 的回读都声称 effective，会把被拒目标
///                记功到别人的切换上）→ 保守普通失败回执（不声称已生效）
/// - 'unanchored' 无锚点面（芯片归属检查失败 / preMode 或 target 缺失）→
///                保守普通失败回执
export function classifySwitchFailure(preMode, requestedMode, effectiveMode) {
  if (preMode == null || requestedMode == null) return 'unanchored';
  if (effectiveMode == null) return 'ambiguous';
  if (requestedMode !== preMode && effectiveMode === preMode) return 'rejected';
  if (requestedMode !== preMode && effectiveMode === requestedMode) return 'effective';
  return 'ambiguous';
}
