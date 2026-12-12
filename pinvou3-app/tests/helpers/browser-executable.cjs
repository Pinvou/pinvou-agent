'use strict';

// CJS bridge for the smoke browser discovery helper: the .mjs module stays the
// single source of truth for the candidate list. require() of ESM is unflagged
// only from Node 22.12 (CI pins Node 24), and every CommonJS smoke requires
// this helper unguarded at top level before creating any resource, so an older
// runtime cannot turn the failure into its own SKIP: the bridge has to own the
// repo-wide contract itself: line-start SKIP marker plus exit 2.
// scripts/run-user-journey-tests.sh treats that pairing as a skip;
// scripts/run-frontend-smokes.mjs instead suppresses its retry on exit 2 and
// still reports the lane red - there the marker makes the failure name its
// cause instead of a bare throw's stack. Exiting here is safe because no
// consumer has created a fixture resource at require time.
if (!process.features || process.features.require_module !== true) {
  console.error(`SKIP: browser discovery needs Node >= 22.12 (require of ESM); this is ${process.version}. Upgrade Node to run the CommonJS smokes.`);
  process.exit(2);
}

module.exports = require('./browser-executable.mjs');
