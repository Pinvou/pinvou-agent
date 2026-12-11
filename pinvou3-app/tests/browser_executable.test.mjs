import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { findBrowserExecutable } from './helpers/browser-executable.mjs';

const require = createRequire(import.meta.url);
const present = (...installed) => (value) => installed.includes(value);

test('explicit browser overrides preserve precedence without silent fallback', () => {
  const exists = () => { throw new Error('explicit selection must not search'); };
  assert.equal(findBrowserExecutable({ env: { CHROME: '/chosen/chrome', CHROMIUM: '/other' }, exists }), '/chosen/chrome');
  assert.equal(findBrowserExecutable({ env: { CHROMIUM: '/chosen/chromium' }, exists }), '/chosen/chromium');
});

test('puppeteer own executable override is honored after CHROME and CHROMIUM', () => {
  const exists = () => { throw new Error('explicit selection must not search'); };
  // The repo overrides keep their historical precedence; puppeteer's own
  // convention is honored next so CI images that only set it still work.
  assert.equal(findBrowserExecutable({
    env: { CHROMIUM: '/other', PUPPETEER_EXECUTABLE_PATH: '/puppeteer/chrome' }, exists,
  }), '/other');
  assert.equal(findBrowserExecutable({ env: { PUPPETEER_EXECUTABLE_PATH: '/puppeteer/chrome' }, exists }), '/puppeteer/chrome');
  // An empty override must fall through to the next source rather than win.
  assert.equal(findBrowserExecutable({
    env: { CHROME: '', PUPPETEER_EXECUTABLE_PATH: '/puppeteer/chrome' }, exists,
  }), '/puppeteer/chrome');
});

test('standard macOS Chrome and existing Windows/Linux installations are discoverable', () => {
  for (const installed of ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe', '/usr/bin/chromium']) {
    assert.equal(findBrowserExecutable({ env: {}, exists: value => value === installed }), installed);
  }
});

test('Windows install roots are derived from the environment', () => {
  const env = {
    ProgramFiles: 'D:\\Apps',
    'ProgramFiles(x86)': 'D:\\Apps (x86)',
    LOCALAPPDATA: 'C:\\Users\\tester\\AppData\\Local',
  };
  const perUserChrome = 'C:\\Users\\tester\\AppData\\Local\\Google\\Chrome\\Application\\chrome.exe';
  const perUserEdge = 'C:\\Users\\tester\\AppData\\Local\\Microsoft\\Edge\\Application\\msedge.exe';
  const relocatedChrome = 'D:\\Apps\\Google\\Chrome\\Application\\chrome.exe';

  assert.equal(findBrowserExecutable({ env, exists: present(perUserChrome) }), perUserChrome);
  assert.equal(findBrowserExecutable({ env, exists: present(perUserEdge) }), perUserEdge);
  assert.equal(findBrowserExecutable({ env, exists: present(relocatedChrome) }), relocatedChrome);
  // The unset-variable defaults keep the historical machine-wide locations.
  assert.equal(
    findBrowserExecutable({ env: {}, exists: present('C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe') }),
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  );
});

test('candidate ordering prefers machine-wide Chrome over per-user and POSIX entries', () => {
  const installed = [
    '/usr/bin/chromium',
    'C:\\Users\\tester\\AppData\\Local\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  ];
  assert.equal(
    findBrowserExecutable({ env: { LOCALAPPDATA: 'C:\\Users\\tester\\AppData\\Local' }, exists: present(...installed) }),
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  );
  assert.equal(
    findBrowserExecutable({
      env: { ProgramFiles: 'C:\\Program Files', LOCALAPPDATA: 'C:\\Users\\tester\\AppData\\Local' },
      exists: present(installed[1], installed[0]),
    }),
    installed[1],
  );
  assert.equal(
    findBrowserExecutable({ env: {}, exists: present(installed[0]) }),
    installed[0],
  );
});

test('no available browser remains unavailable to mandatory smoke callers', () => {
  assert.equal(findBrowserExecutable({ env: {}, exists: () => false }), undefined);
});

test('an unsupported Node runtime keeps the SKIP contract: exit 2 with the line-start marker', () => {
  // Every CommonJS smoke requires the bridge unguarded at top level before
  // creating any resource, so the bridge itself must own the repo-wide SKIP
  // contract: exit 2 after printing the SKIP marker instead of throwing (an
  // uncaught throw would exit 1 with a stack and fail the lane).
  const bridge = fileURLToPath(new URL('./helpers/browser-executable.cjs', import.meta.url));
  const result = spawnSync(process.execPath, [
    '--no-experimental-require-module', '--input-type=commonjs', '--eval',
    `require(${JSON.stringify(bridge)});`,
  ], { encoding: 'utf8', timeout: 30_000 });
  assert.equal(result.status, 2, result.stdout + result.stderr);
  assert.match(result.stderr, /^SKIP: browser discovery needs Node >= 22\.12/u);
});

test('the CJS bridge re-exports the ESM helper rather than re-implementing it', () => {
  const bridge = require('./helpers/browser-executable.cjs');
  assert.equal(typeof bridge.findBrowserExecutable, 'function');
  assert.equal(bridge.findBrowserExecutable, findBrowserExecutable);
  assert.equal(bridge.findBrowserExecutable({ env: {}, exists: () => false }), undefined);
});
