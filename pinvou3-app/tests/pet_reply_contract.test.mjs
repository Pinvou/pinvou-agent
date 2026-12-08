#!/usr/bin/env node
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const bridge = readFileSync(path.join(here, '..', 'src', 'platform', 'tauri', 'bridge.js'), 'utf8');
const chatBridge = readFileSync(
  path.join(here, '..', 'src', 'platform', 'tauri', 'bridge', 'chat.js'),
  'utf8',
);
const bridgeImplementation = `${bridge}\n${chatBridge}`;
const main = readFileSync(path.join(here, '..', 'src', 'app', 'main.jsx'), 'utf8');
const petWindow = readFileSync(
  path.join(here, '..', 'src', 'features', 'pet', 'PetWindow.jsx'),
  'utf8',
);
const css = readFileSync(
  path.join(here, '..', 'src', 'features', 'pet', 'pet.css'),
  'utf8',
);

// #701 T0-c 壳化：sendMessageToSession 委托 helpers；lane 钉委托壳，本体钉共享基座。
assert.match(bridgeImplementation, /async function sendMessageToSession\(sessionId, text, meta\) \{ return pinvouSharedtauriChat\(\)\.sendMessageToSession\(sessionId, text, meta\); \}/);
const sharedHelpersSource = readFileSync(path.join(here, '..', 'src', 'shared', 'bridge-shared-helpers.js'), 'utf8');
assert.match(sharedHelpersSource, /async function sendMessageToSession\(sessionId, text, meta\)/);
assert.match(sharedHelpersSource, /await ensureSessionBufferLoaded\(sid\)/);
assert.match(sharedHelpersSource, /isBusyFor\(sid\)/);
assert.match(sharedHelpersSource, /runSyncOnSession\(sid/);
assert.match(sharedHelpersSource, /doSendFor\(sid, content, content, \[\]/);
// 修复合并损伤的 lint 清理把 host 侧 `sendMessageToSession: sendMessageToSession`
// 键值映射改为 const 解包 + 对象简写（同一 chatFeature 来源，暴露的
// bridge.chat.sendMessageToSession 不变），锚点随之重锚到解包行与 chat 域简写。
assert.match(bridge, /const sendMessageToSession = chatFeature\.sendMessageToSession;/);
assert.match(bridge, /chat: \{\s*sendMessage,\s*sendMessageToSession,/);
assert.match(main, /listen\(['"]pet:reply_pending['"]/);
assert.match(main, /invoke\(['"]take_pet_reply['"]\)/);
assert.match(main, /bridge\.chat\.sendMessageToSession\(sid, text\)/);
assert.match(main, /result\.completion\.then/);
assert.match(main, /pet:reply_accepted/);
assert.match(main, /pet:reply_failed/);
assert.match(petWindow, /useReducer\(\s*petCardUiReducer/);
assert.match(petWindow, /invoke\(['"]queue_pet_reply['"]/);
assert.match(petWindow, /listen\(['"]pet:reply_accepted['"]/);
assert.match(petWindow, /listen\(['"]pet:reply_failed['"]/);
assert.match(petWindow, /className="pet-activity-close"/);
assert.match(petWindow, /className="pet-activity-expand"/);
assert.match(petWindow, /className="pet-activity-expand-icon"/);
assert.match(petWindow, /className="pet-activity-reply"/);
assert.match(petWindow, /className="pet-activity-open"/);
assert.match(petWindow, /className="pet-activity-title-row"/);
assert.match(petWindow, /className="pet-activity-body-row"/);
assert.match(petWindow, /className="pet-reply-composer"/);
assert.match(petWindow, /import \{ renderPetMarkdown \} from ['"]\.\/pet-markdown\.js['"]/);
assert.match(petWindow, /dangerouslySetInnerHTML=\{\{ __html: renderPetMarkdown\(source\) \}\}/);
// Pet 活动卡与主窗口共用同一份 DOMPurify 配置(USE_PROFILES html):宠物窗口渲染
// 同样不可信的模型输出,不允许再拼一份更宽的白名单(USE_PROFILES 缺省会放进
// 整个 SVG/MathML 标签集)。
const petMarkdown = readFileSync(path.join(here, '..', 'src', 'features', 'pet', 'pet-markdown.js'), 'utf8');
const markdownRenderer = readFileSync(path.join(here, '..', 'src', 'shared', 'markdown-renderer.js'), 'utf8');
// 单一来源全额复用：pet-markdown 直接消费渲染器导出的 SANITIZE_OPTIONS
//（USE_PROFILES html + 禁列表），不允许再拼一份更宽的白名单——自拼对象
// 在 USE_PROFILES 缺省会放进整个 SVG/MathML 标签集。
assert.match(petMarkdown, /SANITIZE_OPTIONS/);
assert.match(markdownRenderer, /export const SANITIZE_OPTIONS/);
// 负向不变量（恢复自 round-4 被删的 `doesNotMatch(petMarkdown, /FORBID_TAGS/)`）：
// pet 窗口只允许全额复用渲染器导出的 SANITIZE_OPTIONS，不得在本地再拼宽白名单
// 或自带一份禁列表。任一改动会让下面四条变红：
//   · `{ ...SANITIZE_OPTIONS, ALLOWED_TAGS: [...] }` / `ALLOWED_ATTR: [...]`
//     （借用后放宽，残留的 `/SANITIZE_OPTIONS/` 正向钉对这种形状仍为绿）；
//   · 本地再声明一份 FORBID_TAGS / FORBID_ATTR（历史上 pet 副本漏了 u 标志，
//     就是双写的实际事故面）；
//   · 本地再声明 USE_PROFILES（会静默漂成 DOMPurify 默认的 HTML+SVG+MathML）。
// 禁令扫描只看代码行（pet-markdown.js 的注释里就写着这些字面量）。
const petMarkdownCode = petMarkdown
  .split('\n')
  .map((line) => { const at = line.indexOf('//'); return at === -1 ? line : line.slice(0, at); })
  .join('\n');
assert.doesNotMatch(petMarkdownCode, /ALLOWED_TAGS/);
assert.doesNotMatch(petMarkdownCode, /ALLOWED_ATTR/);
assert.doesNotMatch(petMarkdownCode, /FORBID_TAGS/);
assert.doesNotMatch(petMarkdownCode, /FORBID_ATTR/);
assert.doesNotMatch(petMarkdownCode, /USE_PROFILES/);
// 净化调用必须原样消费单一来源对象：spread / Object.assign / 三元兜底都会让
// 本地放宽从上面五条字面量扫描里溜过去，这一行按调用形状钉死。
assert.match(
  petMarkdownCode,
  /return DOMPurify\.sanitize\(html, SANITIZE_OPTIONS\);/,
  'pet markdown must sanitize with the shared SANITIZE_OPTIONS object verbatim',
);
assert.match(markdownRenderer, /export const SANITIZE_OPTIONS/);
assert.match(petWindow, /event\.key === ['"]Enter['"] && !event\.shiftKey/);
assert.match(petWindow, /event\.key === ['"]Escape['"]/);
assert.match(petWindow, /useAutoResizeTextarea\(/);
assert.match(petWindow, /max: 52/);
assert.match(petWindow, /className="pet-reply-send-icon"/);
assert.doesNotMatch(
  petWindow,
  /ResizeObserver/,
  'card-local changes must not resize the native pet window',
);
assert.match(petWindow, /const PET_ACTIVITY_WINDOW_HEIGHT = 260;/);
assert.match(petWindow, /activityHeight:/);
assert.match(css, /-webkit-line-clamp:\s*2/);
assert.match(
  css,
  /\.pet-activities\s*\{[^}]*overflow-y:\s*auto[^}]*background:\s*transparent[^}]*border:\s*0[^}]*box-shadow:\s*none/,
  'the shared outer panel scrolls while remaining visually transparent',
);
assert.match(css, /\.pet-activities-tray\s*\{[^}]*gap:\s*8px/);
assert.doesNotMatch(css, /\.pet-activity-shell\s*\+\s*\.pet-activity-shell\s*\{[^}]*border-top:/);
assert.match(
  css,
  /\.pet-activity\s*\{[^}]*border:\s*1px solid rgba\(33, 38, 45, 0\.09\)[^}]*border-radius:\s*16px[^}]*background:\s*rgba\(255, 255, 255, 0\.98\)[^}]*box-shadow:/,
  'each conversation keeps the original independent bubble appearance',
);
assert.match(
  css,
  /\.pet-activity\.is-expanded\s+\.pet-activity-body\s*\{[^}]*-webkit-line-clamp:\s*unset[^}]*max-height:\s*none[^}]*overflow:\s*visible/,
);
assert.match(css, /\.pet-activity-body-expanded\s*\{[^}]*overflow:\s*visible/);
assert.doesNotMatch(
  css,
  /\.pet-activity-body-expanded\s*\{[^}]*overflow-y:\s*auto/,
  'expanded rows must rely on outer-panel scrolling',
);
assert.match(css, /\.pet-activity-body\s*>\s*:first-child\s*\{[^}]*margin-top:\s*0/);
assert.match(css, /\.pet-activity-body\s*>\s*:last-child\s*\{[^}]*margin-bottom:\s*0/);
assert.match(css, /\.pet-activity:hover[\s\S]*\.pet-activity-close/);
assert.match(css, /\.pet-activity:hover[\s\S]*\.pet-activity-reply/);
assert.match(
  css,
  /\.pet-activity-main\s*\{[^}]*padding:\s*7px 14px/,
  'activity text keeps the full card width instead of reserving a right rail',
);
assert.doesNotMatch(css, /\.pet-activity-main\s*\{[^}]*padding:[^;}]*48px/);
assert.match(
  css,
  /\.pet-activity-title-row\s*\{[^}]*display:\s*grid[^}]*grid-template-columns:\s*minmax\(0, 1fr\) 22px/,
);
assert.match(
  css,
  /\.pet-activity-expand\s*\{[^}]*position:\s*relative[^}]*top:\s*-2px[^}]*background:\s*transparent[^}]*color:\s*#858b94[^}]*opacity:\s*0/,
  'the expand control sits two pixels above the title-row center',
);
assert.doesNotMatch(
  css,
  /\.pet-activity\.is-expanded\s+\.pet-activity-expand\s*\{[^}]*transform:/,
  'expanding must not rotate the button tooltip together with the arrow',
);
assert.match(
  css,
  /\.pet-activity\.is-expanded\s+\.pet-activity-expand-icon\s*\{[^}]*transform:\s*rotate\(90deg\)/,
);
assert.match(
  css,
  /\.pet-activity:hover\s+\.pet-activity-status\s*\{[^}]*opacity:\s*0/,
);
assert.match(
  css,
  /\.pet-activity:hover\s+\.pet-activity-expand\s*\{[^}]*opacity:\s*1[^}]*pointer-events:\s*auto/,
);
assert.match(
  css,
  /\.pet-activity-expand:hover,[\s\S]*?\.pet-activity-expand:focus-visible\s*\{[^}]*background:\s*#4c5158[^}]*color:\s*#fff/,
);
assert.match(
  css,
  /\.pet-activity-reply\s*\{[^}]*position:\s*absolute[^}]*right:\s*8px[^}]*bottom:\s*5px[^}]*top:\s*auto[^}]*height:\s*20px/,
  'reply stays pinned to the bubble bottom-right corner',
);
assert.match(
  css,
  /\.pet-activity-reply:hover,[\s\S]*?\.pet-activity-reply:focus-visible\s*\{[^}]*background:\s*#4c5158[^}]*color:\s*#fff/,
  'reply should turn dark on hover and keyboard focus',
);
assert.doesNotMatch(css, /\.pet-activity-reply\s*\{[^}]*top:\s*(?:0|26px)/);
assert.doesNotMatch(
  css,
  /\.pet-activity:focus-within\s+\.pet-activity-(?:close|reply)/,
  'card actions should follow pointer hover instead of sticking on the previously focused card',
);
assert.match(
  css,
  /\.pet-reply-composer\s*\{[^}]*min-height:\s*28px[^}]*padding:\s*2px 4px 2px 9px/,
  'the inline reply composer should stay visually slim',
);
assert.match(css, /\.pet-reply-composer textarea\s*\{[^}]*min-height:\s*18px[^}]*max-height:\s*52px/);
assert.match(
  css,
  /\.pet-reply-composer\s*>\s*button\s*\{[^}]*width:\s*22px[^}]*height:\s*22px[^}]*border-radius:\s*7px[^}]*background:\s*transparent/,
);
assert.match(
  css,
  /\.pet-reply-composer\s*>\s*button:not\(:disabled\):hover\s*\{[^}]*background:\s*#343941[^}]*color:\s*#fff/,
);
assert.match(css, /\.pet-reply-send-icon\s*\{[^}]*width:\s*14px[^}]*height:\s*14px/);

console.log('pet reply contract tests passed');
