#!/usr/bin/env node
// Code 视图 mode 切换失败回执的三臂判别（评审 item 3）：
// 1. 纯函数真值表（classifySwitchFailure，临时 type:module 目录导入，风格对齐
//    code_native_lane.test.mjs）：写前拒绝实证 / 写后热同步失败 / 歧义 /
//    无锚点四臂——「命令 Err + 重读成功」本身证明不了已生效，只有回读离开
//    切换前档位才允许渲染 modeSyncFailedEffective 回执。
// 2. 源码契约（approval_card_lane 的 regex pin 风格）：CodexAcpView 的
//    performNativeModeSwitch catch 必须经 classifySwitchFailure 分派、
//    preMode 锚点在 invoke 前捕获、modeSyncFailedEffective 只出现在
//    effective 臂；判别文案键三语齐备（i18n 约定）。
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const read = (...segments) => readFileSync(path.join(root, ...segments), 'utf8');

// ── 1. 纯函数真值表 ────────────────────────────────────────────────
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-mode-switch-receipt-'));
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
mkdirSync(path.join(temp, 'features', 'codex'), { recursive: true });
copyFileSync(
  path.join(root, 'src', 'features', 'codex', 'mode-switch-receipt.js'),
  path.join(temp, 'features', 'codex', 'mode-switch-receipt.js'),
);

try {
  const { classifySwitchFailure } = await import(
    `${pathToFileURL(path.join(temp, 'features', 'codex', 'mode-switch-receipt.js')).href}?t=${Date.now()}`
  );

  // 写前拒绝实证：requested ≠ preMode 且回读仍是 preMode（会话在点击与命令
  // 执行之间被并发删除 / store 读瞬时失败——写从未落地）。绝不得渲染
  // "已生效"回执；这正是旧代码（重读成功即 effective）的假成功臂。
  assert.equal(classifySwitchFailure('plan', 'yolo', 'plan'), 'rejected',
    'requested≠preMode 且回读不变 = 写前拒绝实证（不得渲染 effective）');
  assert.equal(classifySwitchFailure('yolo', 'plan', 'yolo'), 'rejected',
    '反方向同判（Yolo→Plan 被拒）');
  // 写已落地、仅热同步失败：回读 == requested——唯一允许渲染
  // modeSyncFailedEffective（durabilityNotice）的臂。
  assert.equal(classifySwitchFailure('plan', 'yolo', 'yolo'), 'effective',
    '回读 = requested ≠ preMode：写已落地，"已生效但同步失败"回执');
  assert.equal(classifySwitchFailure('auto', 'yolo', 'yolo'), 'effective');
  // 第三档位回读（JensenChen28 10:52Z P2）：回读 ≠ preMode 但 ≠ requested
  // ——那是另一次切换的落地，与本失败无关，绝不能把被拒目标记功到别人的
  // 切换上（旧臂对任何 ≠ preMode 的回读都返回 effective，此处钉收紧）。
  assert.equal(classifySwitchFailure('plan', 'auto', 'yolo'), 'ambiguous',
    'pre=Plan、被拒目标=Auto、权威回读=Yolo：不得声称被拒目标已生效');
  assert.equal(classifySwitchFailure('plan', 'yolo', 'auto'), 'ambiguous',
    '第三档位回读（非 requested）：歧义');
  // 歧义：同档请求回读不变（写可能已落地且发布失败，也可能没落地）——
  // 保守普通失败回执，不声称已生效。
  assert.equal(classifySwitchFailure('plan', 'plan', 'plan'), 'ambiguous',
    '同档请求回读不变：歧义，保守普通失败回执');
  // 回读缺失（refresh 失败 / 非 null 但无 mode 字段）：歧义，同保守。
  assert.equal(classifySwitchFailure('plan', 'yolo', null), 'ambiguous',
    '无回读不得声称已生效');
  assert.equal(classifySwitchFailure('plan', 'yolo'), 'ambiguous');
  // 无锚点面（preMode 或 requested 缺失：芯片归属检查失败、gate 回投非活动
  // 会话）：保守普通失败回执——比共享 helper 更收紧（后者无锚点且回读变化
  // 时仍渲染 effective；本判别无锚点绝不声称已生效，报告四臂真值表口径）。
  assert.equal(classifySwitchFailure(null, 'yolo', 'plan'), 'unanchored',
    '无 preMode 锚点：unanchored（普通失败回执）');
  assert.equal(classifySwitchFailure(null, 'yolo', 'yolo'), 'unanchored',
    '无锚点时即使回读等于 target 也不得声称本切换已生效');
  assert.equal(classifyFailureWithMissingTarget(classifySwitchFailure), 'unanchored',
    '无 requested（未知/no-op 目标）：unanchored');
  function classifyFailureWithMissingTarget(classify) {
    return classify('plan', null, 'plan');
  }

  // ── 2. 源码契约 ────────────────────────────────────────────────
  const codexView = read('src', 'features', 'codex', 'CodexAcpView.jsx');
  const fnStart = codexView.indexOf('async function performNativeModeSwitch');
  const fnEnd = codexView.indexOf('async function toggleNativeAskOnGuardrail');
  assert.ok(fnStart >= 0 && fnEnd > fnStart, '切片必须命中 performNativeModeSwitch');
  const switchFn = codexView.slice(fnStart, fnEnd);

  // preMode 锚点在 invoke 之前捕获（归属 + 现值），catch 经纯函数分派。
  assert.match(switchFn,
    /const preMode = \(isActiveTarget && nativeControlsSessionRef\.current === sid\s*\n\s*&& nativeControls && nativeControls\.mode\) \|\| null;/,
    'preMode 锚点必须在 invoke 前捕获（归属检查 + 控件现值）');
  assert.match(switchFn, /classifySwitchFailure\(preMode, target,/,
    'catch 判别必须经 classifySwitchFailure（preMode/requested/readback 三入参）');

  // modeSyncFailedEffective 只出现在 effective 臂；普通臂走 nativeModeSwitchFailed。
  const verdictAt = switchFn.indexOf('const verdict = classifySwitchFailure');
  const effectiveAt = switchFn.indexOf("if (verdict === 'effective')");
  const elseAt = switchFn.indexOf('} else {', effectiveAt);
  const catchAt = switchFn.indexOf('} catch { showError(err); }');
  assert.ok(verdictAt >= 0 && effectiveAt > verdictAt && elseAt > effectiveAt && catchAt > elseAt,
    'catch 判别必须先分派、再按 effective/else 两臂渲染（臂序即契约）');
  const effectiveArm = switchFn.slice(effectiveAt, elseAt);
  assert.ok(effectiveArm.includes('codexCopy.modeSyncFailedEffective'),
    'effective 臂保留"已生效但同步失败"回执');
  assert.ok(effectiveArm.includes('durabilityNotice: true'),
    'effective 臂保留 durabilityNotice（未落盘事实须跨重水合存活）');
  const plainArm = switchFn.slice(elseAt, catchAt);
  assert.ok(plainArm.includes('codexCopy.nativeModeSwitchFailed'),
    'rejected/ambiguous/unanchored 臂走普通失败回执');
  assert.ok(!plainArm.includes('modeSyncFailedEffective') && !plainArm.includes('durabilityNotice: true'),
    '普通失败臂不得声称已生效、不得带 durabilityNotice');
  // 判别入口存在于 catch（变异判别：把 catch 改回"重读成功即 effective"
  // 会移除 classifySwitchFailure 调用与 effective/else 两臂 → 上面两条红）。
  assert.match(
    switchFn,
    /const verdict = classifySwitchFailure\(preMode, target, refreshed \? refreshed\.modeReadback : null\);/,
    '判别消费权威读回 modeReadback 而非显示兜底 mode：显示兜底/缺失会话 resolved 默认替换读回会让被拒写入挣得持久「已生效」回执（zhuowp 04:06Z P2 第三项）',
  );

  // i18n 三语齐备（UI 文案必须走 src/shared/i18n 且 zh/en/ja 同键）。
  for (const [file, copy] of [
    ['src/shared/i18n/zh.js', 'nativeModeSwitchFailed'],
    ['src/shared/i18n/en.js', 'nativeModeSwitchFailed'],
    ['src/shared/i18n/ja.js', 'nativeModeSwitchFailed'],
  ]) {
    assert.match(read(file), new RegExp(`${copy}:`), `${file} 必须携带 ${copy}（三语约定）`);
  }

  console.log('mode_switch_receipt: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
