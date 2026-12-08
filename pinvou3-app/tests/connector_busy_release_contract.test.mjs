/**
 * 连接器异步收尾不得清空别人的忙碌槽位（PR #1043 审核补充 P1）。
 *
 * 背景：早先的连接器流程在收起登录弹窗后、后台流程稍后收到
 * connected/error 时会无条件 setBusyId(null)，把别的工具尚未结束的忙碌态清掉——
 * 按钮只按 `busyId === tool.backendId` 判断禁用，于是 B 会提前放闸，可以被
 * 重复触发（重复安装/卸载/导入）。
 *
 * 这里既跑 releaseBusy 的行为断言（复刻"收起 A → 启动 B → A 完成 → B 仍 busy"），
 * 也用源契约锁住调用点，防止回归。
 */
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

import { releaseBusy } from '../src/features/tools/connector-ui-state.js';

const toolStoreSource = await readFile(
  new URL('../src/features/tools/ToolStoreView.jsx', import.meta.url),
  'utf8',
);
// ── 1. 行为：复刻报告里的复现链路 ──────────────────────────────────────────
// 工具 A 的登录/完成事件迟到时（busyId 已易主给 B='wecom'）→ A 的收尾不得清空 B。
assert.equal(releaseBusy('dingtalk', 'dingtalk'), null, 'A 自己的完成事件必须释放自己的槽位');
assert.equal(
  releaseBusy('wecom', 'dingtalk'),
  'wecom',
  'B 在跑时，A 的完成事件绝不能清空 B 的忙碌态',
);
assert.equal(releaseBusy(null, 'dingtalk'), null, '空槽位释放后仍为空');

// ── 2. 契约：连接器四件套（connect 失败 / resetFlow / disconnect finally）按 cfg.key 释放 ──
const cfgKeyReleases = toolStoreSource.match(
  /setBusyId\(busy => releaseBusy\(busy, cfg\.key\)\)/g,
);
assert.ok(
  cfgKeyReleases && cfgKeyReleases.length >= 3,
  `连接器四件套必须按 releaseBusy(busy, cfg.key) 释放，实际 ${cfgKeyReleases ? cfgKeyReleases.length : 0}`,
);

// ── 3. 契约：共用订阅工厂(feishu/wecom/dingtalk/tmeet)同样限定作用域 ─────────
const factoryStart = toolStoreSource.indexOf('const useConnectorFlowSubscription = ');
const factoryEnd = toolStoreSource.indexOf('}, [enabled]);', factoryStart);
assert.ok(factoryStart > 0 && factoryEnd > factoryStart, '必须能定位 useConnectorFlowSubscription');
const factoryBlock = toolStoreSource.slice(factoryStart, factoryEnd);
assert.doesNotMatch(
  factoryBlock,
  /setBusyId\(null\)/,
  'done/error 收尾不得无条件清空共享 busyId',
);
assert.match(
  factoryBlock,
  /setBusyId\(busy => releaseBusy\(busy, toolId\)\)/,
  'done/error 收尾必须按 toolId 限定作用域',
);

// ── 3b. 契约：done 与 error 两条分支各自释放（恢复逐分支形状钉）──────────────
// 上面块级的 doesNotMatch + 单次 match 只覆盖「误清」方向：任一分支停止释放
// （漏清）时块内仍剩另一条释放，块级 match 照样为绿。这里把两条分支切出来各自
// 钉一次——删掉 done 或 error 任意一侧的释放都会让对应的断言变红。
const doneBranchAt = factoryBlock.indexOf("if (ph === 'done') {");
const errorBranchAt = factoryBlock.indexOf("} else if (ph === 'error') {");
assert.ok(
  doneBranchAt > 0 && errorBranchAt > doneBranchAt,
  'useConnectorFlowSubscription must keep both the done and the error phase branches',
);
// 错误分支以 `prevPhase = ph;` 收尾，用它做上界，避免把工厂后半段无关代码算进来。
const errorBranchEnd = factoryBlock.indexOf('prevPhase = ph;', errorBranchAt);
assert.ok(errorBranchEnd > errorBranchAt, 'error 分支必须以 prevPhase 推进收尾');
const doneBranch = factoryBlock.slice(doneBranchAt, errorBranchAt);
const errorBranch = factoryBlock.slice(errorBranchAt, errorBranchEnd);
assert.match(
  doneBranch,
  /setBusyId\(busy => releaseBusy\(busy, toolId\)\)/,
  '晚到的 done 事件必须释放自己的忙碌槽位（缺了这一条，工具会一直卡在忙碌态）',
);
assert.match(
  errorBranch,
  /setBusyId\(busy => releaseBusy\(busy, toolId\)\)/,
  '晚到的 error 事件必须释放自己的忙碌槽位（缺了这一条，失败的工具会一直卡在忙碌态）',
);
assert.doesNotMatch(doneBranch, /setBusyId\(null\)/, 'done 分支不得无条件清空共享 busyId');
assert.doesNotMatch(errorBranch, /setBusyId\(null\)/, 'error 分支不得无条件清空共享 busyId');

// ── 8. 启动闸门：busy 期间拒绝重叠启动，防止 setBusyId(id) 抢占他人槽位 ──────
// （回流社区 pinvou-agent#548 不变量②：释放侧已由上文 1、3 节钉住，这里钉住
// 启动侧。）禁令扫描剥掉行注释只看代码行；正向钉住用原始源码。
function stripTrailingLineComment(line) {
  let quote = null;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) {
      if (ch === "\\") { i += 1; continue; }
      if (ch === quote) quote = null;
    } else if (ch === "'" || ch === '"' || ch === "`") {
      quote = ch;
    } else if (ch === "/" && line[i + 1] === "/") {
      return line.slice(0, i);
    }
  }
  return line;
}
const toolStoreCode = toolStoreSource.split("\n")
  .filter((line) => { const t = line.trimStart(); return !t.startsWith("//") && !t.startsWith("*"); })
  .map(stripTrailingLineComment)
  .join("\n");

// 全文件禁裸清空（上文 2-4 节按块扫描，这里兜底整文件）。
assert.doesNotMatch(
  toolStoreCode,
  /setBusyId\(null\)/,
  '裸 setBusyId(null) 全文件禁止：所有释放必须走 releaseBusy 归属检查',
);

// flowDeps 把 busyRef 送进连接器四件套，connect/disconnect 占槽前拒绝重叠启动
// （retry 复用 connect，同获保护）。
assert.match(
  toolStoreSource,
  /const flowDeps = \{ setBusyId, busyRef, storeCopy, detailCopy, loadBackendState, setAlert, beginToolConfiguration, finishToolConfiguration, findLocalizedTool \};/,
  'flowDeps 必须把 busyRef 送进连接器流程工厂',
);
const startGuards = toolStoreSource.match(/if \(busyRef\.current\) return;/g) || [];
assert.ok(
  startGuards.length >= 3,
  `连接器 connect/disconnect（+handleAction 连接器/卸载分支）必须在忙碌期拒绝启动，实际 ${startGuards.length}`,
);

// wecom 释放必须走工厂（cfg.key）/订阅（toolId）通用路径；组件级字面量 'wecom'
// 释放点禁止再次出现（历史上曾与工厂管线并存且漏改过一次）。
assert.doesNotMatch(
  toolStoreCode,
  /setBusyId\(\(current\) => releaseBusy\(current, 'wecom'\)\)/,
  "wecom releases must go through the factory (cfg.key) and subscription (toolId) paths only; no component-level literal-id release points",
);

// 无守卫历史重灾区：五个直接启动的操作入口必须在能力闸门同一行里拒绝忙碌期
// 启动（安装 / 技能安装卸载 / zip 导入 / ima 连接 / ima 断开）；更新确认走
// !updateConfirm 同款闸门。
const entryGuards = toolStoreSource.match(/if \(!canMutateToolStore \|\| busyRef\.current\) return;/g) || [];
assert.ok(
  entryGuards.length >= 5,
  `doInstall/handleSkillAction/doImportSkillZip/connectIma/disconnectIma 必须在忙碌期拒绝启动，实际 ${entryGuards.length}`,
);
assert.match(
  toolStoreSource,
  /if \(!updateConfirm \|\| busyRef\.current\) return;/,
  'doSkillUpdate 必须在忙碌期拒绝启动',
);
