import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

const root = path.resolve(import.meta.dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const count = (source, pattern) => (source.match(pattern) || []).length;

// Round-26 M7 discipline (same stripComments as scheduled_task_tool_card and
// ui_language_coverage): positive shape pins must run against comment-stripped
// text, or comment-masking a live line satisfies the pin — commenting out a
// guard kept this test green before the strip was applied. Every pin below is
// POSITIVE, so over-stripping can only fail loudly, never satisfy one.
const stripComments = text => text
  // 行注释先剥（本文件的剥序处置）：tool-renderers.jsx 的行注释里有
  // `attachments/computer_use/*.png` 这类 glob 文本，块注释优先的旧剥序会把
  // `/*` 误认成块注释起点、一路吞到下一个真实的 `*/`，连带吞掉中间的
  // role="button" 折叠头（测试红在「少了第三个 handler」而不是注释损伤）。
  // 本文件的真实块注释（JSDoc）内部不含 `//`，行优先剥序对本文件无损，
  // 防注释遮蔽的保证不变（live 行被注释掉依然满足不了形状钉）。
  .split('\n')
  .map(line => line.replace(/\/\/.*$/, ''))
  .join('\n')
  .replace(/\/\*[\s\S]*?\*\//g, comment => comment.replace(/[^\n]/g, ''));
const readStripped = file => stripComments(read(file));

// Negative lock: role="button" rows host real nested <button>s (shell-task
// cancel in tool cards, artifact locate, browser-tab close). If the row-level
// onKeyDown calls preventDefault on Enter/Space unconditionally, keys bubbled
// from a nested button get their default activation cancelled and instead
// trigger the row's own action — the nested button becomes unusable from the
// keyboard (any regression turns this test red). Every such handler must run
// nothing before the target !== currentTarget guard, then handle the row's own
// Enter/Space.
test('role=button rows with nested buttons guard Enter/Space against bubbled key events', () => {
  const toolRenderers = readStripped('src/features/tools/tool-renderers.jsx');
  // Guard-first shape: the target check must be the handler's first statement,
  // so no side effect (not even preventDefault) can leak onto bubbled keys.
  // 修复合并损伤的 lint 清理把裸 `return;` 改写为块形 `{ return; }`（语义不变），
  // 形状钉同时接受两种语句形态。
  const guardedHandler = /onKeyDown=\{\(event\) => \{\s+if \(event\.target !== event\.currentTarget\) (?:return;|\{ return; \})\s+if \(event\.key === 'Enter' \|\| event\.key === ' '\) \{\s+event\.preventDefault\(\);/g;
  assert.equal(
    count(toolRenderers, guardedHandler),
    3,
    'all three tool-card collapse headers (timeline/quiet/output) must ignore bubbled keys first, then handle their own Enter/Space',
  );
  assert.equal(
    count(toolRenderers, /if \(event\.target !== event\.currentTarget\) (?:return;|\{ return; \})/g),
    3,
    'exactly three guarded handlers exist; bump this count together with the shape pin when adding a guarded header',
  );
  // 移植版处置：上游以 displayExpanded（expanded ∨ live-output 强开）单独表达
  // 「可见展开态」；移植版收敛为单一 expanded 状态（shouldAutoExpand 经
  // useState 初值 + useEffect 幂等强开，detail 也直接由同一 expanded 门控），
  // 「aria/箭头/quiet 边框与可见明细同态」这一防漏报不变量按当前实现重锚到
  // expanded 本名——三者与 detail 门控共用同一标识符，不可能再出现
  // 「内容可见而 aria 折叠」的漂移。
  assert.equal(
    count(toolRenderers, /aria-expanded=\{expanded\}/g),
    3,
    'every collapse header must expose the visible expanded state to assistive tech',
  );
  assert.equal(
    count(toolRenderers, /\$\{expanded \? 'rotate-180' : ''\}/g),
    3,
    'every collapse header chevron must reflect the visible expanded state',
  );
  assert.equal(
    count(toolRenderers, /expanded \? `rounded-\[12px\] overflow-hidden border/g),
    1,
    'the quiet card wrapper must show its border whenever the detail is visibly open',
  );

  const artifactsPanel = readStripped('src/features/artifacts/ArtifactsPanel.jsx');
  assert.match(
    artifactsPanel,
    /onKeyDown=\{\(e\) => \{\s+if \(e\.target !== e\.currentTarget\) return;\s+if \(e\.key === 'Enter' \|\| e\.key === ' '\) \{\s+e\.preventDefault\(\);\s+preview\(a\);/,
    "the artifacts row hosts the locate <button>: ignore bubbled keys first and keep the row's own Enter/Space activation",
  );
  assert.equal(
    count(artifactsPanel, /group-hover:opacity-100 group-focus-within:opacity-100/g),
    2,
    'both hover-only locate buttons (list row and switcher menu) must also reveal on keyboard focus',
  );

  const browserView = readStripped('src/features/browser/BrowserView.jsx');
  assert.match(
    browserView,
    /onKeyDown=\{\(event\) => \{\s+if \(event\.target !== event\.currentTarget\) return;\s+if \(event\.key !== 'Enter' && event\.key !== ' '\) return;\s+event\.preventDefault\(\);/,
    "the browser tab row hosts the close <button>: the guard must precede everything, and the tab's own Enter/Space activation must survive",
  );
  assert.equal(
    count(browserView, /group-hover:opacity-100 group-focus-within:opacity-100/g),
    1,
    'the hover-only tab close button must also reveal on keyboard focus',
  );
});
