// Controlled real-browser evidence probe. No remote resources or application data.
import * as puppeteer from './puppeteer-fixture.mjs';
import { createServer } from './http-fixture.mjs';
import { fixtureScope } from './fixture-scope.mjs';
import { closeTeardownLegs } from './browser-diagnostics.mjs';
import assert from 'node:assert/strict';

// A deliberate or unexpected assertion failure keeps the historical 27. A
// teardown failure on an otherwise green run must not alias it.
const PRIMARY_EXIT = 27;
const TEARDOWN_EXIT = 28;

const runScenario = async (browser, server, fail) => {
  const page = await browser.newPage();
  await page.goto(`http://127.0.0.1:${server.address().port}/?token=query-private`);
  await page.evaluate(async () => {
    console.error('controlled console failure token=console-private');
    await fetch('/unavailable?token=request-private');
    try { await fetch('/reset?token=request-private'); } catch { /* deliberate connection failure */ }
    setTimeout(() => { throw new Error('controlled page exception'); }, 0);
    setTimeout(() => { window.probeDone = true; }, 10);
  });
  await page.waitForFunction(() => window.probeDone);
  await assert.rejects(page.waitForSelector('#controlled-missing-element', { timeout: 25 }), /Waiting for selector/);
  assert.equal(await page.$eval('input', node => getComputedStyle(node).visibility), 'visible');
  assert.equal(await page.$eval('input', node => node.value), 'input-private');
  if (fail === '1') throw new Error('controlled primary assertion');
};

let browser;
let primary = null;
const scenarios = {};
try {
  const server = createServer((request, response) => {
    if (request.url.startsWith('/reset')) { request.socket.destroy(); return; }
    if (request.url.startsWith('/unavailable')) { response.writeHead(503); response.end('controlled unavailable'); return; }
    response.setHeader('Content-Type', 'text/html');
    response.end('<!doctype html><title>diagnostic probe</title><body><h1>controlled fixture DOM</h1><input value="input-private"><textarea>textarea-private</textarea><p data-private>marked-private</p></body>');
  });
  await new Promise(resolve => { server.listen(0, '127.0.0.1', resolve); });
  browser = await puppeteer.launch({ executablePath: process.env.CHROME, headless: true, args: ['--no-sandbox', '--disable-gpu'] });
  // Every requested scenario runs on this one launched browser: a second
  // launch would double the wall time this probe costs the suite.
  for (const fail of (process.env.DIAGNOSTIC_PROBE_FAIL ?? '0').split(',')) {
    try {
      await runScenario(browser, server, fail);
      scenarios[fail] = 'success';
    } catch (error) {
      console.error(error.message);
      const controlled = fail === '1' && error.message === 'controlled primary assertion';
      scenarios[fail] = controlled ? 'controlled primary failure' : 'unexpected failure';
      primary ??= controlled ? new Error('controlled primary assertion') : error;
    }
  }
} catch (error) {
  console.error(error.message);
  primary = error;
}
if (primary) process.exitCode = PRIMARY_EXIT;
// Independent legs: a rejecting browser close must not skip the scope close
// (its released receipts are the evidence this probe exists to produce), and a
// teardown error must not mask the primary exit code.
const teardownFailures = await closeTeardownLegs([
  () => browser?.close(),
  () => fixtureScope.close(),
], { onFailure: () => { if (!process.exitCode) process.exitCode = TEARDOWN_EXIT; } });
// Machine-readable outcome: a teardown failure stays visible even when the
// primary exit code wins.
console.log(JSON.stringify({ scenarios, primary: primary?.message ?? null, teardownFailures: teardownFailures.length }));
