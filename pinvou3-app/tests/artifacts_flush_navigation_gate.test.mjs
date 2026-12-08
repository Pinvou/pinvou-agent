import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

// PR #940 审查 L08 P0 回归：全屏产物面板的退出路径（fullscreen toggle 与
// 关闭按钮）此前以 flush 的落定口径为闸门。保存持续失败时（如 10MiB 大小
// 拒绝）saveNow 恒返回 false，用户被困在整屏 portal 里只能重启应用。
//
// 纯导航动作必须无条件放行；破坏性动作（切换产物、切换标签）必须继续等待
// 落定。这里直接执行 ArtifactsPanel.jsx 里的真实处理函数（按名字抽取函数
// 源码，在沙箱里用桩依赖运行），因此是行为断言而不是源码形状断言：把闸门
// 加回导航路径会让本测试失败。
const PANEL_SOURCE = readFileSync(
  fileURLToPath(new URL('../src/features/artifacts/ArtifactsPanel.jsx', import.meta.url)),
  'utf8',
);

// 抽取 `async function <name>(...)` 的完整源码（含结尾花括号）。
function extractFunction(name) {
  const signature = new RegExp(`\\n\\s*async function ${name}\\(`);
  const match = signature.exec(PANEL_SOURCE);
  assert.ok(match, `ArtifactsPanel.jsx 中找不到 async function ${name}`);
  const start = match.index + 1;
  const open = PANEL_SOURCE.indexOf('{', PANEL_SOURCE.indexOf(')', start));
  assert.ok(open > start, `${name} 的函数体不完整`);
  let depth = 0;
  for (let i = open; i < PANEL_SOURCE.length; i += 1) {
    const ch = PANEL_SOURCE[i];
    if (ch === '{') depth += 1;
    else if (ch === '}') {
      depth -= 1;
      if (depth === 0) return PANEL_SOURCE.slice(start, i + 1);
    }
  }
  throw new Error(`${name} 的花括号不配对`);
}

function buildPanel(flush) {
  const calls = { flush: 0, close: 0, toggle: 0, tab: [], sel: [], pv: [], blocked: [], previewed: [] };
  // 兜底 flush 助手是本次修复引入的：缺失时（如回到修复前的实现）跳过抽取，
  // 让破坏性动作的断言仍然针对真实处理函数，而不是因为缺助手整体报错。
  const helper = /async function navigateAfterBestEffortFlush\(/.test(PANEL_SOURCE)
    ? extractFunction('navigateAfterBestEffortFlush')
    : '';
  const source = [
    helper,
    extractFunction('handleClose'),
    extractFunction('handleToggleFullscreen'),
    extractFunction('handleTabSelect'),
    extractFunction('preview'),
  ].join('\n\n');
  const factory = new Function('env', `
    const flushMarkdownPreview = env.flushMarkdownPreview;
    const onClose = env.onClose;
    const onToggleFullscreen = env.onToggleFullscreen;
    const setTab = env.setTab;
    const setSel = env.setSel;
    const setPv = env.setPv;
    const setExternalUpdateBlocked = env.setExternalUpdateBlocked;
    const onPreviewArtifact = env.onPreviewArtifact;
    const mdEditorSessionRef = env.mdEditorSessionRef;
    const tab = env.tab;
    const activeSessionId = env.activeSessionId;
    ${source}
    return { handleClose, handleToggleFullscreen, handleTabSelect, preview };
  `);
  const handlers = factory({
    flushMarkdownPreview: async () => { calls.flush += 1; return flush(); },
    onClose: () => { calls.close += 1; },
    onToggleFullscreen: () => { calls.toggle += 1; },
    setTab: (key) => { calls.tab.push(key); },
    setSel: (value) => { calls.sel.push(value); },
    setPv: (value) => { calls.pv.push(value); },
    setExternalUpdateBlocked: (value) => { calls.blocked.push(value); },
    onPreviewArtifact: (value) => { calls.previewed.push(value); },
    mdEditorSessionRef: { current: 0 },
    tab: 'preview',
    activeSessionId: 's-md',
  });
  return { handlers, calls };
}

const ARTIFACT = { path: '/tmp/pinvou3/sessions/s-md/artifacts/meeting.md' };

test('全屏切换在 saveNow 持续返回 false 时仍然放行（退出全屏不被吞）', async () => {
  const { handlers, calls } = buildPanel(() => false);
  await handlers.handleToggleFullscreen();
  assert.equal(calls.toggle, 1, 'flush 失败不得阻断全屏切换');
  assert.equal(calls.flush, 1, '退出前仍须尽力 flush 一次');
});

test('关闭面板在 saveNow 持续返回 false 时仍然放行', async () => {
  const { handlers, calls } = buildPanel(() => false);
  await handlers.handleClose();
  assert.equal(calls.close, 1, 'flush 失败不得阻断关闭面板');
  assert.equal(calls.flush, 1, '关闭前仍须尽力 flush 一次');
});

test('保存通道抛异常时导航同样不被阻断', async () => {
  const { handlers, calls } = buildPanel(() => { throw new Error('write channel down'); });
  await handlers.handleToggleFullscreen();
  await handlers.handleClose();
  assert.equal(calls.toggle, 1);
  assert.equal(calls.close, 1);
});

test('导航在 flush 成功时照常放行（不回归正常路径）', async () => {
  const { handlers, calls } = buildPanel(() => true);
  await handlers.handleToggleFullscreen();
  await handlers.handleClose();
  assert.equal(calls.toggle, 1);
  assert.equal(calls.close, 1);
});

test('破坏性动作仍被未落定的 flush 挡住：切换标签', async () => {
  const { handlers, calls } = buildPanel(() => false);
  await handlers.handleTabSelect('list');
  assert.deepEqual(calls.tab, [], '未落定时不得切换标签');
  assert.equal(calls.flush, 1);
});

test('破坏性动作仍被未落定的 flush 挡住：切换产物', async () => {
  const { handlers, calls } = buildPanel(() => false);
  await handlers.preview(ARTIFACT);
  assert.deepEqual(calls.sel, [], '未落定时不得切换选中产物');
  assert.deepEqual(calls.pv, [], '未落定时不得装载新预览');
  assert.deepEqual(calls.previewed, [], '未落定时不得上报新预览');
  assert.equal(calls.flush, 1);
});

test('破坏性动作在落定后照常执行（保证上面两条不是空断言）', async () => {
  const { handlers, calls } = buildPanel(() => true);
  await handlers.handleTabSelect('list');
  await handlers.preview(ARTIFACT);
  assert.deepEqual(calls.tab, ['list', 'preview']);
  assert.equal(calls.sel.length, 1);
  assert.equal(calls.sel[0].path, ARTIFACT.path);
  assert.equal(calls.previewed.length, 1);
});
