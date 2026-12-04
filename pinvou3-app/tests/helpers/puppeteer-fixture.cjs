'use strict';

// Shared CJS puppeteer loader for the smokes. Tries the direct require first,
// then the npx cache, wrapping whichever module resolves through the browser
// fixture so every launched browser joins the shared teardown scope. Throws
// when neither path finds puppeteer-core; smokes translate that into their
// SKIP contract. The per-file copies this absorbs had drifted in their
// candidate handling - keep the fallback here so there is one to update.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { wrapNative } = require('./browser-fixture.cjs');

function loadPuppeteerCore() {
  try {
    return require('puppeteer-core');
  } catch {
    // Fall through to the npx cache, where standalone runs leave the package
    // without a local node_modules entry.
  }
  const npx = path.join(os.homedir(), '.npm', '_npx');
  if (fs.existsSync(npx)) {
    for (const entry of fs.readdirSync(npx)) {
      const candidate = path.join(npx, entry, 'node_modules', 'puppeteer-core');
      if (fs.existsSync(candidate)) {
        try {
          return require(candidate);
        } catch {
          // Try the next cache entry.
        }
      }
    }
  }
  return null;
}

const core = loadPuppeteerCore();
if (!core) {
  throw new Error('puppeteer-core not found (local node_modules or npx cache)');
}

module.exports = wrapNative(core);
