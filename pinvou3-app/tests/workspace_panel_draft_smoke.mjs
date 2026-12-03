#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import * as puppeteer from './helpers/puppeteer-fixture.mjs';
import { createServer } from './helpers/vite-fixture.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const chrome = process.env.CHROME || [
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  '/snap/bin/chromium',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/usr/bin/google-chrome',
  '/usr/bin/google-chrome-stable',
].find((candidate) => fs.existsSync(candidate));

if (!chrome) {
  console.error('SKIP: 未找到 Chrome/Edge，可通过 CHROME 指定');
  process.exit(2);
}

const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-workspace-panel-smoke-'));
let browser;
let vite;

function assert(condition, message, detail) {
  if (!condition) throw new Error(`${message}${detail ? `: ${JSON.stringify(detail)}` : ''}`);
}

try {
  vite = await createServer({
    root: appRoot,
    configFile: false,
    appType: 'mpa',
    logLevel: 'error',
    plugins: [react()],
    // One-shot smoke page: file watching is never used and only ENOSPC-flakes
    // server startup on hosts with low inotify limits.
    server: { host: '127.0.0.1', port: 0, strictPort: false, watch: null },
  });
  await vite.listen();
  const address = vite.httpServer.address();
  const url = `http://127.0.0.1:${address.port}/tests/fixtures/workspace_panel_draft_smoke.html`;

  browser = await puppeteer.launch({
    executablePath: chrome,
    headless: 'new',
    userDataDir: profile,
    args: ['--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check'],
  });
  const page = await browser.newPage();
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.setViewport({ width: 1200, height: 900, deviceScaleFactor: 1 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.body.innerText.includes('main.py'), { timeout: 10000 });

  // 无会话（draft）模式：列目录只带 workspacePath，不带 sessionId。
  const listCalls = await page.evaluate(() => window.__invokeLog.filter((entry) => entry.command === 'list_codex_workspace'));
  assert(listCalls.length >= 1, '未调用 list_codex_workspace', listCalls);
  assert(
    listCalls.every((entry) => entry.args.workspacePath === 'D:/proj/demo' && entry.args.sessionId == null),
    'draft 模式列目录应只携带 workspacePath',
    listCalls,
  );

  // 面板头部显示工作区路径。
  const headerText = await page.evaluate(() => (
    document.querySelector('[data-testid="codex-workspace-panel"]')?.innerText || ''
  ));
  assert(headerText.includes('D:/proj/demo'), '面板头部未显示工作区路径', headerText);

  // 点击文件 → 预览同样只带 workspacePath，弹窗打开。
  await page.evaluate(() => {
    const row = [...document.querySelectorAll('button')].find((button) => button.title === 'main.py');
    row?.click();
  });
  await page.waitForSelector('[data-testid="code-viewer-modal"]', { timeout: 10000 });
  const previewCalls = await page.evaluate(() => window.__invokeLog.filter((entry) => entry.command === 'preview_codex_workspace_file'));
  assert(
    previewCalls.length === 1 && previewCalls[0].args.workspacePath === 'D:/proj/demo' && previewCalls[0].args.sessionId == null,
    'draft 模式预览应只携带 workspacePath',
    previewCalls,
  );
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => !document.querySelector('[data-testid="code-viewer-modal"]'));

  // 文件行悬浮按钮 → 外部打开也只带 workspacePath。
  await page.evaluate(() => {
    const openButton = [...document.querySelectorAll('button')].find((button) => button.getAttribute('aria-label') === '用系统应用打开');
    openButton?.click();
  });
  const openCalls = await page.evaluate(() => window.__invokeLog.filter((entry) => entry.command === 'open_codex_workspace_file'));
  assert(
    openCalls.length === 1 && openCalls[0].args.workspacePath === 'D:/proj/demo' && openCalls[0].args.sessionId == null,
    'draft 模式外部打开应只携带 workspacePath',
    openCalls,
  );

  // 文件行悬浮按钮 → 新窗口打开（阅读器）同样只带 workspacePath。
  await page.evaluate(() => {
    const readerButton = [...document.querySelectorAll('button')].find((button) => button.getAttribute('aria-label') === '在新窗口打开');
    readerButton?.click();
  });
  const readerCalls = await page.evaluate(() => window.__invokeLog.filter((entry) => entry.command === 'open_code_reader'));
  assert(
    readerCalls.length === 1 && readerCalls[0].args.workspacePath === 'D:/proj/demo' && readerCalls[0].args.sessionId == null,
    'draft 模式新窗口打开应只携带 workspacePath',
    readerCalls,
  );

  // 目录行也有「复制相对路径」按钮；文件行按钮顺序：新窗口打开 → 复制路径 → 添加引用 → 外部打开。
  const rowButtons = await page.evaluate(() => {
    const rows = [...document.querySelectorAll('.group')];
    const summarize = (row) => [...row.querySelectorAll('button[aria-label]')]
      .map((button) => button.getAttribute('aria-label'));
    const dirRow = rows.find((row) => row.innerText.includes('src'));
    const fileRow = rows.find((row) => row.innerText.includes('main.py'));
    return { dir: dirRow ? summarize(dirRow) : null, file: fileRow ? summarize(fileRow) : null };
  });
  assert(
    rowButtons.dir?.includes('复制相对路径'),
    '目录行应有复制相对路径按钮',
    rowButtons,
  );
  assert(
    JSON.stringify(rowButtons.file) === JSON.stringify(['在新窗口打开', '复制相对路径', '添加 main.py 到对话', '用系统应用打开']),
    '文件行按钮顺序错误',
    rowButtons,
  );

  // Click the file row's "copy relative path" button: the clipboard must receive the path
  // itself and the button feedback must flip to "copied". Regression anchor: useCopyFlash's
  // copy(key, text) takes two arguments and silently did nothing when only the key was passed.
  await page.evaluate(() => {
    window.__clipboardWrites = [];
    navigator.clipboard.writeText = (text) => {
      window.__clipboardWrites.push(text);
      return Promise.resolve();
    };
  });
  await page.evaluate(() => {
    const row = [...document.querySelectorAll('.group')].find((item) => item.innerText.includes('main.py'));
    row?.querySelector('button[aria-label="复制相对路径"]')?.click();
  });
  await page.waitForFunction(() => {
    const row = [...document.querySelectorAll('.group')].find((item) => item.innerText.includes('main.py'));
    return row?.querySelector('button[aria-label="已复制"]') != null;
  }, { timeout: 5000 });
  const clipboardWrites = await page.evaluate(() => window.__clipboardWrites);
  assert(
    JSON.stringify(clipboardWrites) === JSON.stringify(['main.py']),
    '复制按钮未把相对路径写入剪贴板',
    clipboardWrites,
  );

  // 「更改」tab：无会话时显示专属空态文案，且不发起 changes 请求。
  await page.evaluate(() => {
    const tab = [...document.querySelectorAll('button')].find((button) => button.textContent.trim().startsWith('更改'));
    tab?.click();
  });
  await page.waitForFunction(() => document.body.innerText.includes('创建会话后'), { timeout: 5000 });
  const changesCalls = await page.evaluate(() => window.__invokeLog.filter((entry) => entry.command === 'get_codex_workspace_changes'));
  assert(changesCalls.length === 0, 'draft 模式不应请求工作区变更', changesCalls);

  assert(pageErrors.length === 0, '浏览器运行时异常', pageErrors);

  console.log('workspace_panel_draft_smoke: ok');
} catch (error) {
  console.error('FAIL:', error?.stack || error);
  process.exitCode = 1;
} finally {
  // Teardown legs are independent: one rejecting close must not skip the
  // rest (leaking the vite cache dir / chrome profile) or replace the
  // original failure with a secondary stack.
  const teardownErrors = [];
  if (browser) { try { await browser.close(); } catch (error) { teardownErrors.push(error); } }
  if (vite) { try { await vite.close(); } catch (error) { teardownErrors.push(error); } }
  try { fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch (error) { teardownErrors.push(error); }
  if (teardownErrors.length > 0 && process.exitCode !== 1) {
    console.error('FAIL (fixture teardown):', teardownErrors[0]?.stack || teardownErrors[0]);
    process.exitCode = 1;
  }
}

