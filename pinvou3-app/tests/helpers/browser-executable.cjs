'use strict';

// CJS bridge for the smoke browser discovery helper: the .mjs module stays the
// single source of truth for the candidate list. require() of ESM is unflagged
// only from Node 22.12 (CI pins Node 24), so an older runtime gets an
// actionable, distinguishable error the requiring smoke can turn into its own
// SKIP. A required module must never call process.exit: that would crash the
// worker mid-suite before the smoke can print anything.
if (!process.features || process.features.require_module !== true) {
  const error = new Error(`browser discovery needs Node >= 22.12 (require of ESM); this is ${process.version}. Upgrade Node to run the CommonJS smokes.`);
  error.code = 'PINVOU_BROWSER_DISCOVERY_UNSUPPORTED_NODE';
  console.error(`SKIP: ${error.message}`);
  throw error;
}

module.exports = require('./browser-executable.mjs');
