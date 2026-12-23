import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import react from '@vitejs/plugin-react';
import * as puppeteer from './helpers/puppeteer-fixture.mjs';
import { createServer } from './helpers/vite-fixture.mjs';
import { findBrowserExecutable } from './helpers/browser-executable.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const chrome = findBrowserExecutable();

if (!chrome) {
  console.error('SKIP: 未找到 chromium/chrome，可用 env CHROME=/path/to/chromium 指定');
  process.exit(2);
}

const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-timeline-virtualization-'));
let browser;
let server;

try {
  server = await createServer({
    root: appRoot,
    configFile: false,
    appType: 'mpa',
    logLevel: 'error',
    plugins: [react()],
    // host/port/strictPort/watch are set by helpers/vite-fixture.mjs, which
    // overrides every caller-supplied server key; passing them here is dead config.
  });
  await server.listen();
  const address = server.httpServer.address();
  browser = await puppeteer.launch({
    executablePath: chrome,
    headless: 'new',
    userDataDir: profile,
    args: ['--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check'],
  });
  const page = await browser.newPage();
  await page.goto(
    `http://127.0.0.1:${address.port}/tests/fixtures/conversation_timeline_performance.html`,
    { waitUntil: 'networkidle0', timeout: 30_000 },
  );
  await page.waitForFunction(() => Boolean(window.__PINVOU_TIMELINE_PERFORMANCE__), { timeout: 10_000 });

  const initialLongMount = await page.evaluate(
    () => window.__PINVOU_TIMELINE_PERFORMANCE__.runInitialLongMount(),
  );
  assert.equal(initialLongMount.virtualized, true, 'an initially long timeline must virtualize before its scroll ref is populated');
  assert.ok(initialLongMount.nodes <= 2_500, `initial long timeline mounted too many nodes: ${initialLongMount.nodes}`);

  const shortTimeline = await page.evaluate(() => window.__PINVOU_TIMELINE_PERFORMANCE__.run(50));
  assert.equal(shortTimeline.virtualRows, 0, 'short conversations must keep normal document flow');
  assert.ok(shortTimeline.topIndexes.includes(0) && shortTimeline.bottomIndexes.includes(49));
  assert.equal(shortTimeline.shortContentVisibility, 'auto', 'short conversations keep their existing content-visibility optimization');

  const longTimeline = await page.evaluate(() => window.__PINVOU_TIMELINE_PERFORMANCE__.run(1000));
  assert.ok(longTimeline.nodes <= 2_500, `resident DOM exceeded budget: ${longTimeline.nodes}`);
  assert.ok(longTimeline.maxResidentNodes <= 2_500, `scrolling DOM exceeded budget: ${longTimeline.maxResidentNodes}`);
  assert.ok(longTimeline.maxResidentVirtualRows <= 40, `too many virtual rows stayed mounted: ${longTimeline.maxResidentVirtualRows}`);
  assert.equal(longTimeline.tailUpdated, true, 'the mounted final turn must receive updates');
  assert.ok(longTimeline.topIndexes.includes(0), 'scrolling to the top must mount the first turn');
  assert.ok(longTimeline.middleIndexes.some(index => index > 200 && index < 800), 'middle scrolling must mount middle turns');
  assert.equal(longTimeline.middleRowUnderViewport, true,
    `a virtual row must sit at its owned offset under the viewport at a mid-history offset `
    + `(in-view rows: ${longTimeline.middleRowsInViewport}; dropped positioning classes must fail here)`);
  assert.ok(longTimeline.bottomIndexes.includes(999), 'scrolling to the bottom must mount the final turn');
  assert.ok(Math.abs(longTimeline.bottomDistanceAfterMount) <= 1, `initial bottom drifted by ${longTimeline.bottomDistanceAfterMount}px`);
  assert.ok(Math.abs(longTimeline.measuredGap - 28) <= 1, `virtual row gap was ${longTimeline.measuredGap}px instead of 28px`);
  assert.ok(Math.abs(longTimeline.scrollMargin - 96) <= 1, `scroll margin was ${longTimeline.scrollMargin}px instead of 96px`);
  assert.ok(
    longTimeline.virtualContentVisibility.every(value => value === 'visible'),
    `virtual rows must use measured layout instead of content-visibility placeholders: ${longTimeline.virtualContentVisibility.join(', ')}`,
  );
  assert.ok(Math.abs(longTimeline.topTransformOffset) <= 1, `first row transform missed the header offset by ${longTimeline.topTransformOffset}px`);
  assert.ok(Math.abs(longTimeline.topScrollTop) <= 1, `top scroll position drifted by ${longTimeline.topScrollTop}px`);

  const busyFallbackLiveTail = await page.evaluate(
    () => window.__PINVOU_TIMELINE_PERFORMANCE__.runBusyFallbackLiveTail(),
  );
  assert.equal(busyFallbackLiveTail.liveTailPresent, true,
    'a busy tail without a terminal must render through the live-tail escape (component busy wiring)');
  assert.equal(busyFallbackLiveTail.liveTurnOutsideRows, true,
    'the live tail turn must never render inside a virtual row');
  assert.equal(busyFallbackLiveTail.releasedTailGone, true,
    'releasing busy must return the tail to the virtualized history');
  assert.equal(busyFallbackLiveTail.releasedTurnInRows, true,
    'the released tail turn must mount as a virtual row');

  const completionMigration = await page.evaluate(
    () => window.__PINVOU_TIMELINE_PERFORMANCE__.runCompletionMigration(),
  );
  assert.equal(completionMigration.sameElement, true, 'live tail DOM identity must survive completion');
  assert.equal(completionMigration.statePreserved, true, 'live tail local UI state must survive completion');
  assert.equal(completionMigration.mountPreserved, true, 'live tail React subtree must not remount');
  // The completing row's first estimate must be seeded with the live tail's
  // last measured height (the default 240px estimate would read far lower).
  assert.ok(completionMigration.immediateRowSize >= completionMigration.liveTailHeight - 4,
    `row estimate was not seeded from the live tail: size ${completionMigration.immediateRowSize}px vs live tail ${completionMigration.liveTailHeight}px`);
  assert.ok(Math.abs(completionMigration.immediateBottomDistance) <= 1, `live tail completion drifted immediately by ${completionMigration.immediateBottomDistance}px`);
  assert.ok(Math.abs(completionMigration.bottomDistance) <= 1, `completed live tail drifted by ${completionMigration.bottomDistance}px`);

  const selectedCompletion = await page.evaluate(
    () => window.__PINVOU_TIMELINE_PERFORMANCE__.runSelectedCompletion(),
  );
  assert.equal(selectedCompletion.selected, 'selected', 'completion must retain the native selection');
  assert.ok(selectedCompletion.beforeGap > 100, 'continued output must move beyond the selected reading position');
  // Completing removes the processing badge and remeasures rows. Allow one
  // line of natural layout change, but never following into the appended output.
  assert.ok(selectedCompletion.afterGap > 100, 'completion must not force the selected reader to the bottom');
  assert.ok(Math.abs(selectedCompletion.afterSelectionTop - selectedCompletion.beforeSelectionTop) <= 32,
    `virtual completion scrolled away from the selected reader: ${JSON.stringify(selectedCompletion)}`);

  const crossing = await page.evaluate(
    () => window.__PINVOU_TIMELINE_PERFORMANCE__.runThresholdCrossing(),
  );
  assert.equal(crossing.beforeVirtual, false, 'the pre-crossing timeline must be in normal flow');
  assert.equal(crossing.afterVirtual, true, 'crossing the turn threshold must flip the timeline into virtualization');
  // The initialOffset handoff removes the deterministic teleport to the top
  // (a reader at 5000px used to land at 0). What remains is the disclosed
  // estimate drift from the remount onto 240px row estimates, so pin "same
  // neighborhood" instead of an exact offset.
  assert.ok(Math.abs(crossing.immediateScrollTop - crossing.beforeScrollTop) <= 1500,
    `crossing the threshold teleported a mid-history reader: ${crossing.beforeScrollTop}px -> ${crossing.immediateScrollTop}px`);
  assert.ok(crossing.settledScrollTop > 0,
    `crossing the threshold collapsed the position after paint: settled at ${crossing.settledScrollTop}px`);
  assert.ok(Math.abs(crossing.settledScrollTop - crossing.immediateScrollTop) <= 1500,
    `crossing the threshold drifted between attach and paint: ${crossing.immediateScrollTop}px -> ${crossing.settledScrollTop}px`);

  console.log('conversation timeline virtualization smoke passed', JSON.stringify({ longTimeline, completionMigration }));
} catch (error) {
  console.error('FAIL:', error?.stack || error);
  process.exitCode = 1;
} finally {
  // Teardown legs are independent: one rejecting close must not skip the
  // rest (leaking the chrome profile) or replace the original failure with
  // a secondary stack.
  const teardownErrors = [];
  if (browser) { try { await browser.close(); } catch (error) { teardownErrors.push(error); } }
  if (server) { try { await server.close(); } catch (error) { teardownErrors.push(error); } }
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
