'use strict';

// CJS bridge for the smoke browser discovery helper: the .mjs module stays the
// single source of truth for the candidate list. require() of ESM is unflagged
// only from Node 22.12 (CI pins Node 24), so an older runtime gets an
// actionable SKIP instead of a bare ERR_REQUIRE_ESM stack before any smoke can
// print its own skip message.
if (!process.features || process.features.require_module !== true) {
  console.error(`SKIP: browser discovery needs Node >= 22.12 (require of ESM); this is ${process.version}. Upgrade Node to run the CommonJS smokes.`);
  process.exit(2);
}

module.exports = require('./browser-executable.mjs');
