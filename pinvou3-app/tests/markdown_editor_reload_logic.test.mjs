// Markdown 编辑器重读/草稿缓存的行为测试。
//
// 与 artifact_error_guidance.test.mjs 的源码契约互补：这里直接执行被抽取的
// 纯逻辑模块（重读结果映射、草稿缓存、重读控制器），用可编程的假桥模拟
// 「读文本 → 等待 → 输入落地 → 取元信息 → 应用」的竞态窗口，证明：
// - 读取故障的真值字符串不会清横幅，重试成功才清；
// - 草稿与磁盘基线分开维护，面板关闭期间的外部更新不会复活旧草稿，
//   空草稿可恢复；
// - 两个异步等待之后、替换内容之前复核当前文件与当前草稿，覆盖尚未
//   转成 Markdown 的编辑区输入；
// - 代际令牌由编辑器实例持有的稳定槽承载，跨「重渲换控制器」仍约束
//   并发读取；换选择即推进代际、作废在途读取；
// - 等待窗口内发生保存提交（保存版本推进）的读取在应用前按过期作废，
//   不得把刚保存的内容从界面上撤回；
// - 等待窗口内出现过更新的磁盘通知（含因脏稿未发起读取的）的读取在
//   应用前按过期作废，不再用旧正文覆盖磁盘更新、清掉较新横幅；
//   删除通知（不发起新读取）同样推进序号，脏稿撤销回基线后旧读取
//   不得提交删除前正文、不得清掉删除警告（删除分支）。
// - 保存写入在飞（已发出、未确认）期间发起/返回的重读在提交点按过期
//   作废——撤回编辑让脏检查通过时，读取拿到的正文可能是这次写入已落盘
//   的内容，照常采用会把写入内容盖回编辑区、再由写入结算清掉撤回草稿；
//   写入确认后由保存版本核对接管。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

import { mapMarkdownReloadResult } from '../src/features/artifacts/markdown-reload-result.mjs';
import {
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
  rebaseMarkdownDraftBaseline,
  rememberMarkdownDraft,
  rememberPendingHtmlDraft,
} from '../src/features/artifacts/markdown-draft-cache.mjs';
import { createMarkdownReload } from '../src/features/artifacts/markdown-reload-controller.mjs';
import { waitTurndownReady } from '../src/features/artifacts/markdown-turndown-wait.mjs';
import {
  isMarkdownFlushSettled,
  mayDiscardMarkdownDraft,
  settleMarkdownSaveOutcome,
} from '../src/features/artifacts/markdown-save-confirmation.mjs';
import { isOwnedByCurrentEditor } from '../src/features/artifacts/markdown-callback-ownership.mjs';
import { deferred } from './helpers/deferred.mjs';

const ts = createRequire(import.meta.url)('typescript');

// ── 重读结果 → 横幅映射 ──

test('reload success maps to clearing the external-update banner', () => {
  assert.equal(mapMarkdownReloadResult(true), 'clear');
});

test('read failure string is never mistaken for success (truthy-string bug)', () => {
  // 修复前面板用 `ok ? false : ...` 先判真假，'read_failed' 作为真值字符串
  // 反而清掉横幅，重试按钮也跟着失效；必须按值区分。
  assert.equal(mapMarkdownReloadResult('read_failed'), 'read_failed');
  assert.notEqual(mapMarkdownReloadResult('read_failed'), 'clear');
});

test('edit conflict maps to the modified banner', () => {
  assert.equal(mapMarkdownReloadResult(false), 'modified');
});

test('stale reload keeps the banner untouched', () => {
  assert.equal(mapMarkdownReloadResult('stale'), 'keep');
  assert.equal(mapMarkdownReloadResult(), 'keep');
});

// ── 未保存草稿与磁盘基线分开维护 ──

test('draft cache records keep the text with the disk baseline', () => {
  discardMarkdownDraft('/tmp/pinvou-test/a.md');
  rememberMarkdownDraft('/tmp/pinvou-test/a.md', '草稿内容', '磁盘基线');
  // peekMarkdownDraftRecord 已被上游收回模块私有（上游卫生整改收回；公开面只剩
  // peekRestorableMarkdownDraft）：记录的 {text, baseline} 配对语义改经公开
  // 面钉——基线一致时逐字恢复草稿文本，即记录同时保住了 text 与 baseline；
  // discard 后公开面回落 undefined，即记录确被清除。
  assert.equal(peekRestorableMarkdownDraft('/tmp/pinvou-test/a.md', '磁盘基线'), '草稿内容');
  discardMarkdownDraft('/tmp/pinvou-test/a.md');
  assert.equal(peekRestorableMarkdownDraft('/tmp/pinvou-test/a.md', '磁盘基线'), undefined);
});

test('an emptied draft survives the round trip and is distinct from no draft', () => {
  const path = '/tmp/pinvou-test/empty.md';
  discardMarkdownDraft(path);
  rememberMarkdownDraft(path, '', '磁盘基线');
  // 空字符串也是「未保存草稿」：必须恢复为 ''，而不是回落磁盘文本。
  assert.equal(peekRestorableMarkdownDraft(path, '磁盘基线'), '');
  assert.notEqual(peekRestorableMarkdownDraft(path, '磁盘基线'), undefined);
  discardMarkdownDraft(path);
});

test('a draft is dropped when the disk changed while the panel was closed', () => {
  const path = '/tmp/pinvou-test/stale.md';
  discardMarkdownDraft(path);
  rememberMarkdownDraft(path, '旧草稿', '旧磁盘基线');
  // 面板关闭期间外部更新把磁盘推进到新内容：旧草稿不得复活，记录被清除。
  assert.equal(peekRestorableMarkdownDraft(path, '外部更新的新磁盘'), undefined);
  // The assertion above cannot tell "evicted" from "withheld": peek returns
  // undefined in both cases, and the trailing discard masks the difference.
  // Probing with the recorded baseline does distinguish them — it returns
  // '旧草稿' unless the stale record was actually deleted from the cache.
  assert.equal(peekRestorableMarkdownDraft(path, '旧磁盘基线'), undefined,
    'the stale record must be evicted from the cache, not merely withheld');
  discardMarkdownDraft(path);
});

test('a draft matching the unchanged disk baseline restores verbatim', () => {
  const path = '/tmp/pinvou-test/live.md';
  discardMarkdownDraft(path);
  rememberMarkdownDraft(path, '磁盘基线+未保存续写', '磁盘基线');
  assert.equal(peekRestorableMarkdownDraft(path, '磁盘基线'), '磁盘基线+未保存续写');
  discardMarkdownDraft(path);
});

test('lifecycle: failed save, panel switch restores the draft, next save clears it', () => {
  // 必须覆盖的「写入失败后切换再保存」：保存失败时草稿留在缓存
  // （基线=磁盘），切换全屏/侧栏重挂后按同一基线恢复且保持脏；再次保存
  // 确已落盘当前草稿才清缓存。
  const path = '/tmp/pinvou-test/retry-save.md';
  discardMarkdownDraft(path);
  // 编辑中：草稿入缓存（磁盘仍为 v1）。
  rememberMarkdownDraft(path, '保存失败前敲下的草稿', '磁盘v1');
  // 写入失败 → 面板切换（重挂）：磁盘仍 v1，草稿按基线对账恢复。
  assert.equal(peekRestorableMarkdownDraft(path, '磁盘v1'), '保存失败前敲下的草稿');
  // 再次保存且确实落盘了当前草稿（磁盘推进到 v2 = 草稿内容）→ 清缓存。
  discardMarkdownDraft(path);
  assert.equal(peekRestorableMarkdownDraft(path, '磁盘v2'), undefined);
  discardMarkdownDraft(path);
});

test('the cache is keyed per path and bounded', () => {
  discardMarkdownDraft('/tmp/pinvou-test/k1.md');
  discardMarkdownDraft('/tmp/pinvou-test/k2.md');
  rememberMarkdownDraft('/tmp/pinvou-test/k1.md', '一', '基线一');
  rememberMarkdownDraft('/tmp/pinvou-test/k2.md', '二', '基线二');
  assert.equal(peekRestorableMarkdownDraft('/tmp/pinvou-test/k1.md', '基线一'), '一');
  assert.equal(peekRestorableMarkdownDraft('/tmp/pinvou-test/k2.md', '基线二'), '二');
  // 上限只防极端堆积；逐 path 覆盖不会互相挤掉（同 path 重记顶到最新）。
  rememberMarkdownDraft('/tmp/pinvou-test/k1.md', '一改', '基线一');
  assert.equal(peekRestorableMarkdownDraft('/tmp/pinvou-test/k1.md', '基线一'), '一改');
  discardMarkdownDraft('/tmp/pinvou-test/k1.md');
  discardMarkdownDraft('/tmp/pinvou-test/k2.md');
});

// ── 重读控制器的竞态裁决 ──

// 可编程假环境：read/info 是可手动放行的 deferred，state 可在等待窗口内拨动。
// generationSlot 模拟编辑器实例持有的 useRef 槽：跨 createMarkdownReload 调用
// （即跨「面板重渲换控制器」）存续；savedVersion 模拟编辑器的保存版本号；
// state.writeInFlight 模拟编辑器的「写入发出→确认」在飞标记；notifySeqSlot
// 模拟面板登记的「当前文件最新磁盘通知序号」槽，与编辑器向控制器注入
// notifySeqRef 的接线一致。fetchInfoStarted 在 fetchInfo 被调用时立即兑现：
// 交错用例必须先 await 它再拨动 state，确保状态变化落在元信息确实在途的
// 窗口里，而不是落在 fetchInfo 尚未开始的同一同步段。
function makeHarness({ path = '/tmp/pinvou-test/live.md', initial } = {}) {
  const state = {
    path,
    canRead: true,
    domPending: false,
    dirty: false,
    savedVersion: 0,
    // 写入在飞标记：模拟编辑器从写入发出到写入确认的窗口——读取拿到
    // 磁盘正文时确认可能仍在途（保存版本尚未推进）。
    writeInFlight: false,
    readCalls: 0,
    infoCalls: 0,
    adopted: null,
  };
  const infoGate = deferred();
  const fetchInfoStarted = deferred();
  const notifySeqSlot = { current: 0 };
  const harness = {
    state,
    readGate: deferred(),
    infoGate,
    fetchInfoStarted,
    generationSlot: { current: 0 },
    notifySeqSlot,
    deps: {
      readText: async () => {
        state.readCalls += 1;
        return harness.readGate.promise;
      },
      fetchInfo: async () => {
        state.infoCalls += 1;
        fetchInfoStarted.resolve();
        return infoGate.promise;
      },
      snapshot: () => ({
        path: state.path,
        canRead: state.canRead,
        domPending: state.domPending,
        dirty: state.dirty,
        savedVersion: state.savedVersion,
        writeInFlight: state.writeInFlight,
      }),
      adopt: (text, info) => {
        state.adopted = { text, info };
      },
      fallbackInfo: initial ?? null,
      notifySeqRef: notifySeqSlot,
    },
  };
  return harness;
}

test('a clean reload adopts the disk text and info', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  h.infoGate.resolve({ size: 9, modified: 1 });
  const result = await pending;
  assert.equal(result, true);
  assert.deepEqual(h.state.adopted, { text: '磁盘文本', info: { size: 9, modified: 1 } });
});

// 入口短路用例（入口脏检查拒绝、缺少读取通道拒绝、入口拒绝不影响在途读取
// 中的内层早退调用）以及通知竞态里 await 脏稿早退内层调用的用例，在守卫被
// 改坏时不是变红而是**挂死**：它们 await 本应在入口立即返回的重读，且从不
// 放行对应 gate。node --test 没有默认单测超时，不设超时会让回归一路拖到
// CI job 超时，表现为「卡住」而不是可读的失败用例名；因此这些用例与下面
// await fetchInfoStarted 的元信息等待交错用例统一显式设置 2s timeout
// （通过时实测耗时 < 1ms，2000ms 留有充足余量）。
test('a dirty editor skips the reload at the entry', { timeout: 2000 }, async () => {
  const h = makeHarness();
  h.state.dirty = true;
  const reload = createMarkdownReload(h.deps);
  const result = await reload({ force: false });
  assert.equal(result, false);
  assert.equal(h.state.readCalls, 0);
  assert.equal(h.state.adopted, null);
});

test('force bypasses the entry dirty check but still rechecks after the waits', { timeout: 2000 }, async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: true });
  // 正文读完、元信息确实在途后草稿才变脏：只有元信息之后的核对能拦住。
  h.readGate.resolve('磁盘文本');
  await h.fetchInfoStarted.promise;
  h.state.dirty = true;
  h.infoGate.resolve({ size: 9, modified: 1 });
  const result = await pending;
  assert.equal(result, false);
  assert.equal(h.state.adopted, null);
});

test('input landing during the read wait aborts the adoption', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  h.state.dirty = true;
  h.infoGate.resolve({ size: 9, modified: 1 });
  const result = await pending;
  assert.equal(result, false);
  assert.equal(h.state.adopted, null);
});

test('input landing during the artifactInfo wait aborts the adoption', { timeout: 2000 }, async () => {
  // 上一轮的检查在读完文本后做，随后还会等待 artifactInfo()：这个窗口里
  // 落地的新输入仍不能被重读结果覆盖——输入必须落在 fetchInfo 在途时。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  await h.fetchInfoStarted.promise;
  h.state.dirty = true;
  h.infoGate.resolve({ size: 9, modified: 1 });
  const result = await pending;
  assert.equal(result, false);
  assert.equal(h.state.adopted, null);
});

test('editors-only input (unprojected DOM edits) also blocks the adoption', { timeout: 2000 }, async () => {
  // turndown 投影前的输入只存在于编辑区：refs 相等但 domPending 已置位，
  // 一样不能被重读覆盖。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  await h.fetchInfoStarted.promise;
  h.state.domPending = true;
  h.infoGate.resolve({ size: 9, modified: 1 });
  const result = await pending;
  assert.equal(result, false);
  assert.equal(h.state.adopted, null);
});

test('a file switch during the waits voids the reload as stale', { timeout: 2000 }, async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('旧文件文本');
  await h.fetchInfoStarted.promise;
  h.state.path = '/tmp/pinvou-test/other.md';
  h.infoGate.resolve({ size: 5, modified: 2 });
  const result = await pending;
  assert.equal(result, 'stale');
  assert.equal(h.state.adopted, null);
});

test('a clean read failure reports read_failed without the save-failed state', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.reject(new Error('web_artifact_read_failed'));
  const result = await pending;
  assert.equal(result, 'read_failed');
});

test('a read failure stays read_failed even when edits landed during the wait', async () => {
  // 读故障与未保存编辑是两个独立状态。旧实现把
  // 「等待窗口内变脏」的读失败分流成保存失败（置 error 态 + 返回 false，
  // 面板随之转入冲突提示）；修复后统一按读取故障呈现，草稿保持自身脏状态。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.reject(new Error('read failed'));
  h.state.dirty = true;
  const result = await pending;
  assert.equal(result, 'read_failed');
});

test('a forced reload on a dirty editor that fails to read still reports read_failed', async () => {
  // force 越过入口脏检查后读取失败，同样没有「保存」
  // 语义——不得借道未保存编辑呈现保存失败。
  const h = makeHarness();
  h.state.dirty = true;
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: true });
  h.readGate.reject(new Error('web_artifact_read_failed'));
  const result = await pending;
  assert.equal(result, 'read_failed');
});

// ── 同文件并发读取的代际约束 ──

test('an earlier-started read cannot overwrite a newer already-adopted result', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  // R1 先启动（读到旧正文），R2 后启动（读到新正文）；两次都会通过路径与
  // 干净状态核对——旧实现下两次均被接受，较早正文最终生效。
  const first = reload({ force: false });
  const firstReadGate = h.readGate;
  h.readGate = deferred();
  const second = reload({ force: false });
  const secondReadGate = h.readGate;

  // R2 先完成并采用新正文。
  secondReadGate.resolve('新正文');
  h.infoGate.resolve({ size: 3, modified: 2 });
  assert.equal(await second, true);
  const adoptedBySecond = h.state.adopted;
  assert.equal(adoptedBySecond.text, '新正文');

  // R1 后完成：不得二次采用，更不得用旧正文顶掉已采用的新结果。
  firstReadGate.resolve('旧正文');
  assert.equal(await first, 'stale');
  assert.equal(h.state.adopted, adoptedBySecond);
});

test('a superseded read that fails stays silent instead of flipping the banner', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const first = reload({ force: false });
  const firstReadGate = h.readGate;
  h.readGate = deferred();
  const second = reload({ force: false });
  h.readGate.resolve('新正文');
  h.infoGate.resolve({ size: 3, modified: 2 });
  assert.equal(await second, true);
  // R1 此刻才失败：更新的重读已采用，旧一轮的失败不得改写呈现。
  firstReadGate.reject(new Error('late failure'));
  assert.equal(await first, 'stale');
  assert.equal(h.state.adopted.text, '新正文');
});

test('an entry-rejected reload does not invalidate an in-flight read', { timeout: 2000 }, async () => {
  // 入口即脏的调用没有启动读取、不计代：不得让正在等待的一轮作废。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const inFlight = reload({ force: false });
  h.state.dirty = true;
  assert.equal(await reload({ force: false }), false);
  h.state.dirty = false;
  h.readGate.resolve('磁盘文本');
  h.infoGate.resolve({ size: 4, modified: 1 });
  assert.equal(await inFlight, true);
  assert.equal(h.state.adopted.text, '磁盘文本');
});

test('a read failure after a file switch is stale, not a banner flip', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.state.path = '/tmp/pinvou-test/other.md';
  h.readGate.reject(new Error('read failed'));
  const result = await pending;
  assert.equal(result, 'stale');
});

test('a missing read channel refuses the reload', { timeout: 2000 }, async () => {
  const h = makeHarness();
  h.state.canRead = false;
  const reload = createMarkdownReload(h.deps);
  const result = await reload({ force: false });
  assert.equal(result, false);
  assert.equal(h.state.readCalls, 0);
});

test('an empty disk text adopts as an empty string', async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve();
  h.infoGate.reject(new Error('info unavailable'));
  const result = await pending;
  assert.equal(result, true);
  assert.equal(h.state.adopted.text, '');
  assert.equal(h.state.adopted.info, null);
});

test('a falsy artifactInfo resolution falls back to the configured fallbackInfo', async () => {
  // 控制器里 `info = (await fetchInfo(before.path)) || fallbackInfo;` 的
  // falsy 回退此前零覆盖——删掉 `|| fallbackInfo` 其它用例照样全绿。唯一走 info 失败路径的用例
  // （'an empty disk text adopts as an empty string'）是 **reject** infoGate，
  // 落进 catch 分支，根本到不了这个 ||。
  // 桥的 artifactInfo() 若返回 null/undefined（合约变化、或某些宿主直接不解析），
  // 编辑器会带着 undefined 元信息继续，而不是退回 fallbackInfo。
  const fallbackInfo = { size: -1, modified: -1 };
  const h = makeHarness({ initial: fallbackInfo });
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  h.infoGate.resolve();                    // 正常 resolve，但拿到的是 falsy 值
  const result = await pending;
  assert.equal(result, true, 'falsy 元信息不是读取故障，重读照常提交');
  assert.equal(h.state.adopted.text, '磁盘文本');
  assert.equal(h.state.adopted.info, fallbackInfo,
    'falsy 的 artifactInfo 必须退回 fallbackInfo，而不是把 undefined 交给 adopt');
});

test('a null artifactInfo resolution falls back to the configured fallbackInfo', async () => {
  // 同上，null 与 undefined 两个 falsy 形状都覆盖。
  const fallbackInfo = { size: 0, modified: 0 };
  const h = makeHarness({ initial: fallbackInfo });
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘文本');
  h.infoGate.resolve(null);
  const result = await pending;
  assert.equal(result, true);
  assert.equal(h.state.adopted.info, fallbackInfo);
});

test('retry loop: first failure, repeated failure, then success clears the banner', async () => {
  // 必须覆盖的三步：首次失败显示重试 → 再次失败横幅仍在 →
  // 重试成功清横幅并应用磁盘文本。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const banner = (result) => mapMarkdownReloadResult(result);

  // 首次失败：读取故障横幅。
  let pending = reload({ force: false });
  h.readGate.reject(new Error('still locked'));
  assert.equal(await pending, 'read_failed');
  assert.equal(banner('read_failed'), 'read_failed');

  // 再次失败：仍是读取故障，不清横幅。
  h.readGate = deferred();
  pending = reload({ force: false });
  h.readGate.reject(new Error('locked again'));
  assert.equal(await pending, 'read_failed');
  assert.equal(banner('read_failed'), 'read_failed');

  // 重试成功：清横幅，磁盘文本落地。
  h.readGate = deferred();
  pending = reload({ force: false });
  h.readGate.resolve('重读成功的磁盘文本');
  h.infoGate.resolve({ size: 10, modified: 3 });
  const result = await pending;
  assert.equal(result, true);
  assert.equal(banner(result), 'clear');
  assert.deepEqual(h.state.adopted, { text: '重读成功的磁盘文本', info: { size: 10, modified: 3 } });
});

// ── 代际槽随编辑器实例存续 + 保存版本核对 ──

test('a re-render-swapped controller shares the generation slot, so the older read cannot win', async () => {
  // 面板每次渲染都会创建新的重读回调，编辑器随之更换控制器实例。
  // 旧实现把代际放在工厂闭包里——换控制器即重置，先开始、后完成的旧读取
  // 在自己的闭包里永远「最新」，仍会用旧正文顶掉已采用的新结果。修复后
  // 代际槽由编辑器实例持有（generationRef），跨重渲的所有控制器共享。
  const h = makeHarness();
  const reloadA = createMarkdownReload({ ...h.deps, generationRef: h.generationSlot });
  // A 先启动（读旧正文），随后换控制器（模拟重渲）再启动 B（读新正文）。
  const pa = reloadA({ force: false });
  const firstReadGate = h.readGate;
  h.readGate = deferred();
  const reloadB = createMarkdownReload({ ...h.deps, generationRef: h.generationSlot });
  const pb = reloadB({ force: false });

  // B（新控制器）先完成并采用新正文。
  h.readGate.resolve('新正文');
  h.infoGate.resolve({ size: 3, modified: 2 });
  assert.equal(await pb, true);
  const adoptedByB = h.state.adopted;
  assert.equal(adoptedByB.text, '新正文');

  // A（旧控制器，旧正文）后完成：共享代际落后 → 作废，不得覆盖。
  firstReadGate.resolve('旧正文');
  assert.equal(await pa, 'stale');
  assert.equal(h.state.adopted, adoptedByB);
});

test('a selection change advances the shared generation and voids in-flight reads', { timeout: 2000 }, async () => {
  // 选择关联：换文件时挂载 effect 推进代际槽——旧选择启动的读取
  // 即使路径核对侥幸通过（快速切走再切回同名路径），也已过期作废。
  const h = makeHarness();
  const reload = createMarkdownReload({ ...h.deps, generationRef: h.generationSlot });
  const pending = reload({ force: false });
  h.readGate.resolve('旧选择的正文');
  await h.fetchInfoStarted.promise;
  // 编辑器在元信息在途窗口内换文件重挂：推进代际槽（路径不变也要作废）。
  h.generationSlot.current += 1;
  h.infoGate.resolve({ size: 5, modified: 2 });
  const result = await pending;
  assert.equal(result, 'stale');
  assert.equal(h.state.adopted, null);
});

test('a save committing during the waits voids the outdated read', { timeout: 2000 }, async () => {
  // 读取已取得旧正文、还在等元信息时，用户完成一次保存——编辑器
  // 重新变干净（dirty=false），旧实现的位置与脏检查全部通过，旧正文被采用
  // 并标成「已保存」，刚保存的新内容从界面上被撤回。修复后在应用前核对
  // 保存版本：窗口内有保存提交的一轮按过期作废。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('保存前的旧正文');
  await h.fetchInfoStarted.promise;
  // 元信息在途窗口内保存提交：保存基线推进、编辑器干净（保存版本号 +1）。
  h.state.savedVersion += 1;
  h.infoGate.resolve({ size: 9, modified: 3 });
  const result = await pending;
  assert.equal(result, 'stale');
  assert.equal(h.state.adopted, null);
});

test('a save during a failed read stays silent instead of showing the retry banner', async () => {
  // 故障路径同口径：读取失败的窗口内已发生保存提交——编辑器已
  // 持有更新的内容，这轮失败的读取无关紧要，按过期静默让位，而不是让用户
  // 去重试一个已经不相关的读取。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.state.savedVersion += 1;
  h.readGate.reject(new Error('read failed'));
  const result = await pending;
  assert.equal(result, 'stale');
});

test('a write confirmed while both metadata waits are pending voids the read before its metadata returns', { timeout: 2000 }, async () => {
  // 两侧元信息倒序返回、重读侧先返回：重读已取得旧正文、
  // 双方元信息都在途时，一次自动保存完成写入（磁盘已落定新内容），保存侧
  // 元信息仍在途；用户再把草稿编辑回旧基线，编辑器重新干净。旧口径在保存
  // 侧元信息返回后才推进保存版本——这个窗口内重读元信息先返回，版本与脏
  // 检查全部通过，旧正文被采用替换可见内容，并被随后的保存结算当作待保存
  // 草稿续记（rebase）。写入确认必须即推进版本：重读元信息无论先于还是
  // 后于保存元信息返回，提交核对都按过期作废。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('保存前的旧正文');
  await h.fetchInfoStarted.promise;
  // 写入确认（不等保存侧元信息）：版本即推进；用户已把草稿编辑回旧基线。
  h.state.savedVersion += 1;
  h.state.dirty = false;
  // 重读侧元信息先返回（保存侧仍未返回）。
  h.infoGate.resolve({ size: 9, modified: 3 });
  assert.equal(await pending, 'stale');
  assert.equal(h.state.adopted, null, 'the stale text must not replace the visible content');
});

test('a settled save whose metadata returned first still voids the late reload commit', { timeout: 2000 }, async () => {
  // 倒序、保存侧先返回：写入确认即推进版本后，保存侧
  // 元信息返回、保存完整结算（编辑器干净、版本保持推进）；重读元信息之后
  // 才返回。提交核对同样按过期作废——两种返回顺序下结论一致。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('保存前的旧正文');
  await h.fetchInfoStarted.promise;
  // 写入确认即推进版本；保存侧元信息随后返回并完成结算。
  h.state.savedVersion += 1;
  h.infoGate.resolve({ size: 9, modified: 3 });
  assert.equal(await pending, 'stale');
  assert.equal(h.state.adopted, null);
});

// ── 保存写入在飞期间的重读不得提交 ──
//
// 普通 Markdown 在自动重读失败后出现「重试」（force 可从脏稿发起）。时序：
// 自动保存写入已发出未确认（savedVersion 尚未推进），读取拿到的正文可能
// 已是这次写入落盘的内容；用户把草稿撤回原版本后编辑器重新「干净」，既有
// 的位置与脏检查全部通过——旧判定照常采用写入内容覆盖编辑区，随后写入
// 确认结算又按「草稿已落定」清掉草稿缓存，撤回内容从编辑状态与缓存中双
// 双被替换。编辑器把「写入发出→确认」的在飞标记注入快照，提交点核对在飞
// 即按 'stale' 作废：横幅保持读取故障 + 重试入口，写入确认后由保存版本
// 核对接管。

test('a retry read landing while the save write is unconfirmed cannot adopt the written text over the reverted draft', { timeout: 2000 }, async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  // ① 自动保存写入在飞：标记置位，保存版本尚未推进（写入未确认）。
  h.state.writeInFlight = true;
  h.state.dirty = true; // 用户已编辑（草稿 ≠ 基线）
  // ② 读故障横幅上的「重试」：force 越过入口脏检查发起读取。
  const retry = reload({ force: true });
  // ③ 读取拿到磁盘正文——写入已落盘（磁盘真相 = 写入内容），确认仍在途。
  h.readGate.resolve('写入落盘的新正文');
  await h.fetchInfoStarted.promise;
  // ④ 元信息在途期间用户撤回编辑：草稿回到原基线，编辑器重新干净（savedVersion 不变）。
  h.state.dirty = false;
  // ⑤ 重读元信息先于写入确认返回：提交点核对写入在飞 → 作废。
  h.infoGate.resolve({ size: 7, modified: 4 });
  assert.equal(await retry, 'stale');
  assert.equal(h.state.adopted, null,
    'the in-flight write must not be adopted over the reverted draft before it confirms');
  // 'stale' → 'keep'：读取故障横幅与就地重试入口原样保留。
  assert.equal(mapMarkdownReloadResult('stale'), 'keep');
  // ⑥ 写入确认（标记解除、版本推进）后再点重试：正常路径照常采用——
  //    保护不得溢出到写入结算之后。
  h.state.writeInFlight = false;
  h.state.savedVersion += 1;
  h.readGate = deferred();
  const secondRetry = reload({ force: true });
  h.readGate.resolve('写入落盘的新正文');
  h.infoGate.resolve({ size: 7, modified: 4 });
  assert.equal(await secondRetry, true);
  assert.deepEqual(h.state.adopted, { text: '写入落盘的新正文', info: { size: 7, modified: 4 } });
});

test('a save write issued during the reload window voids the read while unconfirmed', { timeout: 2000 }, async () => {
  // 写入晚于重读发起的形状：读取干净启动，元信息在途窗口内自动保存发出写入
  // （未确认——savedVersion 未推进，保存版本核对发现不了），用户撤回编辑让
  // 脏检查通过。提交点核对在飞标记同样作废；进入元信息等待前 writeInFlight
  // 仍为 false，因此只有元信息之后的核对能发现它。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('读取拿到的正文');
  await h.fetchInfoStarted.promise;
  // 元信息在途窗口内自动保存发出写入（草稿脏），随后用户撤回编辑：编辑器重新干净。
  h.state.writeInFlight = true;
  h.state.dirty = true;
  h.state.dirty = false;
  h.infoGate.resolve({ size: 5, modified: 6 });
  assert.equal(await pending, 'stale');
  assert.equal(h.state.adopted, null);
});

test('a write that failed during the window no longer blocks the read commit', async () => {
  // 在飞标记只覆盖「发出→确认」：写入失败即解除（写入未落盘，磁盘仍是读
  // 取可见的旧基线），不得把保护扩大成窗口级封锁——这轮重读照常提交。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  const pending = reload({ force: false });
  h.readGate.resolve('磁盘正文');
  h.state.writeInFlight = true;
  h.state.dirty = true;
  // 写入失败：标记解除、保存版本未推进；用户撤回编辑。
  h.state.writeInFlight = false;
  h.state.dirty = false;
  h.infoGate.resolve({ size: 4, modified: 7 });
  const result = await pending;
  assert.equal(result, true);
  assert.equal(h.state.adopted.text, '磁盘正文');
});

test('an in-flight write at the commit keeps the retry banner even while the draft is dirty', async () => {
  // 在飞核对先于脏检查：在飞期间磁盘真相未定，冲突判定（false → 「外部
  // 更新未应用」横幅）与事实同样无关，且会把读取故障横幅连同重试入口一
  // 起顶掉——按 'stale' 让位保持横幅原状，写入结算后的下一轮读取由保存
  // 版本核对裁决。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  h.state.writeInFlight = true;
  h.state.dirty = true;
  const retry = reload({ force: true });
  h.readGate.resolve('写入落盘的正文');
  h.infoGate.resolve({ size: 3, modified: 8 });
  assert.equal(await retry, 'stale');
  assert.equal(h.state.adopted, null);
});

// Mount the real EditableMarkdownPreview.jsx (TS transpile + minimal React hooks runtime, same pattern
// as markdown_draft_cache.test.mjs) and behaviorally drive write-in-flight, write-confirmed, and write-failed
// paths through public ref.flush / ref.reloadFromDisk. Disabling flag set/clear with `if (false)`
// no longer satisfies a position pin—it directly changes the reload results observed here.
const PREVIEW_COMPILED_JS = ts.transpileModule(
  readFileSync(
    fileURLToPath(new URL('../src/features/artifacts/EditableMarkdownPreview.jsx', import.meta.url)),
    'utf8',
  ).replace(/\r\n/g, '\n'),
  {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
      target: ts.ScriptTarget.ES2022,
    },
  },
).outputText;

const PREVIEW_T = { apMdDirty: 'DIRTY', apMdSaving: 'SAVING', apMdSaveFailed: 'ERROR', artifactPreview: {} };

function mountSavePreview(artifactsBridge, onReloaded) {
  const rafQueue = [];
  const savedGlobals = {
    requestAnimationFrame: globalThis.requestAnimationFrame,
    document: globalThis.document,
  };
  globalThis.requestAnimationFrame = cb => { rafQueue.push(cb); return rafQueue.length; };
  globalThis.document = {
    addEventListener() {}, removeEventListener() {}, querySelector: () => null, activeElement: null,
  };

  let currentInst = null;
  const depsEq = (a, b) => !!a && !!b && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
  const makeFakeEl = () => ({
    innerHTML: '', textContent: '', style: {},
    setAttribute() {}, removeAttribute() {}, addEventListener() {}, removeEventListener() {},
    focus() {}, querySelector: () => null,
  });
  const hooksApi = {
    forwardRef: fn => (props, ref) => fn(props, ref),
    useRef(init) {
      const i = currentInst.cursor++;
      if (!(i in currentInst.hooks)) currentInst.hooks[i] = { current: init };
      return currentInst.hooks[i];
    },
    useState(init) {
      const i = currentInst.cursor++;
      if (!(i in currentInst.hooks)) {
        currentInst.hooks[i] = { v: typeof init === 'function' ? init() : init };
      }
      const slot = currentInst.hooks[i];
      return [slot.v, next => { slot.v = typeof next === 'function' ? next(slot.v) : next; }];
    },
    useCallback(fn, deps) {
      const i = currentInst.cursor++;
      const prev = currentInst.hooks[i];
      if (!prev || !depsEq(prev.deps, deps)) currentInst.hooks[i] = { fn, deps };
      return currentInst.hooks[i].fn;
    },
    useEffect(fn, deps) {
      const i = currentInst.cursor++;
      const prev = currentInst.hooks[i];
      if (!prev || !depsEq(prev.deps, deps)) {
        currentInst.hooks[i] = { deps, cleanup: prev ? prev.cleanup : undefined };
        currentInst.pendingEffects.push({ slot: currentInst.hooks[i], fn });
      }
    },
    useImperativeHandle(ref, create) {
      if (ref) ref.current = create();
      currentInst.cursor++;
    },
    useSyncExternalStore(_sub, get) {
      currentInst.cursor++;
      return get();
    },
  };
  const jsxFn = (type, props) => {
    if (props && props.ref && typeof props.ref === 'object') {
      if (!props.ref.__fakeEl) props.ref.__fakeEl = makeFakeEl();
      props.ref.current = props.ref.__fakeEl;
      currentInst.attachedRefs.add(props.ref);
    }
    return { type, props };
  };

  const bridgeMock = {
    artifacts: artifactsBridge,
    rendering: { renderMarkdown: md => `<p>${md}</p>` },
    chat: {},
  };
  const customRequire = (spec) => {
    if (spec === 'react') return hooksApi;
    if (spec === 'react/jsx-runtime') return { jsx: jsxFn, jsxs: jsxFn, Fragment: 'div' };
    if (spec.includes('icons.jsx')) return { Check: 'Check', Sparkles: 'Sparkles', X: 'X' };
    if (spec.includes('useBridge.js')) return { bridge: bridgeMock };
    if (spec.includes('ime-guard.mjs')) return { isImeComposing: () => false };
    if (spec.includes('turndown-factory.js')) {
      return { createTurndownService: () => Promise.resolve({ turndown: html => html }) };
    }
    if (spec.includes('syntax-highlighter.js')) {
      return { getSyntaxHighlightVersion: () => 0, subscribeSyntaxHighlight: () => () => {} };
    }
    if (spec.includes('artifact-utils.js')) {
      return { artifactErrorCode: () => null, artifactErrorText: e => String((e && e.message) || e) };
    }
    if (spec.includes('platform.js')) return { isWeb: false };
    if (spec.endsWith('markdown-draft-cache.mjs')) {
      return { discardMarkdownDraft, rebaseMarkdownDraftBaseline, rememberMarkdownDraft, rememberPendingHtmlDraft };
    }
    if (spec.endsWith('markdown-save-confirmation.mjs')) {
      return { isMarkdownFlushSettled, mayDiscardMarkdownDraft, settleMarkdownSaveOutcome };
    }
    if (spec.endsWith('markdown-reload-controller.mjs')) return { createMarkdownReload };
    if (spec.endsWith('markdown-turndown-wait.mjs')) return { waitTurndownReady };
    throw new Error(`unexpected require: ${spec}`);
  };
  const m = { exports: {} };
  new Function('require', 'module', 'exports', PREVIEW_COMPILED_JS)(customRequire, m, m.exports);
  const Comp = m.exports.EditableMarkdownPreview;
  const ref = { current: null };
  const inst = {
    cursor: 0, hooks: [], pendingEffects: [], attachedRefs: new Set(),
    props: {
      artifact: { path: '/tmp/pinvou-test/inflight.md' },
      initialText: 'draft v2',
      initialSavedText: 'disk v1',
      t: PREVIEW_T,
      onReloaded,
    },
    ref,
  };
  inst.render = () => {
    currentInst = inst;
    inst.cursor = 0;
    inst.pendingEffects = [];
    Comp(inst.props, inst.ref);
    currentInst = null;
    const effects = [...inst.pendingEffects];
    inst.pendingEffects = [];
    for (const e of effects) {
      if (typeof e.slot.cleanup === 'function') e.slot.cleanup();
      const cleanup = e.fn();
      e.slot.cleanup = typeof cleanup === 'function' ? cleanup : undefined;
    }
  };
  inst.render();
  return {
    ref,
    cleanup() {
      for (const r of inst.attachedRefs) r.current = null;
      for (const slot of inst.hooks) {
        if (slot && typeof slot.cleanup === 'function') {
          const cleanupFn = slot.cleanup;
          slot.cleanup = null;
          cleanupFn();
        }
      }
      if (savedGlobals.requestAnimationFrame === undefined) delete globalThis.requestAnimationFrame;
      else globalThis.requestAnimationFrame = savedGlobals.requestAnimationFrame;
      if (savedGlobals.document === undefined) delete globalThis.document;
      else globalThis.document = savedGlobals.document;
    },
  };
}

test('mounted editor arms writeInFlight during an unconfirmed save write so a forced reload drops as stale', { timeout: 5000 }, async () => {
  const writeGate = deferred();
  const writeIssued = deferred();
  const adopted = [];
  const mounted = mountSavePreview({
    writeArtifactText: () => { writeIssued.resolve(); return writeGate.promise; },
    readArtifactText: async () => 'draft v2',
    artifactInfo: async () => ({ size: 7, modified: 1 }),
  }, (text, info) => { adopted.push({ text, info }); });
  let savePromise;
  try {
    savePromise = mounted.ref.current.flush();
    await writeIssued.promise;
    const result = await mounted.ref.current.reloadFromDisk({ force: true });
    assert.equal(result, 'stale', 'unconfirmed save write must void the in-window reload as stale');
    assert.deepEqual(adopted, [], 'in-flight write content must not be adopted before confirmation');
  } finally {
    writeGate.resolve();
    if (savePromise) await savePromise.catch(() => {});
    mounted.cleanup();
  }
});

test('mounted editor clears writeInFlight at write confirmation before artifactInfo settles', { timeout: 5000 }, async () => {
  const writeGate = deferred();
  const saveInfoGate = deferred();
  const saveInfoRequested = deferred();
  let holdSaveInfo = true;
  const adopted = [];
  const mounted = mountSavePreview({
    writeArtifactText: () => writeGate.promise,
    readArtifactText: async () => 'draft v2',
    artifactInfo: async () => {
      if (holdSaveInfo) {
        saveInfoRequested.resolve();
        return saveInfoGate.promise;
      }
      return { size: 7, modified: 2 };
    },
  }, (text, info) => { adopted.push({ text, info }); });
  let savePromise;
  try {
    savePromise = mounted.ref.current.flush();
    writeGate.resolve();
    await saveInfoRequested.promise;
    holdSaveInfo = false;
    // Write confirmed while artifactInfo is still in flight: a new reload here must not be killed by writeInFlight.
    const result = await mounted.ref.current.reloadFromDisk({ force: true });
    assert.equal(result, true, 'write confirmation must release writeInFlight before artifactInfo');
    assert.equal(adopted.length, 1);
    assert.equal(adopted[0].text, 'draft v2');
  } finally {
    holdSaveInfo = false;
    saveInfoGate.resolve({ size: 7, modified: 2 });
    if (savePromise) await savePromise.catch(() => {});
    mounted.cleanup();
  }
});

test('mounted editor clears writeInFlight when the save write fails so reloads are not wedged in stale', { timeout: 5000 }, async () => {
  const writeGate = deferred();
  const writeIssued = deferred();
  const adopted = [];
  const mounted = mountSavePreview({
    writeArtifactText: () => { writeIssued.resolve(); return writeGate.promise; },
    readArtifactText: async () => 'disk v1',
    artifactInfo: async () => ({ size: 4, modified: 3 }),
  }, (text, info) => { adopted.push({ text, info }); });
  let savePromise;
  try {
    savePromise = mounted.ref.current.flush();
    await writeIssued.promise;
    writeGate.reject(new Error('write refused'));
    assert.equal(await savePromise, false);
    // After write failure, disk keeps the old baseline and savedVersion is unchanged while the draft
    // stays dirty (dirty check follows writeInFlight check; clean code takes dirty branch and returns false conflict):
    // if failure leaves writeInFlight set, every later reload is discarded at that check forever as 'stale'.
    const result = await mounted.ref.current.reloadFromDisk({ force: true });
    assert.equal(result, false, 'failed save must release writeInFlight so reload reaches the draft-conflict verdict instead of stale');
    assert.equal(mapMarkdownReloadResult(result), 'modified');
    assert.equal(adopted.length, 0);
  } finally {
    writeGate.resolve();
    if (savePromise) await savePromise.catch(() => {});
    mounted.cleanup();
  }
});

// ── 较晚的外部更新使旧读取失效（文件通知序号核对）──
//
// 同一文件原显示 A。外部更新 B 的读取拿到正文后等待元信息；此刻输入 D，
// 随后磁盘更新 C 的通知到达——第二次重读因编辑器脏稿在入口早退，没有
// 读取、不推进代际。用户把 D 撤销回 A 后 B 的元信息才返回：旧实现的位置、
// 保存版本与脏检查全部通过，旧正文 B 被采用替换可见内容并清掉冲突横幅，
// 而磁盘真相是从未被读取到的 C。修复后面板登记命中当前文件的通知序号
// （无论该通知是否成功发起读取），控制器在提交点核对序号推进，把旧读取
// 按 'stale' 作废——横幅保持早退通知已呈现的「外部更新未应用」。

test('a newer disk notification that could not start a read voids the in-flight result', { timeout: 2000 }, async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  // ① B 通知（seq=41）触发重读：正文到手，元信息在途。
  h.notifySeqSlot.current = 41;
  const reloadB = reload({ force: false });
  h.readGate.resolve('B正文');
  await h.fetchInfoStarted.promise;
  // ② 用户输入 D（元信息在途窗口内）：草稿变脏。
  h.state.dirty = true;
  // ③ C 通知（seq=42）：面板登记序号后发起的第二次重读因脏稿入口早退
  //    （false → 面板呈现「外部更新未应用」横幅），不推进代际。
  h.notifySeqSlot.current = 42;
  assert.equal(await reload({ force: false }), false);
  // ④ 用户把 D 撤销回 A：编辑器重新干净。
  h.state.dirty = false;
  // ⑤ B 的元信息此时才返回：提交点核对到窗口内序号推进 → 过期作废。
  h.infoGate.resolve({ size: 2, modified: 2 });
  assert.equal(await reloadB, 'stale');
  assert.equal(h.state.adopted, null,
    'disk holds C (never read); the stale B body must not replace the editor or the panel');
  // 横幅保持第二次重读早退时呈现的「外部更新未应用」（'stale' → 'keep'），
  // 不被旧读取清掉。
  assert.equal(mapMarkdownReloadResult('stale'), 'keep');
});

test('a reload with no newer notification still commits normally', { timeout: 2000 }, async () => {
  // 正常路径不受序号核对影响：B 通知触发重读，等待窗口内没有更新的通知
  // （脏稿早退的一次重复调用来自同一通知，不推进序号），元信息返回后照常
  // 采用。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  h.notifySeqSlot.current = 41;
  const pending = reload({ force: false });
  h.readGate.resolve('B正文');
  // 脏稿早退的一次调用（同一通知的重复触发，不推进序号）。
  h.state.dirty = true;
  assert.equal(await reload({ force: false }), false);
  h.state.dirty = false;
  h.infoGate.resolve({ size: 2, modified: 2 });
  const result = await pending;
  assert.equal(result, true);
  assert.deepEqual(h.state.adopted, { text: 'B正文', info: { size: 2, modified: 2 } });
  assert.equal(mapMarkdownReloadResult(result), 'clear');
});

test('a forced retry voided by a newer notification keeps the retry entry instead of adopting stale text', { timeout: 2000 }, async () => {
  // 读取故障横幅的「重试」（force）同样受序号核对约束：元信息在途窗口内出现
  // 更新的通知（因脏稿未能发起读取）时，重试读到的旧正文不得顶掉磁盘更新。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  h.notifySeqSlot.current = 7;
  h.state.dirty = true;
  const retry = reload({ force: true });
  h.readGate.resolve('重试读到的旧正文');
  await h.fetchInfoStarted.promise;
  h.notifySeqSlot.current = 8;
  h.infoGate.resolve({ size: 4, modified: 9 });
  assert.equal(await retry, 'stale');
  assert.equal(h.state.adopted, null);
});

// ── 删除通知先失效在途读取 ──
//
// 与上面的更新通知同一竞态窗口，但通知是「删除」：删除分支不发起新一轮
// 读取（按脏稿保留编辑器 + 呈现删除警告，或直接呈现已删除占位后早退），
// 登记序号是它在途读取失效的唯一机会。修复前登记只存在于更新路径的 md
// 分支——删除分支在登记之前 return，旧 in-flight 读取对删除不可见。
// 时序：A→B 的读取拿到正文等元信息 → 输入 D → 删除通知（seq 推进）→
// 撤销 D 回到原基线（重新干净）→ B 的元信息返回。

test('a delete notification voids the in-flight read even after the draft is undone back to its baseline', { timeout: 2000 }, async () => {
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  // ① B 通知（seq=41）触发重读：正文到手，元信息在途。
  h.notifySeqSlot.current = 41;
  const reloadB = reload({ force: false });
  h.readGate.resolve('B正文');
  await h.fetchInfoStarted.promise;
  // ② 用户输入 D：草稿变脏。
  h.state.dirty = true;
  // ③ 同一文件的删除通知（seq=42）到达：删除分支不发起新读取——面板先
  //    登记序号使在途读取失效，再按脏稿早退呈现删除警告、保留编辑器。
  //    （本行即修复后面板删除分支的登记；删除分支没有第二次 reload 调用。）
  h.notifySeqSlot.current = 42;
  // ④ 用户把 D 撤销回 A：编辑器回到删除前基线、重新干净（savedVersion 不变）。
  h.state.dirty = false;
  // ⑤ B 的元信息此时才返回：提交点核对到窗口内序号推进 → 过期作废；
  //    删除警告保持原状，编辑器不得显示删除前正文。
  h.infoGate.resolve({ size: 2, modified: 2 });
  assert.equal(await reloadB, 'stale');
  assert.equal(h.state.adopted, null,
    'the file is gone; the pre-delete body must not be adopted behind the removal warning');
  // 'stale' → 'keep'：面板刚呈现的「已删除」警告不被旧读取清掉。
  assert.equal(mapMarkdownReloadResult('stale'), 'keep');
});

test('without a delete-branch registration the undo lets the pre-delete body commit and clear the warning', async () => {
  // 变异负控（删除分支不登记序号的旧行为）：同一时序下提交点的位置、保存
  // 版本、序号、脏检查全部通过——删除前正文被采用替换可见内容，且 true →
  // 'clear' 会让 onReloaded 的收尾清掉刚呈现的删除警告，正是实际复现的
  // 「提交删除前正文 + 警告清除」。钉住机制本身：登记一旦失效，本用例的
  // 结果立即从 'stale'/无采用翻转为提交 + 清警告。
  const h = makeHarness();
  const reload = createMarkdownReload(h.deps);
  h.notifySeqSlot.current = 41;
  const reloadB = reload({ force: false });
  h.readGate.resolve('B正文');
  h.state.dirty = true;
  // 删除通知到达但序号不推进（旧行为：分支在登记之前早退）。
  h.state.dirty = false;
  h.infoGate.resolve({ size: 2, modified: 2 });
  assert.equal(await reloadB, true);
  assert.deepEqual(h.state.adopted, { text: 'B正文', info: { size: 2, modified: 2 } },
    'this is the bug shape the delete-branch registration must prevent');
  assert.equal(mapMarkdownReloadResult(true), 'clear',
    'a committed pre-delete read clears the removal warning the panel just raised');
});

test('the panel registers the notify sequence before the removal branch early-returns', () => {
  // 面板接线钉：删除分支必须「先使在途读取失效，再处理删除分支」——序号
  // 登记位于删除分支内、脏稿早退与已删除占位两处 return 之前；更新路径的
  // 登记保持在 md 分支发起重读之前（批 8 语义不变，两处登记同权推进）。
  const panel = readFileSync(
    fileURLToPath(new URL('../src/features/artifacts/ArtifactsPanel.jsx', import.meta.url)),
    'utf8',
  ).replace(/\r\n/g, '\n');
  const removedAt = panel.indexOf("if (change.event === 'removed') {");
  assert.ok(removedAt > 0, 'the removal branch must exist in the notification effect');
  const dirtyCheckAt = panel.indexOf('if (hasDirtyMarkdownPreview()) {', removedAt);
  assert.ok(dirtyCheckAt > removedAt, 'the dirty-draft protection must stay inside the removal branch');
  const registerAt = panel.indexOf('mdNotifySeqRef.current = change.seq;', removedAt);
  assert.ok(registerAt > removedAt && registerAt < dirtyCheckAt,
    'the removal branch must advance the notify sequence before both early returns (dirty leg and missing leg)');
  // 更新路径登记仍在 md 分支重读发起之前（先于 watcher 的 reloadFromDisk）。
  const reloadCallAt = panel.indexOf('mdPreviewRef.current.reloadFromDisk(');
  const mdRegisterAt = panel.indexOf('mdNotifySeqRef.current = change.seq;', registerAt + 1);
  assert.ok(mdRegisterAt > 0 && mdRegisterAt < reloadCallAt,
    'the update path must keep registering the sequence before it starts the reload');
});

test('the panel wires its notify-sequence ref into the markdown preview', () => {
  // 接线钉（不是控制器钉）：上面所有序号用例都自建 deps，钉的是控制器的过期
  // 核对；面板若不把 mdNotifySeqRef 传进 EditableMarkdownPreview，过期保护整体
  // 静默消失而全部用例仍然绿。这里按「解析出的渲染点切片」钉住那条 prop，
  // 切片锚点先做存在性守卫，锚点改名时必须变红而不是空断言。
  const panel = readFileSync(
    fileURLToPath(new URL('../src/features/artifacts/ArtifactsPanel.jsx', import.meta.url)),
    'utf8',
  ).replace(/\r\n/g, '\n');
  const openAt = panel.indexOf('<EditableMarkdownPreview');
  assert.ok(openAt > 0, 'the markdown preview render site must exist in the panel');
  const closeAt = panel.indexOf('/>', openAt);
  assert.ok(closeAt > openAt, 'the markdown preview element must be self-closing');
  const renderSite = panel.slice(openAt, closeAt);
  assert.ok(renderSite.length < 2000, 'the render-site slice must stay bounded to the element');
  assert.match(
    renderSite,
    /notifySeqRef=\{mdNotifySeqRef\}/u,
    'the panel must hand its notify-sequence ref to the markdown preview',
  );
  // 解析守卫：传进去的必须就是通知副作用推进的那个 ref，否则这条钉等于没钉。
  assert.match(panel, /const mdNotifySeqRef = useRef\(0\);/u);
  assert.ok(
    panel.indexOf('mdNotifySeqRef.current = change.seq;') > 0,
    'the wired ref must be the one the notification effect advances',
  );
});

// ── 回调归属 = 编辑器会话 + 原始路径 ──
//
// 面板的保存/重读提交点在异步等待结束后核对「发起方是否仍是当前预览的
// 所有者」。旧实现只按归一化路径（sameArtifactPath 的小写归一）核对：同
// 文件重开后旧编辑器的迟到回调仍被当成当前结果；大小写敏感文件系统上两
// 份仅大小写不同的文件也互相认账。另一处旧判据按 ref 对象判断实例——
// useImperativeHandle 在依赖变化时重建句柄（面板每次渲染都换
// onSaved/onReloaded → saveNow → 句柄），等待窗口内的普通重渲染会把同一
// 编辑器误判成新实例，首次失败横幅与「重试」入口被误丢。

test('ownership: reopening the same file voids the old editor callbacks via the session key', () => {
  // 同文件重开：面板装载新编辑器会话，旧会话的迟到回调必须整体作废——
  // 即使路径逐字一致。
  assert.equal(
    isOwnedByCurrentEditor({ callbackSession: 1, liveSession: 2, callbackPath: '/s/a.md', livePath: '/s/a.md' }),
    false,
  );
});

test('ownership: case-different paths are two distinct files at the commit gate', () => {
  // 大小写敏感文件系统上，两份仅文件名大小写不同的文件是两个不同产物。
  // 归属核对按原始路径逐字比较；sameArtifactPath 的小写归一是展示层查找
  // 用的（会把 /s/Note.md 与 /s/note.md 判同），不能当归属依据。
  assert.equal(
    isOwnedByCurrentEditor({ callbackSession: 3, liveSession: 3, callbackPath: '/s/Note.md', livePath: '/s/note.md' }),
    false,
  );
});

test('ownership: a plain re-render keeps the session, so first-failure outcomes survive', () => {
  // 会话号在编辑器挂载期间稳定：普通重渲染不改号，同一编辑器的迟到结果
  // 不会被误判成「换了实例」而丢弃。
  assert.equal(
    isOwnedByCurrentEditor({ callbackSession: 5, liveSession: 5, callbackPath: '/s/a.md', livePath: '/s/a.md' }),
    true,
  );
});

test('ownership: another file is dropped even if the session key somehow matched', () => {
  assert.equal(
    isOwnedByCurrentEditor({ callbackSession: 7, liveSession: 7, callbackPath: '/s/other.md', livePath: '/s/a.md' }),
    false,
  );
  // 选中文件为空（sel 已清）时一律不认账。
  assert.equal(
    isOwnedByCurrentEditor({ callbackSession: 7, liveSession: 7, callbackPath: '/s/a.md', livePath: undefined }),
    false,
  );
});

test('ownership: the callback identity must be fixed at initiation, not read at execution', () => {
  // 归属核对的入参若在回调执行时才反查当前
  // 会话号，等于让迟到结果自我认证——等待元信息期间同文件重开（切换菜单
  // 重选当前项）重挂编辑器并推进会话号，执行时读到的已是新会话号，旧结果
  // 照常通过并覆盖当前预览。回调闭包必须携带发起时固定下来的身份值
  // （会话号与路径），提交时与当前值比对。
  const liveSessionRef = { current: 5 };
  const livePath = '/s/a.md';
  // 旧形态：执行时求值（回调写法 `() => gate(ref.current, ref.current, …)`）。
  const legacyCommit = () => isOwnedByCurrentEditor({
    callbackSession: liveSessionRef.current,
    liveSession: liveSessionRef.current,
    callbackPath: livePath,
    livePath,
  });
  // 新形态：发起时捕获（编辑器挂载时的会话号与路径），提交时与当前值比对。
  const initiated = { session: liveSessionRef.current, path: livePath };
  const fixedCommit = () => isOwnedByCurrentEditor({
    callbackSession: initiated.session,
    liveSession: liveSessionRef.current,
    callbackPath: initiated.path,
    livePath,
  });
  // 等待元信息期间同文件重开：会话推进到 6。
  liveSessionRef.current = 6;
  assert.equal(legacyCommit(), true,
    'execution-time reads self-certify: the stale result validates itself against the reopened session');
  assert.equal(fixedCommit(), false,
    'the initiation identity must be rejected once the same file is reopened under a new session');
  // 同一会话内的合法重渲染：会话号不变，新闭包携带的发起身份照常通过。
  const rerendered = { session: liveSessionRef.current, path: livePath };
  assert.equal(
    isOwnedByCurrentEditor({
      callbackSession: rerendered.session,
      liveSession: liveSessionRef.current,
      callbackPath: rerendered.path,
      livePath,
    }),
    true,
    'a plain re-render keeps the session number, so legitimate outcomes must still commit',
  );
});
