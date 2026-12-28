import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { observeBrowser } from './helpers/browser-diagnostics.mjs';
import { launchBrowser } from './helpers/browser-fixture.mjs';
import { FixtureScope } from './helpers/fixture-scope.mjs';

const baseLimits = { browsers: 32, bytes: 512 * 1024, events: 256, pages: 3, dom: 64 * 1024, image: 256 * 1024, captureMs: 500 };

function tempRoot(t, label) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), label));
  t.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));
  return root;
}

function fakeBrowser({ initialPages = [] } = {}) {
  class Page extends EventEmitter {
    constructor(url = 'http://127.0.0.1:1234/') {
      super();
      this.pageUrl = url;
      this.evaluateCalls = 0;
      this.snapshotEvaluates = 0;
      this.evaluateDelay = 0;
      this.waitError = null;
    }
    url() { return this.pageUrl; }
    async evaluate(fn, options) {
      this.evaluateCalls++;
      if (options && options.secretPattern !== undefined) {
        this.snapshotEvaluates++;
        if (this.evaluateDelay) await new Promise(resolve => { setTimeout(resolve, this.evaluateDelay); });
        return { captureId: 'cap-' + this.evaluateCalls, url: this.pageUrl, title: 'title', readyState: 'complete', elements: 4, html: '<body>loopback DOM</body>' };
      }
      return 'cap-1';
    }
    async screenshot() { return Buffer.from('jpeg'); }
    async goto(url) { this.pageUrl = url; return 'navigated'; }
    async close() { return 'closed'; }
    async waitForSelector(...args) { if (this.waitError) throw this.waitError; return args; }
  }
  const contexts = [];
  const browser = Object.assign(new EventEmitter(), {
    Page,
    pages: async () => initialPages,
    browserContexts: () => contexts,
    async newPage() { const page = new Page(); initialPages.push(page); return page; },
    async createBrowserContext() {
      const context = { pagesList: [], async pages() { return context.pagesList; }, async newPage() { const p = new Page(); context.pagesList.push(p); return p; }, async close() { return 'ctx-closed'; } };
      contexts.push(context);
      return context;
    },
  });
  return { browser, Page, initialPages, contexts };
}

function diagnosticDir(ledger) {
  const root = path.join(ledger, 'browser-diagnostics');
  const entries = fs.readdirSync(root).filter(name => /^browser-\d+$/.test(name) && fs.statSync(path.join(root, name)).isDirectory());
  assert.equal(entries.length, 1);
  return path.join(root, entries[0]);
}

test('pending cap keeps oldest hung requests and counts dropped and unknown completions', async t => {
  const ledger = tempRoot(t, 'fix965-pending-');
  const emitted = [];
  const { browser } = fakeBrowser();
  const diagnostics = observeBrowser(browser, { ledger, limits: baseLimits, emit: line => emitted.push(line) });
  const page = await browser.newPage();
  const requests = Array.from({ length: 40 }, (_, i) => ({ url: () => `http://127.0.0.1/r${i}`, resourceType: () => 'script' }));
  for (const request of requests) page.emit('request', request);
  // Oldest five (r0..r4) hang; the remaining 35 complete.
  for (const request of requests.slice(5)) page.emit('requestfinished', request);
  page.waitError = new Error('controlled wait timeout');
  await assert.rejects(page.waitForSelector('#never'), /controlled wait timeout/);
  const failure = JSON.parse(fs.readFileSync(path.join(diagnosticDir(ledger), 'failure-1.txt'), 'utf8'));
  const pendingUrls = failure.pending.map(item => item.url);
  for (const i of [0, 1, 2, 3, 4]) assert.ok(pendingUrls.includes(`http://127.0.0.1/r${i}`), `hung r${i} must stay visible: ${JSON.stringify(pendingUrls)}`);
  assert.equal(failure.pending.length, 5);
  assert.ok((failure.omitted ?? 0) > 0, 'dropped and unknown completions must be counted');
  await diagnostics.close();
  const summary = JSON.parse(fs.readFileSync(path.join(diagnosticDir(ledger), 'summary.txt'), 'utf8'));
  assert.ok((summary.omittedRequests ?? 0) > 0, JSON.stringify(summary));
});

test('initial about:blank does not consume loopback snapshot budget and summary counts are self-consistent', async t => {
  const ledger = tempRoot(t, 'fix965-pages-');
  const blank = new (fakeBrowser().Page)('about:blank');
  const h = fakeBrowser({ initialPages: [blank] });
  const diagnostics = observeBrowser(h.browser, { ledger, limits: baseLimits, emit() {} });
  await new Promise(resolve => { setImmediate(resolve); });
  const opened = [];
  for (let i = 0; i < 3; i++) {
    const page = await h.browser.newPage();
    page.pageUrl = `http://127.0.0.1:1234/test-${i}`;
    opened.push(page);
  }
  for (const page of opened) await page.close();
  await diagnostics.close();
  const dir = diagnosticDir(ledger);
  const doms = fs.readdirSync(dir).filter(name => /^page-\d+\.dom\.txt$/.test(name));
  assert.equal(doms.length, 3, `expected 3 loopback DOM snapshots, got ${JSON.stringify(fs.readdirSync(dir))}`);
  const summary = JSON.parse(fs.readFileSync(path.join(dir, 'summary.txt'), 'utf8'));
  const events = fs.readFileSync(path.join(dir, 'events.ndjson'), 'utf8').trim().split('\n').filter(Boolean).map(JSON.parse);
  assert.equal(summary.pages, 3, JSON.stringify(summary));
  assert.equal(summary.pageLimit, 3);
  assert.equal(summary.events, events.length, 'summary events must equal events written before summary');
});

test('early non-loopback capture does not permanently mark page captured', async t => {
  const ledger = tempRoot(t, 'fix965-nonloop-');
  const h = fakeBrowser();
  const diagnostics = observeBrowser(h.browser, { ledger, limits: baseLimits, emit() {} });
  const context = await h.browser.createBrowserContext();
  const page = await context.newPage();
  page.pageUrl = 'about:blank';
  await context.close();
  assert.equal(page.evaluateCalls, 0, 'about:blank must not be evaluated');
  page.pageUrl = 'http://127.0.0.1:1234/now-loopback';
  await diagnostics.close();
  const dir = diagnosticDir(ledger);
  assert.ok(fs.readdirSync(dir).some(name => /^page-\d+\.dom\.txt$/.test(name)), 'later loopback navigation must still be captured');
});

test('concurrent capture callers on the same page coalesce into one snapshot', async t => {
  const ledger = tempRoot(t, 'fix965-coalesce-');
  const h = fakeBrowser();
  const diagnostics = observeBrowser(h.browser, { ledger, limits: baseLimits, emit() {} });
  const page = await h.browser.newPage();
  page.evaluateDelay = 40;
  await Promise.all([page.close(), page.close()]);
  await diagnostics.close();
  assert.equal(page.snapshotEvaluates, 1, `expected 1 snapshot evaluate, got ${page.snapshotEvaluates}`);
});

test('observer close detaches listeners, restores wrappers, ignores late events and is idempotent', async t => {
  const ledger = tempRoot(t, 'fix965-close-');
  const h = fakeBrowser();
  const context = await h.browser.createBrowserContext();
  const originalContextNewPage = context.newPage;
  const originalContextClose = context.close;
  const originalBrowserNewPage = h.browser.newPage;
  const diagnostics = observeBrowser(h.browser, { ledger, limits: baseLimits, emit() {} });
  const page = await h.browser.newPage();
  const originalGoto = h.Page.prototype.goto;
  const originalClose = h.Page.prototype.close;
  assert.notEqual(page.goto, originalGoto, 'goto is wrapped while observing');
  assert.ok(page.listenerCount('console') > 0);

  const page2 = await h.browser.newPage();
  page2.emit('close');
  assert.equal(page2.listenerCount('console'), 0, 'page close event removes page listeners');

  await diagnostics.close();
  const closingAgain = diagnostics.close();
  assert.ok(closingAgain && typeof closingAgain.then === 'function');
  await closingAgain;

  assert.equal(page.goto, originalGoto, 'page.goto wrapper must be restored');
  assert.equal(page.close, originalClose);
  assert.equal(context.newPage, originalContextNewPage);
  assert.equal(context.close, originalContextClose);
  assert.equal(h.browser.newPage, originalBrowserNewPage);
  assert.equal(page.listenerCount('console'), 0);
  assert.equal(page.listenerCount('request'), 0);
  assert.equal(h.browser.listenerCount('targetcreated'), 0);

  const dir = diagnosticDir(ledger);
  const eventsPath = path.join(dir, 'events.ndjson');
  const before = fs.existsSync(eventsPath) ? fs.readFileSync(eventsPath, 'utf8') : '';
  page.emit('console', { type: () => 'error', text: () => 'late event after close' });
  h.browser.emit('targetcreated', { page: async () => new h.Page() });
  await new Promise(resolve => { setTimeout(resolve, 30); });
  const after = fs.existsSync(eventsPath) ? fs.readFileSync(eventsPath, 'utf8') : '';
  assert.equal(after, before, 'no events may be appended after summary.txt is finalized');
});

test('closed pages are garbage-collectable after observer close', () => {
  const moduleUrl = new URL('./helpers/browser-diagnostics.mjs', import.meta.url).href;
  const script = `
    import fs from 'node:fs';
    import { EventEmitter } from 'node:events';
    import { observeBrowser } from ${JSON.stringify(moduleUrl)};
    const ledger = ${JSON.stringify(fs.mkdtempSync(path.join(os.tmpdir(), 'fix965-weakref-')))};
    class Page extends EventEmitter {
      url() { return 'http://127.0.0.1/'; }
      async evaluate() { return null; }
      async close() {}
      async goto() {}
    }
    let refs;
    async function run() {
      const pages = Array.from({ length: 50 }, () => new Page());
      const browser = Object.assign(new EventEmitter(), { pages: async () => pages, browserContexts: () => [] });
      refs = pages.map(p => new WeakRef(p));
      let diagnostics = observeBrowser(browser, { ledger });
      await new Promise(r => setImmediate(r));
      for (const page of pages) page.emit('close');
      pages.length = 0;
      await diagnostics.close();
      diagnostics = null;
    }
    function deepGc(depth) { global.gc(); if (depth > 0) return deepGc(depth - 1); }
    await run();
    for (let i = 0; i < 4; i++) {
      deepGc(20);
      await new Promise(r => setTimeout(r, 30));
    }
    const alive = refs.filter(r => r.deref() !== undefined).length;
    fs.rmSync(ledger, { recursive: true, force: true });
    console.log(JSON.stringify({ alive }));
  `;
  const result = spawnSync(process.execPath, ['--expose-gc', '--input-type=module', '-e', script], { encoding: 'utf8', timeout: 20_000 });
  assert.equal(result.status, 0, result.stderr);
  const { alive } = JSON.parse(result.stdout.trim());
  assert.equal(alive, 0, `${alive} closed pages stayed strongly reachable`);
});

test('writer exhaustion skips observer wrappers and listeners entirely', async t => {
  const ledger = tempRoot(t, 'fix965-exhausted-');
  const h = fakeBrowser();
  const originalBrowserNewPage = h.browser.newPage;
  const lines = [];
  const originalWrite = process.stderr.write;
  process.stderr.write = chunk => { lines.push(String(chunk)); return true; };
  let diagnostics;
  try {
    diagnostics = observeBrowser(h.browser, { ledger, limits: { ...baseLimits, browsers: 0 }, emit: line => lines.push(line) });
  } finally {
    process.stderr.write = originalWrite;
  }
  assert.equal(h.browser.newPage, originalBrowserNewPage, 'browser.newPage must not be wrapped when writer creation failed');
  const page = await h.browser.newPage();
  assert.equal(page.listenerCount('console'), 0);
  page.waitError = new Error('native failure');
  await assert.rejects(page.waitForSelector('#x'), /native failure/);
  assert.equal(page.evaluateCalls, 0, 'no DOM capture when writer creation returned null');
  await diagnostics.close();
  assert.ok(lines.join('').includes('browser diagnostic ledger exhausted or unusable'));
});

test('launchBrowser observes real launches unconditionally (not gated on DIAGNOSTIC_PROBE_FAIL)', async t => {
  const fixtureSource = fs.readFileSync(fileURLToPath(new URL('./helpers/browser-fixture.mjs', import.meta.url)), 'utf8');
  assert.match(fixtureSource, /observeBrowser\(browser\)/);
  assert.doesNotMatch(fixtureSource, /DIAGNOSTIC_PROBE_FAIL/);

  const ledger = tempRoot(t, 'fix965-launch-observe-');
  const scope = new FixtureScope({ ledger: path.join(ledger, 'receipts') });
  fs.mkdirSync(path.join(ledger, 'receipts'), { recursive: true });
  const previousLedger = process.env.PINVOU_CI_RESOURCE_LEDGER;
  const previousProbe = process.env.DIAGNOSTIC_PROBE_FAIL;
  delete process.env.DIAGNOSTIC_PROBE_FAIL;
  process.env.PINVOU_CI_RESOURCE_LEDGER = ledger;
  t.after(() => {
    if (previousLedger === undefined) delete process.env.PINVOU_CI_RESOURCE_LEDGER;
    else process.env.PINVOU_CI_RESOURCE_LEDGER = previousLedger;
    if (previousProbe !== undefined) process.env.DIAGNOSTIC_PROBE_FAIL = previousProbe;
  });
  const child = Object.assign(new EventEmitter(), { exitCode: 0, signalCode: null });
  const fake = Object.assign(new EventEmitter(), {
    connected: true,
    process: () => child,
    pages: async () => [],
    browserContexts: () => [],
    async close() { this.connected = false; child.emit('close'); },
  });
  const createDirectory = () => ({ path: path.join(ledger, 'profile'), remove() {} });
  const browser = await launchBrowser(async () => fake, {}, { scope, createDirectory });
  const root = path.join(ledger, 'browser-diagnostics');
  assert.ok(fs.existsSync(root) && fs.readdirSync(root).some(name => name.startsWith('browser-')), 'real launchBrowser must create browser diagnostics directory');
  await browser.close();
  await scope.close();
  const dir = fs.readdirSync(root).find(name => name.startsWith('browser-'));
  assert.ok(fs.existsSync(path.join(root, dir, 'summary.txt')), 'diagnostics summary written on browser close');
});
