import assert from 'node:assert/strict';
import {
  checkpointMapByTurn,
  checkpointRefreshKey,
  reloadSessionAfterRewind,
  rewindEntriesByTurnId,
  rewindNoticeText,
  rewindUndoAvailable,
  summarizeCheckpointChanges,
} from '../src/features/conversation/checkpoints.js';

// ── checkpointMapByTurn：turn 序号对齐 ──────────────────────────────
{
  const map = checkpointMapByTurn([
    { id: 'c1', turn: 1 },
    { id: 'c2', turn: 2 },
    { id: 'c3', turn: 3 },
  ]);
  assert.equal(map.get(1).id, 'c1');
  assert.equal(map.get(2).id, 'c2');
  assert.equal(map.get(3).id, 'c3');
  assert.equal(map.get(4), undefined);
}

// 回滚点（turn=None 的 preRestore）不占位，不与 turn 快照抢序号。
{
  const map = checkpointMapByTurn([
    { id: 'c1', turn: 1 },
    { id: 'undo', turn: null, kind: 'preRestore' },
    { id: 'c2', turn: 2 },
  ]);
  assert.equal(map.size, 2);
  assert.equal(map.get(2).id, 'c2');
}

// 同一 turn 多条快照取先创建者（turn 快照），后续不覆盖。
{
  const map = checkpointMapByTurn([
    { id: 'first', turn: 2 },
    { id: 'second', turn: 2 },
  ]);
  assert.equal(map.get(2).id, 'first');
}

// 快照创建失败的 turn 没有条目：后续 turn 的序号不漂移（靠 turn 字段而非位置）。
{
  const map = checkpointMapByTurn([
    { id: 'c1', turn: 1 },
    { id: 'c3', turn: 3 },
  ]);
  assert.equal(map.get(2), undefined);
  assert.equal(map.get(3).id, 'c3');
}

// 全部缺序号（计数失败）时不做顺序兜底：后端 resolve_rewind_plan 只认 turn 号
// 对得上的 Turn 条目，顺序对齐出的「代码回退」入口必被后端拒绝——返回空 map，
// 边界全部走「仅回退对话」变体（诚实且可用）。
{
  const map = checkpointMapByTurn([{ id: 'a', kind: 'turn' }, { id: 'b', kind: 'turn' }]);
  assert.equal(map.size, 0, '缺序号的快照不参与对齐');
  const withPreRestore = checkpointMapByTurn([{ id: 'u', turn: null, kind: 'preRestore' }]);
  assert.equal(withPreRestore.size, 0, 'PreRestore 不得占位');
}

// 空/非法输入。
assert.equal(checkpointMapByTurn([]).size, 0);
assert.equal(checkpointMapByTurn(null).size, 0);
assert.equal(checkpointMapByTurn().size, 0);

// ── summarizeCheckpointChanges：diff 摘要计数 ───────────────────────
{
  const summary = summarizeCheckpointChanges([
    { path: 'a.rs', status: 'added' },
    { path: 'b.rs', status: 'added' },
    { path: 'c.rs', status: 'modified' },
    { path: 'd.rs', status: 'deleted' },
    { path: 'e.rs', status: 'renamed' },
    { path: 'f.rs', status: 'copied' },
    { path: 'g.rs', status: 'weird' },
    { path: 'h.rs' },
    null,
  ]);
  assert.deepEqual(summary, {
    added: 2, modified: 1, deleted: 1, renamed: 1, copied: 1, other: 2, total: 8,
  });
}
assert.deepEqual(summarizeCheckpointChanges([]), {
  added: 0, modified: 0, deleted: 0, renamed: 0, copied: 0, other: 0, total: 0,
});
assert.deepEqual(summarizeCheckpointChanges(null).total, 0);

// ── rewindEntriesByTurnId：入口变体判定 ─────────────────────────────
// userItem 与真实投影同形（带 text；纯图片 turn 的 text 为空串，不占序号）。
const userTurn = id => ({ id, userItem: { type: 'user', text: `第${id}轮` } });

// turn N+1 有快照 → 该边界为「回退到第 N 轮」（代码+对话）；keepTurns = 序号-1。
{
  const turns = [userTurn('t1'), userTurn('t2'), userTurn('t3')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ]);
  assert.equal(entries.size, 3);
  assert.deepEqual(entries.get('t1'), { keepTurns: 0, checkpoint: { id: 'c1', turn: 1, kind: 'turn' }, conversationOnly: false });
  assert.equal(entries.get('t2').keepTurns, 1);
  assert.equal(entries.get('t2').checkpoint.id, 'c2');
  assert.equal(entries.get('t3').keepTurns, 2);
}

// turn 2 快照缺失（LRU 淘汰/当时失败）→ 该边界降级为「仅回退对话」变体，
// 其余边界不受影响、序号不漂移。
{
  const turns = [userTurn('t1'), userTurn('t2'), userTurn('t3')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ]);
  assert.equal(entries.get('t1').conversationOnly, false);
  assert.deepEqual(entries.get('t2'), { keepTurns: 1, checkpoint: null, conversationOnly: true });
  assert.equal(entries.get('t3').conversationOnly, false);
  assert.equal(entries.get('t3').checkpoint.id, 'c3');
}

// preRestore 回滚点不参与对齐（turn=null），不会制造入口。
{
  const turns = [userTurn('t1'), userTurn('t2')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'undo', turn: null, kind: 'preRestore' },
  ]);
  assert.equal(entries.size, 2);
  assert.equal(entries.get('t2').conversationOnly, true);
}

// preamble/系统项投影 turn（无 userItem）不占用户 turn 序号、不渲染入口。
{
  const turns = [
    { id: 'pre', items: [] },
    userTurn('t1'),
    userTurn('t2'),
  ];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ]);
  assert.equal(entries.has('pre'), false);
  assert.equal(entries.get('t1').keepTurns, 0);
  assert.equal(entries.get('t2').keepTurns, 1);
}

// 附件-only 轮次占序号（评审 M1 对齐 pin）：后端把附件-only 发送落盘为
// 「包装文本 Text 块 + ImageUrl + turn_meta」——两个附件构造器对空草稿也总是
// 生成非空包装段（"---\n用户附上了以下文件:…"），classify_user_turn_prompt
// 只认非 turn_meta 的 Text 块 → 后端计数包含该轮（Rust 侧 pin 见
// code_checkpoints::turns::tests::attachment_wrapped_image_turn_counts_as_user_turn）。
// 因此前端序号必须同样把它计入：text(1) → 附件-only(2) → text(3) 的序号是
// 1/2/3，t3 的快照对齐在 turn 3 上。若后端语义变化（裸 ImageUrl 不计数），
// 本 pin 与 Rust fixture 的计数差即暴露两侧漂移。
{
  const attachOnlyTurn = { id: 't2', userItem: { type: 'user', text: '📎 ["shot.png"]', attachments: ['shot.png'] } };
  const turns = [userTurn('t1'), attachOnlyTurn, userTurn('t3')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ]);
  assert.equal(entries.get('t1').keepTurns, 0);
  assert.equal(entries.get('t2').keepTurns, 1, '附件-only 轮次消耗序号（与后端包装文本形态对齐）');
  assert.equal(entries.get('t2').checkpoint.id, 'c2');
  assert.equal(entries.get('t3').keepTurns, 2, '后续边界序号不漂移');
  assert.equal(entries.get('t3').checkpoint.id, 'c3', 'text(3) 的快照对齐在 turn 3，不因附件-only 轮次降级');
}

// 前端-only 回显不占序号（评审 r5 M1）：卡片答案的 ✓ 回显是 persist=false 的
// type:"user" chatItem（不落盘；后端以 ToolResult 归入当前 turn，不计 turn）。
// pushUserEcho 对 !persist 标记 frontendEcho，序号构建必须剔除——否则其后所有
// 入口序号 +1、最后一个 keepTurns == 后端 total_turns 必被预检拒绝。
{
  const echoTurn = { id: 'e1', userItem: { type: 'user', text: '✓ Q1: A · B', frontendEcho: true } };
  const turns = [userTurn('t1'), userTurn('t2'), echoTurn, userTurn('t3')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ]);
  assert.equal(entries.has('e1'), false, '前端-only 回显不生成入口');
  assert.equal(entries.get('t1').keepTurns, 0);
  assert.equal(entries.get('t2').keepTurns, 1);
  assert.equal(entries.get('t3').keepTurns, 2, '回显之后的边界序号不受顶偏');
  assert.equal(entries.get('t3').checkpoint.id, 'c3');
}

// 计数调和门（评审 r5 M2）：backendUserTurns 与时间线数出的用户 turn 总数
// 不一致（如压缩后前端时间线保留全部气泡、后端已收缩）→ 序号映射不可靠，
// 整体不渲染入口（诚实拒绝）；一致时照常。null/非整数（后端未提供）不比对。
{
  const turns = [userTurn('t1'), userTurn('t2'), userTurn('t3')];
  const checkpoints = [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ];
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 3).size, 3, '一致 → 照常渲染');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 2).size, 0, '后端计数收缩（压缩）→ 整体不渲染');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 4).size, 0, '后端计数偏多同样拒绝（双向校验）');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, null).size, 3, '未提供（null）→ 不比对');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints).size, 3, '缺省参数 → 不比对');
  // 回显剔除与调和门叠加：回显不计数后前端总数 3 == 后端 3 → 渲染。
  const echoTurn = { id: 'e1', userItem: { type: 'user', text: '✓ Q1: A', frontendEcho: true } };
  const turnsWithEcho = [userTurn('t1'), echoTurn, userTurn('t2'), userTurn('t3')];
  assert.equal(rewindEntriesByTurnId(turnsWithEcho, checkpoints, 3).size, 3, '回显剔除 + 调和一致 → 照常渲染');
  assert.equal(rewindEntriesByTurnId(turnsWithEcho, checkpoints, 4).size, 0, '回显未剔除（计数 4 ≠ 3）→ 拒绝（调和门兜底）');
}

// busy 容忍（评审 r7 minor 9/M3b）：发送在途时前端已含乐观气泡、后端计数
// 未 +1——恰差 1 属期望状态不触发拒绝（busy→false 边沿收紧为精确比对）；
// 差 2 或非 busy 差 1 仍拒绝。
{
  const turns = [userTurn('t1'), userTurn('t2'), userTurn('t3')];
  const checkpoints = [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ];
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 2, { busy: true }).size, 3, 'busy 且恰差 1（在途轮次）→ 照常渲染');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 2).size, 0, '非 busy 差 1 → 拒绝');
  assert.equal(rewindEntriesByTurnId(turns, checkpoints, 1, { busy: true }).size, 0, 'busy 但差 2（压缩）→ 仍拒绝');
}

// r39 M1 compaction→send pin：压缩把账本收缩到 kept M 并作废截断分支 Turn
// 快照；chat:compaction done 真实收缩臂失效缓存 buffer 后，下次盘载按收缩后
// transcript 重注水——时间线 M 与账本 M 重新对齐，chips 恢复渲染；重注水后
// 首轮发送的乐观气泡走 busy 恰差 1 容忍，chips 必须仍在。未失效的陈旧全量
// 时间线（N vs M，缺口 >1）维持诚实隐藏——那正是失效臂要终结的永久形状
// （评审 r36/r37/r38/r39 连续四轮的 compaction-hides-chips MAJOR）。
{
  const keptTurns = [userTurn('k1'), userTurn('k2')];
  const keptCheckpoints = [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ];
  assert.equal(rewindEntriesByTurnId(keptTurns, keptCheckpoints, 2).size, 2, '压缩重注水后（时间线 M == 账本 M，idle）→ chips 恢复渲染');
  assert.equal(rewindEntriesByTurnId(keptTurns, keptCheckpoints, 2, { busy: true }).size, 2, '重注水后首轮发送（busy 恰差 1）→ chips 必须仍在');
  const staleTurns = [userTurn('t1'), userTurn('t2'), userTurn('t3'), userTurn('t4')];
  assert.equal(rewindEntriesByTurnId(staleTurns, keptCheckpoints, 2, { busy: true }).size, 0, '未失效的陈旧时间线（N vs M 缺口 >1）→ 诚实隐藏');
}

// committed-steer 容忍（评审 r24 M4）：steer 提交后是真实用户气泡（durable
// 重载经 markSteered 重建，时间线序号计入），但后端不打 Turn 快照、ledger
// 计数要等下一次快照才包含——快照之后提交的 steer（ordinal > backend 的
// steeredMidTurn 气泡）造成恰差 steers 属期望状态，busy→false 瞬间不得
// 全部入口消失；快照之前的 steer 已计入 ledger，仍精确比对（r19-M1 类
// 漂移不掩盖）。
{
  // committed steer 是真实文本 prompt（共享口径下 turnHasUserText 为真），
  // fixture 必须携带文本——口径统一到 era+cut 后，无文本项不占序号。
  const steerTurn = id => ({ id, userItem: { type: 'user', text: 'steer', steeredMidTurn: true } });
  // steer 在最后一个快照之后：ledger=2、时间线序号 3（恰差 1 个 steer）。
  const after = [userTurn('t1'), userTurn('t2'), steerTurn('s1')];
  const checkpoints2 = [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ];
  assert.equal(rewindEntriesByTurnId(after, checkpoints2, 2).size, 3, '快照后 committed steer 恰差 → idle 照常渲染（r24 M4 修复前为 0）');
  // 快照前的 steer 已计入 ledger（c3 的 turn=3 含 s1）→ 精确比对。
  const before = [userTurn('t1'), steerTurn('s1'), userTurn('t2')];
  const checkpoints3 = [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ];
  assert.equal(rewindEntriesByTurnId(before, checkpoints3, 3).size, 3, '快照前 steer 已计入 ledger → 精确比对照常渲染');
  // 混合：快照前后各一个 steer → 只容忍快照后那个。
  const mixed = [userTurn('t1'), steerTurn('s1'), userTurn('t2'), steerTurn('s2')];
  assert.equal(rewindEntriesByTurnId(mixed, checkpoints3, 3).size, 4, '恰差快照后的 steer → 照常渲染');
  // 非 steer 缺口（如压缩收缩）：r34 MAJOR-4 起尾部边界按快照支撑分类——
  // 尾部无快照（快照失败/缺失）→ 降级为仅对话照常渲染；尾部有快照支撑 →
  // 精确匹配维持拒绝（真实分叉信号不被掩盖）。
  // r36 M1：尾部降级收紧为恰差 1——且恰差 1 的容忍仅在 busy 在途时成立
  // （发送期间的乐观气泡；idle 一律精确比对）。更大的缺口（压缩漂移、预算
  // 禁用累积）维持诚实拒绝，而非渲染不安全的仅对话 chip。
  assert.equal(
    rewindEntriesByTurnId([userTurn('t1'), userTurn('t2'), userTurn('t3')], checkpoints2, 2).size,
    0,
    '尾部边界有快照支撑时计数缺口仍拒绝（r36 M1 收紧后一致）',
  );
  assert.equal(
    rewindEntriesByTurnId([userTurn('t1'), userTurn('t2'), userTurn('t3')], checkpoints3, 2).size,
    0,
    '尾部边界有快照支撑时计数缺口仍拒绝',
  );
}

// checkpoint 列表为空（系统无 git/快照全部失败）→ 整个会话无入口（设计 §5）。
{
  const turns = [userTurn('t1'), userTurn('t2')];
  assert.equal(rewindEntriesByTurnId(turns, []).size, 0);
  assert.equal(rewindEntriesByTurnId(turns, null).size, 0);
  assert.equal(rewindEntriesByTurnId(null, [{ id: 'c1', turn: 1 }]).size, 0);
}

// 纯图片 turn（userItem 无文本）不占序号：Rust 用底座 era 口径
// （Editable 分类）计 turn，前端入口表必须同一口径，否则「第 N 轮」整体
// 错位——快照序号对不上会把回退/分叉落点漂移到错误的轮次。
{
  const turns = [userTurn('t1'), { id: 'img', userItem: { type: 'user', text: '' } }, userTurn('t3')];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ]);
  assert.equal(entries.has('img'), false, 'image-only turn must not render an entry');
  assert.equal(entries.get('t3').keepTurns, 1, 't3 is ordinal 2 (image-only turn skipped)');
  assert.equal(entries.get('t3').checkpoint.id, 'c2');
}

// 压缩摘要头 turn（stamped 载体/粘贴的摘要头）同样不占序号：与纯图片同属
// 底座 Editable 分类的排除面（turnHasUserText 共用口径）。计入会让每个
// 压缩过的会话 checkpoint 序号整体 +1、卡片落到错误的轮次。
{
  const current = 'Another language model started to solve this problem';
  const turns = [
    userTurn('t1'),
    { id: 'carrier', userItem: { type: 'user', text: `${current} ...summary` } },
    userTurn('t2'),
  ];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ]);
  assert.equal(entries.has('carrier'), false, 'summary-header turn must not render an entry');
  assert.equal(entries.get('t2').keepTurns, 1, 't2 is ordinal 2 (carrier skipped)');
  assert.equal(entries.get('t2').checkpoint.id, 'c2');
}

// 引擎 <context_update> 运行时消息（pinned 上下文漂移）：投影层不产生 turn，
// 但 Rust era 口径（Editable 分类）计入边界——bridge 层把落下的每个
// context_update 计入待消费计数、随下一个用户气泡下发
// （runtimeContextUpdatesBefore），本表据此对齐 checkpoint 落账序号
// （count_user_turns 同口径计入 context_update）：t2 之前有 1 个
// context_update → 后端落账戳 count([t1, cu]) + 1 = 3，前端边界序号
// 1 + 1 + 1 = 3 与之对齐，keepTurns = 3 - 1 = 2 且命中 turn:3 的快照。
{
  const turns = [
    userTurn('t1'),
    { id: 't2', userItem: { type: 'user', text: '第二轮', runtimeContextUpdatesBefore: 1 } },
  ];
  const entries = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 3, kind: 'turn' },
  ]);
  assert.equal(entries.get('t2').keepTurns, 2, 't2 boundary ordinal is 3 (context update counted)');
  assert.equal(entries.get('t2').checkpoint.id, 'c2', 'adjusted ordinal matches the backend-stamped checkpoint');
}

// ── 联调 Bug A：列表竞态导致变体误判 ────────────────────────────────
// 复现：turn 3 进行中（或完成但未重拉）时列表停在 [c1,c2] → t3 边界误判为
// 「仅回退对话」；turn 完成（busy→idle）重拉拿到 [c1,c2,c3] 后收敛为全量回退。
{
  const turns = [userTurn('t1'), userTurn('t2'), userTurn('t3')];
  const stale = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
  ]);
  assert.equal(stale.get('t3').conversationOnly, true);
  const fresh = rewindEntriesByTurnId(turns, [
    { id: 'c1', turn: 1, kind: 'turn' },
    { id: 'c2', turn: 2, kind: 'turn' },
    { id: 'c3', turn: 3, kind: 'turn' },
  ]);
  assert.equal(fresh.get('t3').conversationOnly, false);
  assert.equal(fresh.get('t3').checkpoint.id, 'c3');
}

// checkpointRefreshKey：turn 数不变时 busy 边沿（turn 完成/失败）也必须改变键，
// 否则旧列表永不重拉（Bug A 的刷新缺口）；无任何变化时键保持稳定（不空转）。
{
  const idle2 = checkpointRefreshKey({ turnCount: 2, busy: false });
  const busy3 = checkpointRefreshKey({ turnCount: 3, busy: true });
  const idle3 = checkpointRefreshKey({ turnCount: 3, busy: false });
  assert.notEqual(busy3, idle3); // turn 完成边沿触发重拉
  assert.notEqual(idle2, busy3); // turn 数变化触发重拉
  assert.equal(idle3, checkpointRefreshKey({ turnCount: 3, busy: false }));
  assert.equal(checkpointRefreshKey({ turnCount: undefined, busy: false }), '0:idle');
}

// ── 联调 Bug B：回退成功后的重载编排 ────────────────────────────────
// reload 成功：先重载后 bumpTick，error 为空。
{
  const order = [];
  const { error } = await reloadSessionAfterRewind({
    reload: async () => { order.push('reload'); },
    bumpTick: () => { order.push('tick'); },
  });
  assert.equal(error, null);
  assert.deepEqual(order, ['reload', 'tick']);
}

// reload 失败：错误如实返回（留在弹窗上屏），且 bumpTick 仍必须执行——hydrate
// 可能已完成而重载尾部步骤失败/被守卫提前返回，lane 已是新内容时必须兜底重投影。
{
  let ticks = 0;
  const { error } = await reloadSessionAfterRewind({
    reload: async () => { throw new Error('load_session failed'); },
    bumpTick: () => { ticks += 1; },
  });
  assert.equal(error, 'load_session failed');
  assert.equal(ticks, 1);
}

// 非 Error 抛出（Tauri invoke 常 reject 字符串）按 String 归一化。
{
  let ticks = 0;
  const { error } = await reloadSessionAfterRewind({
    // eslint-disable-next-line no-throw-literal -- Tauri invoke rejects with plain strings; this test pins the String() normalization
    reload: async () => { throw '会话正在执行，请先停止当前任务再回退'; },
    bumpTick: () => { ticks += 1; },
  });
  assert.equal(error, '会话正在执行，请先停止当前任务再回退');
  assert.equal(ticks, 1);
}

// rewindNoticeText：restoredCheckpoint 非空 → 可反悔提示；degraded → 文件未回退；
// 兜底 → 仅对话。conversationOnlyRequested（工作模式取消勾选「同时回退工作区
// 文件」）把 degraded 的成因区分为「用户显式选择」→ 中性文案，不冒充「快照
// 不可用」的降级。
{
  const copy = {
    rewindNoticeDegraded: 'degraded',
    rewindNoticeRestored: n => `restored:${n}`,
    rewindNoticeConversationOnly: 'conversationOnly',
    rewindNoticeCompaction: 'compaction-note',
  };
  assert.equal(rewindNoticeText(copy, { degraded: true, restoredCheckpoint: null }, 2), 'degraded');
  assert.equal(rewindNoticeText(copy, { degraded: false, restoredCheckpoint: { id: 'p1' } }, 2), 'restored:2');
  assert.equal(rewindNoticeText(copy, { degraded: false, restoredCheckpoint: null }, 0), 'conversationOnly');
  // 显式仅对话（取消勾选）：degraded 结果用中性文案，与快照缺失的自动降级区分。
  assert.equal(
    rewindNoticeText(copy, { degraded: true, restoredCheckpoint: null }, 2, true),
    'conversationOnly',
  );
  // 未显式选择（code 车道/无快照变体）保持既有降级文案。
  assert.equal(
    rewindNoticeText(copy, { degraded: true, restoredCheckpoint: null }, 2, false),
    'degraded',
  );
  // 显式选择不改变 restored 结果（勾选确认后的双层回退仍提示可反悔）。
  assert.equal(
    rewindNoticeText(copy, { degraded: false, restoredCheckpoint: { id: 'p1' } }, 2, false),
    'restored:2',
  );
  // hadCompaction：在基础提示后如实追加压缩摘要警示，不替换基础语义；
  // false/缺省时不追加。
  assert.equal(
    rewindNoticeText(copy, { degraded: false, restoredCheckpoint: { id: 'p1' }, hadCompaction: true }, 2),
    'restored:2 compaction-note',
  );
  assert.equal(
    rewindNoticeText(copy, { degraded: true, restoredCheckpoint: null, hadCompaction: true }, 1),
    'degraded compaction-note',
  );
  assert.equal(
    rewindNoticeText(copy, { degraded: true, restoredCheckpoint: null, hadCompaction: true }, 1, true),
    'conversationOnly compaction-note',
  );
  assert.equal(
    rewindNoticeText(copy, { degraded: false, restoredCheckpoint: null, hadCompaction: true }, 0),
    'conversationOnly compaction-note',
  );
  assert.equal(
    rewindNoticeText(copy, { degraded: false, restoredCheckpoint: { id: 'p1' }, hadCompaction: false }, 2),
    'restored:2',
  );
}

// ── rewindUndoAvailable：「撤销回退」入口可见性 ─────────────────────
// 后端 rewind_undo_state 非 null 即可反悔（sidecar 备份 + 未发新轮/尾部未编辑 +
// 绑定的回滚点仍在），前端只做形状校验。checkpointId 为 null 是合法的降级形态
// （仅对话回退的撤销只还原对话），不是残缺状态。
{
  assert.equal(rewindUndoAvailable(null), false);
  assert.equal(rewindUndoAvailable(), false);
  assert.equal(rewindUndoAvailable({}), false);
  assert.equal(rewindUndoAvailable('checkpoint-x'), false);
  assert.equal(rewindUndoAvailable({ checkpointId: 'pre-1' }), false);
  // 防御：rewoundTurns 为 0 的状态不渲染（否则文案是「还原被截掉的 0 轮对话」）。
  assert.equal(rewindUndoAvailable({ checkpointId: 'pre-1', keptTurns: 2, rewoundTurns: 0 }), false);
  assert.equal(
    rewindUndoAvailable({ checkpointId: 'pre-1', keptTurns: 2, rewoundTurns: 1, rewoundAt: '2026-08-21T10:00:00Z' }),
    true,
  );
  // 降级（仅对话回退）的撤销：无回滚点，仅还原对话——入口照常渲染。
  assert.equal(
    rewindUndoAvailable({ checkpointId: null, keptTurns: 2, rewoundTurns: 1, rewoundAt: '2026-09-01T10:00:00Z' }),
    true,
  );
}

// ── Web 车道策略锚定：rewind 直接改写本地文件，保持桌面专属 ─────────
// 与 multiagent_plan_normalize.test.mjs 的「桌面专属」断言同款：防止未来误放行
// （放行需单独评估 relay 侧的本地文件写语义）。
{
  const { readFileSync } = await import('node:fs');
  const policy = JSON.parse(readFileSync(new URL('../src/platform/web/access-policy.json', import.meta.url), 'utf8'));
  for (const command of [
    'list_checkpoints',
    'checkpoint_diff',
    'rewind_to_turn',
    'rewind_undo_state',
    'undo_last_rewind',
  ]) {
    assert.equal(
      policy.allowed_commands.includes(command),
      false,
      `${command} 必须保持桌面专属（rewind 直接改写本地文件，web relay 放行需单独评估）`,
    );
  }
  // 视图侧经 canInvoke 能力检查提前收口（不为每个 refreshKey 边沿发必被拒的请求）。
  const checkpointsSource = readFileSync(new URL('../src/features/conversation/checkpoints.js', import.meta.url), 'utf8');
  assert.match(checkpointsSource, /canInvoke\('list_checkpoints'\)/, '列表刷新必须先过 canInvoke 门');
  assert.match(checkpointsSource, /canInvoke\('checkpoint_diff'\)/, 'diff 预览必须先过 canInvoke 门');
}

// ── list_checkpoints wire 形状钉（B1）──────────────────────────────────────
// 命令返回 { checkpoints, userTurns } 信封；消费方必须读 payload.checkpoints。
// 按裸数组读会让 Array.isArray 恒为 false、列表静默变空、code 车道回退 UI 无声失效。
{
  const { readFileSync } = await import('node:fs');
  const source = readFileSync(new URL('../src/features/conversation/checkpoints.js', import.meta.url), 'utf8');
  assert.match(
    source,
    /Array\.isArray\(payload\??\.checkpoints\)/,
    'list_checkpoints 的消费方必须按 { checkpoints, userTurns } 信封读取（B1）',
  );
  assert.doesNotMatch(
    source,
    /Array\.isArray\(list\)/,
    'list_checkpoints 不得再按裸数组读取（信封下 Array.isArray 恒为 false）',
  );
}

console.log('codex_checkpoints_logic: all assertions passed');
