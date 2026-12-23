#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { navigateFixture } from './helpers/navigate-fixture.mjs';
import * as puppeteer from './helpers/puppeteer-fixture.mjs';
import { createServer, prepareFixtureModules } from './helpers/vite-fixture.mjs';
import { findBrowserExecutable } from './helpers/browser-executable.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const chrome = findBrowserExecutable();

if (!chrome) {
  console.error('SKIP: 未找到 Chrome/Edge，可通过 CHROME 指定');
  process.exit(2);
}

const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-diff-smoke-'));
let browser;
let vite;
const pageErrors = [];
const resourceFailures = [];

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
    // host/port/strictPort/watch are set by helpers/vite-fixture.mjs, which
    // overrides every caller-supplied server key (including watch: null, which
    // keeps this one-shot page from ENOSPC-flaking on low inotify limits).
  });
  await vite.listen();
  // Dev-server compilation is fixture setup: prepare the page's module graph
  // here so the networkidle0 navigation below is not racing a cold optimizer.
  await prepareFixtureModules(vite, ['/tests/fixtures/diff_viewer_smoke.jsx']);
  const address = vite.httpServer.address();
  const url = `http://127.0.0.1:${address.port}/tests/fixtures/diff_viewer_smoke.html`;

  browser = await puppeteer.launch({
    executablePath: chrome,
    headless: 'new',
    userDataDir: profile,
    args: ['--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check'],
  });
  const page = await browser.newPage();
  page.on('pageerror', (error) => pageErrors.push(error.message));
  const fixtureUrl = new URL(url);
  const recordResourceFailure = (request, detail) => {
    if (resourceFailures.length >= 20
      || !['document', 'script', 'stylesheet'].includes(request.resourceType())) return;
    const resource = new URL(request.url());
    if (resource.origin !== fixtureUrl.origin) return;
    resourceFailures.push({ path: resource.pathname, ...detail });
  };
  page.on('requestfailed', (request) => {
    recordResourceFailure(request, { error: request.failure()?.errorText });
  });
  page.on('response', (response) => {
    if (response.status() >= 400) recordResourceFailure(response.request(), { status: response.status() });
  });
  await page.setViewport({ width: 1200, height: 900, deviceScaleFactor: 1 });
  await navigateFixture(page, url, signal => page.waitForSelector(
    '[data-testid="edit-output"] [data-testid="diff-view"]', { timeout: 10000, signal },
  ), { waitUntil: 'networkidle0' });

  const initial = await page.evaluate(() => {
    const scope = document.querySelector('[data-testid="edit-output"]');
    const view = scope.querySelector('[data-testid="diff-view"]');
    const header = scope.querySelector('[data-testid="diff-file-header"]');
    const summary = scope.querySelector('[data-testid="diff-summary"]');
    const diagnostics = scope.querySelector('[data-testid="diff-diagnostics"]');
    const lines = [...scope.querySelectorAll('[data-testid="diff-line"]')];
    const firstDel = scope.querySelector('[data-diff-kind="del"]');
    const firstAdd = scope.querySelector('[data-diff-kind="add"]');
    const style = getComputedStyle(view);
    return {
      header: header && header.innerText,
      summary: summary && summary.innerText,
      diagnostics: diagnostics && diagnostics.innerText,
      lineCount: lines.length,
      addCount: lines.filter((line) => line.dataset.diffKind === 'add').length,
      delCount: lines.filter((line) => line.dataset.diffKind === 'del').length,
      firstDel: firstDel && { oldNo: firstDel.dataset.oldNo, newNo: firstDel.dataset.newNo },
      firstAdd: firstAdd && { oldNo: firstAdd.dataset.oldNo, newNo: firstAdd.dataset.newNo },
      maxHeight: style.maxHeight,
      overflowY: style.overflowY,
      clientHeight: view.clientHeight,
      scrollHeight: view.scrollHeight,
      fallbackHasDiff: !!document.querySelector('[data-testid="fallback-output"] [data-testid="diff-view"]'),
      fallbackText: document.querySelector('[data-testid="fallback-output"]')?.innerText || '',
      writeHeader: document.querySelector('[data-testid="write-output"] [data-testid="diff-file-header"]')?.innerText || '',
      writeAddCount: document.querySelectorAll('[data-testid="write-output"] [data-diff-kind="add"]').length,
      writeBackground: getComputedStyle(document.querySelector('[data-testid="write-output"] [data-testid="diff-view"]')).backgroundColor,
    };
  });

  assert(initial.header?.includes('b/src/example.js'), '未渲染文件路径', initial);
  assert(initial.header?.includes('+18') && initial.header?.includes('−18'), '增删统计错误', initial);
  assert(initial.lineCount === 36 && initial.addCount === 18 && initial.delCount === 18, 'diff 行渲染数量错误', initial);
  assert(initial.firstDel?.oldNo === '1' && initial.firstDel?.newNo === '', '删除行双行号错误', initial);
  assert(initial.firstAdd?.oldNo === '' && initial.firstAdd?.newNo === '1', '新增行双行号错误', initial);
  assert(initial.summary === 'Replaced 18 occurrences in src/example.js', '摘要未独立渲染', initial);
  assert(initial.diagnostics?.includes('simulated diagnostic') && !initial.summary.includes('diagnostics'), 'LSP 诊断未独立渲染', initial);
  assert(initial.maxHeight === '200px' && initial.overflowY === 'auto' && initial.scrollHeight > initial.clientHeight, '默认 200px 滚动状态错误', initial);
  assert(!initial.fallbackHasDiff && initial.fallbackText.includes('Replaced 0 occurrences'), '非 diff 文本没有降级到普通输出', initial);
  assert(initial.writeHeader.includes('b/notes/new file.md') && initial.writeHeader.includes('+2'), 'File.write 没有路由到深色 diff 视图', initial);
  assert(initial.writeAddCount === 2 && initial.writeBackground !== 'rgba(0, 0, 0, 0)', 'File.write 深色 diff 渲染错误', initial);

  await page.click('[data-testid="edit-output"] [aria-label="展开完整 diff"]');
  await page.waitForFunction(() => document.querySelector('[data-testid="edit-output"] [data-testid="diff-view"]')?.clientHeight > 200);
  const expanded = await page.$eval('[data-testid="edit-output"] [data-testid="diff-view"]', (view) => ({
    maxHeight: getComputedStyle(view).maxHeight,
    clientHeight: view.clientHeight,
    scrollHeight: view.scrollHeight,
    collapseButton: !!view.querySelector('[aria-label="收起 diff"]'),
  }));
  assert(expanded.maxHeight === 'none' && expanded.clientHeight === expanded.scrollHeight && expanded.collapseButton, '展开完整 diff 失败', expanded);

  await page.click('[data-testid="edit-output"] [aria-label="收起 diff"]');
  await page.waitForFunction(() => document.querySelector('[data-testid="edit-output"] [data-testid="diff-view"]')?.clientHeight <= 200);
  const collapsed = await page.$eval('[data-testid="edit-output"] [data-testid="diff-view"]', (view) => ({
    maxHeight: getComputedStyle(view).maxHeight,
    clientHeight: view.clientHeight,
    scrollHeight: view.scrollHeight,
    expandButton: !!view.querySelector('[aria-label="展开完整 diff"]'),
  }));
  assert(collapsed.maxHeight === '200px' && collapsed.scrollHeight > collapsed.clientHeight && collapsed.expandButton, '收起 diff 失败', collapsed);
  assert(pageErrors.length === 0, '浏览器运行时异常', pageErrors);

  console.log('diff_viewer_ui_smoke: ok');
} catch (error) {
  console.error('FAIL:', error?.stack || error);
  console.error('Browser diagnostics:', JSON.stringify({
    pageErrors: pageErrors.slice(0, 20),
    resourceFailures,
  }));
  process.exitCode = 1;
} finally {
  // Teardown legs are independent: one rejecting close must not skip the
  // rest (leaking the vite cache dir / chrome profile) or replace the
  // original failure with a secondary stack.
  const teardownErrors = [];
  if (browser) { try { await browser.close(); } catch (error) { teardownErrors.push(error); } }
  if (vite) { try { await vite.close(); } catch (error) { teardownErrors.push(error); } }
  try { fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch (error) { teardownErrors.push(error); }
  if (teardownErrors.length > 0) {
    // A teardown error must not replace the primary failure, but a leaked
    // browser / vite directory must stay visible when one already exists.
    if (process.exitCode === 1) {
      for (const teardownError of teardownErrors) console.error('WARN (fixture teardown):', teardownError?.stack || teardownError);
    } else {
      for (const teardownError of teardownErrors) console.error('FAIL (fixture teardown):', teardownError?.stack || teardownError);
      process.exitCode = 1;
    }
  }
}

