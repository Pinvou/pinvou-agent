// 原生车道会话 checkpoint / 回退的视图侧状态与纯逻辑（工作模式 + 原生 code 共用）。
//
// Rust 侧（features/code_checkpoints + app/commands/checkpoints）在每个用户消息
// （turn）开始时对执行根打快照并记录 turn 序号（1-based）；本模块把快照对齐到
// 原生车道时间线的 turn 边界，提供「回退到第 N 轮」入口的变体判定与 diff 摘要
// 解析（确认弹窗预览）。
//
// 对齐规则：投影 turns 中带 userItem 的用户 turn 按出现顺序计序号（经
// turnHasUserText 的同款口径跳过），与 Rust count_user_turns（底座 era 口径
// user_turn_prompt_indices 剔除步数预算通知）一一对应；preamble/系统项不占
// 序号。turn N+1 有 Turn 快照 → 该边界入口为「回退到第 N 轮」（文件+对话）；
// 快照缺失（LRU 淘汰/当时快照失败）→ 「仅回退对话」变体（conversationOnly）。
// 快照创建失败的 turn 只是入口变体不同，不会错位——回退前的 diff 预览展示的
// 始终是真实差异。

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { invokeTauri as invoke } from '../../platform/tauri/client.js';
import { canInvoke } from '../../shared/platform.js';
import { turnHasUserText } from './deepseek-conversation.js';

/**
 * checkpoint 列表 → Map<turnNumber, checkpoint>。
 * turn 缺失（计数失败）的条目不参与对齐；同一 turn 取先创建者（turn 快照），
 * 回滚点（turn=None 的 preRestore）不占位。全部缺序号时不做顺序兜底：
 * 后端 resolve_rewind_plan 只认 turn 号对得上的 Turn 条目，顺序对齐出的入口
 * 承诺「文件+对话回退」必被后端拒绝——退回空 map，边界全部走「仅回退对话」
 * 变体（诚实且可用）。
 *
 * 已知残留（first-wins 检索）：含「用户粘贴的压缩摘要头」的 post-provenance
 * 历史里，前端跳过粘贴头轮次而后端 era 计数包含它——点按粘贴头之后轮次的
 * 边界会解析到粘贴头那轮的快照，回退比点击点早一轮（恢复内容内部一致，
 * 但被静默丢弃的一轮可能含助手文件编辑）。fail-closed 臂（查不到快照 →
 * conversationOnly、undo 计数不符 → 禁用）与根治方向（后端下发序号）见
 * src-tauri app/commands/checkpoints.rs 的同题披露。
 */
export function checkpointMapByTurn(checkpoints) {
  const map = new Map();
  for (const checkpoint of checkpoints || []) {
    const turn = Number.isSafeInteger(checkpoint?.turn) && checkpoint.turn > 0
      ? checkpoint.turn
      : null;
    if (turn === null) continue;
    if (!map.has(turn)) map.set(turn, checkpoint);
  }
  return map;
}

/** diff changes 清单 → 按状态计数的摘要（确认弹窗「将撤销的变更」）。 */
export function summarizeCheckpointChanges(changes) {
  const summary = { added: 0, modified: 0, deleted: 0, renamed: 0, copied: 0, other: 0, total: 0 };
  for (const change of changes || []) {
    if (!change || typeof change !== 'object') continue;
    const status = typeof change.status === 'string' ? change.status : 'other';
    if (Object.prototype.hasOwnProperty.call(summary, status) && status !== 'total') {
      summary[status] += 1;
    } else {
      summary.other += 1;
    }
    summary.total += 1;
  }
  return summary;
}

/**
 * 时间线 turn 边界 → 回退入口（Map<turnId, entry>）。
 * entry = { keepTurns, checkpoint, conversationOnly }：
 * - keepTurns = 用户 turn 序号 - 1（「回退到第 N 轮」= 恢复第 N+1 轮快照 + 对话
 *   截断到第 N 轮；第 1 个用户 turn 的边界 keepTurns=0，即清空全部）；
 * - 该边界对应的 Turn 快照存在 → conversationOnly=false（文件+对话一起回退）；
 *   快照缺失 → conversationOnly=true 的「仅回退对话」变体（设计 §5/§7）。
 * checkpoint 列表为空（系统无 git/快照全部失败）时整个会话不渲染入口（设计 §5）。
 *
 * 序号剔除（评审 M1）：userItem.frontendEcho 的 turn（卡片答案等前端-only 回显，
 * 不落盘、后端以 ToolResult 归入当前 turn）不占序号——否则其后所有入口序号 +1、
 * 最后一个必被后端 total_turns 预检拒绝。
 *
 * 计数调和门（评审 M2 / r21 M1）：backendUserTurns（list_checkpoints 从账本
 * 索引末条 Turn 快照派生——压缩收缩由后端收缩钩子作废同步）非空时，若时间线数出的用户 turn 总数与之不一致（如压缩后
 * 前端时间线保留全部气泡而后端已收缩为载体+摘要尾），序号↔后端 turn 的映射
 * 不再可靠——返回空 map 不渲染任何入口，把「错点成功」降级为诚实拒绝； durable
 * 重载后时间线按收缩后的 messages 重建（载体被投影过滤），两侧计数重新对齐
 * （注意：对齐的只是计数——checkpoint 身份仍是压缩前打的，身份级错位由
 * 设计文档 §12 记录为 v2 议题，durable 重载不修复身份）。
 *
 * busy 容忍（评审 r6 minor 9）：发送在途时前端时间线已含乐观用户气泡，而后端
 * 计数要等消息落盘才 +1——恰差 1 属期望状态，不触发拒绝（busy→false 边沿
 * refreshKey 会重拉收紧到精确比对），避免每轮发送期间入口整体消失。
 *
 * committed-steer 容忍（评审 r24 M4）：steer 提交后是真实用户气泡（durable
 * 重载经 markSteered 重建，时间线序号计入），但后端不打 Turn 快照、ledger
 * 计数要等下一次快照才包含它——快照之后提交的 steer（ordinal >
 * backendUserTurns 的 steeredMidTurn 气泡）造成恰差 steers 属期望状态，
 * 不触发拒绝；快照之前的 steer 已含在 ledger 计数内，仍精确比对（否则
 * r19-M1 类序号漂移会被掩盖）。宿主 turn 结束（busy→false）瞬间不再
 * 全部入口消失。
 */
/// r52 minor 7: mismatch-warn signature memo - the same signature warns once
/// (persistent renders no longer spam; a signature change means the gap's
/// cause changed and leaves a trace again).
let lastMismatchWarnSignature = null;

export function rewindEntriesByTurnId(turns, checkpoints, backendUserTurns, { busy = false } = {}) {
  const entries = new Map();
  const list = Array.isArray(checkpoints) ? checkpoints : [];
  if (!list.length) return entries;
  const byTurn = checkpointMapByTurn(list);
  let ordinal = 0;
  let steeredBeyondBackend = 0;
  for (const turn of turns || []) {
    // 纯图片 turn 不占序号：Rust rewind_to_turn 用底座 era 口径
    // （user_turn_prompt_indices 剔除步数预算通知，Editable 分类）计 turn，
    // 与 fork 同口径；前端不跳过会把「第 N 轮」整体错位（turnHasUserText
    // 详见投影模块）。
    if (!turn || turn.id == null || !turnHasUserText(turn)) continue;
    // 前端回显（卡片答案的 frontendEcho）不是后端 turn：其 ToolResult 形态
    // 不计入 count_user_turns，占序号会让 chip 之后整体 +1（评审 r5 序数完整性）。
    if (turn.userItem && turn.userItem.frontendEcho) continue;
    // 引擎 <context_update> 运行时消息并入（forkTurnEntries.js 同款）：后端
    // era 口径计边界而投影层不产生 turn，bridge 层随用户气泡下发计数。
    ordinal += 1 + ((turn.userItem && turn.userItem.runtimeContextUpdatesBefore) || 0);
    if (turn.userItem && turn.userItem.steeredMidTurn && Number.isSafeInteger(backendUserTurns) && ordinal > backendUserTurns) {
      steeredBeyondBackend += 1;
    }
    const checkpoint = byTurn.get(ordinal) || null;
    entries.set(turn.id, {
      keepTurns: ordinal - 1,
      checkpoint,
      conversationOnly: !checkpoint,
    });
  }
  if (
    Number.isSafeInteger(backendUserTurns) &&
    backendUserTurns >= 0 &&
    ordinal !== backendUserTurns + steeredBeyondBackend
  ) {
    // r36 M1：尾部降级收紧为恰差 1 个最新缺失边界——且仅在 busy 在途时容忍
    // （发送期间的乐观用户气泡尚未落盘，后端计数慢恰一步）。idle 时一律精确
    // 比对：更大的缺口（压缩漂移、预算禁用累积）维持诚实拒绝，而非渲染
    // 不安全的仅对话 chip。压缩缺口的自愈不在本门：chat:compaction done 的
    // 真实收缩臂失效缓存 buffer（r39 M1），下次盘载重注水后两侧计数重新对齐。
    if (busy && ordinal === backendUserTurns + steeredBeyondBackend + 1) {
      return entries;
    }
    // r45 minor 8：诚实拒绝必须留下成因诊断——零日志时，未来谓词漂移与
    // 诚实拒绝在观测上不可区分（本轮评审点名的可观测性缺口）。dev 可见
    // 的 console.warn 不进用户 UI。
    // r52 minor 7 (review): while a mismatch persists every render fired
    // this warn (the log flood buried the diagnostic itself). Gated by an
    // input fingerprint: the same signature warns once; a signature change
    // (the gap's cause or magnitude changed) leaves a trace again.
    const mismatchSignature = `${ordinal}|${backendUserTurns}|${steeredBeyondBackend}|${busy}`;
    if (mismatchSignature !== lastMismatchWarnSignature) {
      lastMismatchWarnSignature = mismatchSignature;
      console.warn(
        "[checkpoints] rewind entries hidden: timeline/userTurns mismatch",
        JSON.stringify({ timelineTurns: ordinal, backendUserTurns, steeredBeyondBackend, busy }),
      );
    }
    return new Map();
  }
  return entries;
}

/**
 * checkpoint 列表的刷新键（修复联调 Bug A：列表加载竞态）。
 * 只看 turnCount 不够：新 turn 的 Turn 快照由 Rust 在 turn 开始时写入，发送
 * 瞬间（turnCount 变化）触发的拉取可能拿到不含该快照的旧列表，而 turn 完成
 * 不再改变 turnCount——没有 busy 边沿的话列表会一直停在旧值，该 turn 边界
 * 入口被 rewindEntriesByTurnId 误判为「仅回退对话」变体。busy true→false
 * （chat:done，含失败）时快照已落盘，此时键变化触发重拉，入口变体才收敛。
 */
export function checkpointRefreshKey({ turnCount, busy }) {
  return `${Number(turnCount) || 0}:${busy ? 'busy' : 'idle'}`;
}

/**
 * 回退结果 → 时间线内联提示文案（纯函数，copy 取 uiCodex）。
 * restoredCheckpoint 非空 = 文件已恢复且自动打了 PreRestore 回滚点（可反悔）；
 * degraded = 仅回退了对话。degraded 的两种成因由 conversationOnlyRequested
 * 区分：调用方显式选择仅回退对话（工作模式取消勾选「同时回退工作区文件」）
 * → rewindNoticeConversationOnly（中性文案）；快照缺失自动降级（该轮本就没有
 * 快照）→ rewindNoticeDegraded（如实说明快照不可用）。hadCompaction：截断
 * 不清 system_prompt，回退后模型上下文可能仍带着描述被截轮次的压缩摘要——
 * 在基础提示后如实追加，不替换。
 */
// r24 minor 24：undo 结果正文（回滚点/仅对话两态）原本在 RewindChip 与
// RewindDialogs 各有一份逐字重复——提升到共享层单份维护。
export function rewindUndoBodyText(copy, state) {
  return state?.checkpointId
    ? copy.rewindUndoBody(state.rewoundTurns)
    : copy.rewindUndoBodyConversationOnly(state.rewoundTurns);
}

export function rewindNoticeText(copy, result, keepTurns, conversationOnlyRequested = false) {
  // 分支保持与原嵌套三元逐字同序（restored → degraded → 仅对话），只把嵌套
  // 展开成 if/else：unicorn/no-unnecessary-nested-ternary 在 lint:ui 里报错。
  let base;
  if (result?.restoredCheckpoint) {
    base = copy.rewindNoticeRestored(keepTurns);
  } else if (result?.degraded) {
    base = conversationOnlyRequested ? copy.rewindNoticeConversationOnly : copy.rewindNoticeDegraded;
  } else {
    base = copy.rewindNoticeConversationOnly;
  }
  return result?.hadCompaction ? `${base} ${copy.rewindNoticeCompaction}` : base;
}

/**
 * 「撤销回退」入口可见性（纯函数）：后端 rewind_undo_state 的可反悔语义
 * （sidecar 有备份 + 回退后未发新轮次/尾部未被编辑 + 绑定的回滚点仍在）
 * 已收敛为「非 null 即渲染」，这里只做形状校验。checkpointId 为 null 是
 * 合法的降级形态（仅对话回退的撤销只还原对话），文案由弹窗按此分流。
 */
export function rewindUndoAvailable(undoState) {
  return Boolean(
    undoState
      && typeof undoState === 'object'
      && Number.isSafeInteger(undoState.keptTurns)
      && Number.isSafeInteger(undoState.rewoundTurns)
      && undoState.rewoundTurns > 0,
  );
}

/**
 * 回退成功后的视图重载编排（修复联调 Bug B，依赖注入便于单测）。
 * 语义：engine 已被后端回收、磁盘对话已截断——调用方传入的 reload 走既有
 * 会话重载路径重注水（前端不自己维护截断）。无论 reload 成败都 bumpTick：
 * hydrate 可能已完成而重载尾部步骤失败/被并发守卫提前返回，lane 已是新内容
 * 时必须兜底触发重投影；reload 本身失败时错误返回给调用方如实上屏，不静默。
 * 「撤销回退」成功后复用同一编排（undo_last_rewind 同样重建 engine + 还原对话）。
 */
export async function reloadSessionAfterRewind({ reload, bumpTick }) {
  let error = null;
  try {
    await reload();
  } catch (err) {
    error = String(err && err.message ? err.message : err);
  } finally {
    bumpTick();
  }
  return { error };
}

/**
 * 会话级 checkpoint 状态：列表加载/刷新 + diff 预览缓存 + 可反悔状态。
 * `enabled` 由调用方门控（原生车道且已有 sessionId）；`refreshKey` 变化
 * 时重新拉取（调用方应使用 checkpointRefreshKey：turns 数 + busy 边沿），让新
 * turn 的回退入口及时出现并收敛为正确变体；undoState 与列表同节奏刷新（回退
 * 后/发新轮后可见性随之收敛）。回退编排（rewind_to_turn / undo_last_rewind）
 * 由视图层直接调用，成功后走既有 loadSession 重载，再调本 hook 的 refresh。
 */
export function useSessionCheckpoints({ sessionId, enabled, refreshKey }) {
  const [checkpoints, setCheckpoints] = useState([]);
  // 后端权威用户 turn 计数（list_checkpoints 响应携带；评审 M2 调和门）：
  // null = 后端未提供（旧响应/失败），调和门退化为不比对。
  const [userTurns, setUserTurns] = useState(null);
  const [previews, setPreviews] = useState({});
  const [undoState, setUndoState] = useState(null);
  const sessionRef = useRef(sessionId);
  sessionRef.current = sessionId;

  const refresh = useCallback(async () => {
    const id = sessionRef.current;
    // canInvoke 门（设计 §3 web 立场）：rewind 命令桌面专属，web 车道直接
    // 不渲染入口，不为每个 refreshKey 边沿发两个必被 access-policy 拒的请求。
    if (!id || !enabled || !canInvoke('list_checkpoints')) {
      setCheckpoints([]);
      setUserTurns(null);
      setPreviews({});
      setUndoState(null);
      return;
    }
    try {
      const payload = await invoke('list_checkpoints', { sessionId: id });
      if (sessionRef.current === id) {
        // 响应体 r5 起为 { checkpoints, userTurns }；数组形态兜底仅为容错。
        const list = Array.isArray(payload)
          ? payload
          : (Array.isArray(payload?.checkpoints) ? payload.checkpoints : []);
        const backendTurns = Number.isSafeInteger(payload?.userTurns) ? payload.userTurns : null;
        setCheckpoints(list);
        setUserTurns(backendTurns);
      }
    } catch {
      // 列表失败（会话被删/索引损坏/非原生车道）不打扰主流程：该会话没有回退入口。
      // userTurns 一并复位：陈旧的后端计数对着新时间线比对会产生假拒绝。
      if (sessionRef.current === id) {
        setCheckpoints([]);
        setUserTurns(null);
      }
    }
    try {
      const state = await invoke('rewind_undo_state', { sessionId: id });
      if (sessionRef.current === id) {
        setUndoState(rewindUndoAvailable(state) ? state : null);
      }
    } catch {
      // 瞬时查询失败（relay 抖动等）保留旧状态：置 null 会让打开中的撤销确认
      // 弹窗被复位 effect 静默关掉。真正的「不可反悔」由后端返回 null 表达，
      // 不走这条错误路径。
    }
  }, [enabled]);

  // 预览缓存只随会话切换清空：refreshKey（turns/busy 复合键）变化时若一并清空，
  // 打开中的确认弹窗会在 busy 边沿/后台投影变化后丢失 previewState 且不再重拉，
  // 「将撤销的变更」区域变空白。快照内容的时效由「每次开弹窗都重拉」保证
  // （openRewindDialog → preview），与列表刷新解耦。
  // 会话切换瞬间同步清空列表/可反悔状态：否则旧会话的 checkpoints 会在新 fetch
  // 返回前对齐到新会话的 turns 上，入口变体短暂错判（可点击但 preview 必败）。
  // r25 minor 6：useLayoutEffect 在提交前清空——post-commit 的 useEffect 会让
  // 一次 commit 先用旧会话列表对新会话时间线做调和（r24 M4 的 steer 容忍
  // 恰好可能放行该错位对齐）。
  const previewSessionRef = useRef(sessionId);
  useLayoutEffect(() => {
    if (previewSessionRef.current !== sessionId) {
      previewSessionRef.current = sessionId;
      setPreviews({});
      setCheckpoints([]);
      setUserTurns(null);
      setUndoState(null);
    }
  }, [sessionId]);

  useEffect(() => {
    // refreshKey 为 turnCount:busy 复合键（见 checkpointRefreshKey），变化即重拉
    // 列表与可反悔状态；预览缓存不受影响（见上）。
    refresh();
  }, [sessionId, enabled, refreshKey, refresh]);

  // 懒加载某 checkpoint 的 diff 预览（缓存只随 sessionId 切换失效；refreshKey
  // 边沿不清缓存，快照时效由「每次开弹窗都重拉」保证）。
  const preview = useCallback(async (checkpointId) => {
    const id = sessionRef.current;
    if (!id || !canInvoke('checkpoint_diff')) return;
    setPreviews(current => ({ ...current, [checkpointId]: { loading: true } }));
    try {
      const diff = await invoke('checkpoint_diff', { sessionId: id, checkpointId });
      if (sessionRef.current === id) {
        setPreviews(current => ({ ...current, [checkpointId]: { loading: false, diff } }));
      }
    } catch (error) {
      if (sessionRef.current === id) {
        setPreviews(current => ({ ...current, [checkpointId]: { loading: false, error: String(error) } }));
      }
    }
  }, []);

  return useMemo(
    () => ({ checkpoints, userTurns, previews, preview, refresh, undoState }),
    [checkpoints, userTurns, previews, preview, refresh, undoState],
  );
}
