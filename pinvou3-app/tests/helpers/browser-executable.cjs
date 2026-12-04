// CJS bridge for the smoke browser discovery helper. Node 24 (the repo floor)
// resolves ESM requires synchronously and this module has no top-level await,
// so the .mjs helper stays the single source of truth for the candidate list.
module.exports = require('./browser-executable.mjs');
