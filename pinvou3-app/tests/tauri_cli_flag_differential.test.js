// Differential pin: the wrapper's argv-classification tables must stay in
// lockstep with the pinned CLI's actual value-flag grammar.
//
// The hand-maintained mirror (TAURI_VALUE_FLAGS / SHORT_VALUE_CHARS in
// scripts/tauri/build.js) is load-bearing for the subcommand scan, the
// validated-NSIS-staging detector, and the overlay splicing. Its own
// history is the evidence it drifts: round 8 found the dev-only value
// flags (`--additional-watch-folders`, `--port`) missing because the set
// mirrored only `tauri build --help`. The membership pin in
// tauri_effective_config.test.js pins the set against a hard-coded list —
// which pins the mirror to itself and survives a CLI bump silently. THIS
// file pins the mirror to the pinned CLI itself: it parses the value flags
// out of the installed CLI's own `--help` output for every subcommand and
// asserts set equality, so the first routine `@tauri-apps/cli` refresh
// that adds, removes, or re-shapes a value flag fails loudly here instead
// of drifting the scanners silently.
//
// Skips loudly when the CLI package is not resolvable (a bare checkout
// without node_modules); CI always runs after `npm ci`.

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");

const {
  SHORT_VALUE_CHARS,
  TAURI_VALUE_FLAGS,
} = require("../scripts/tauri/build.js");

let cliPath;
try {
  cliPath = require.resolve("@tauri-apps/cli/tauri.js");
} catch {
  console.log("    # skipped: @tauri-apps/cli is not installed; the flag differential cannot run");
  process.exit(0);
}

// Parse one help line into {long, short, valueTakes}. Value-taking is the
// clap help convention: a `<NAME>` / `[<NAME>...]` placeholder after the
// flag name. A bare trailing `...` with no placeholder (`-v, --verbose...`)
// is a count flag, not a value flag.
function parseHelpLine(line) {
  const match = line.match(/^\s+(?:-(\w),\s+)?--([\w-]+)([^]*)$/);
  if (!match) return null;
  const [, short, long, tail] = match;
  return {
    long,
    short: short ?? null,
    valueTakes: tail.includes("<"),
  };
}

const cliLongValueFlags = new Set();
const cliShortValueChars = new Set();
const cliBooleanShorts = new Set();
for (const subcommand of ["build", "bundle", "dev"]) {
  const help = spawnSync(process.execPath, [cliPath, subcommand, "--help"], {
    encoding: "utf8",
    timeout: 60_000,
    maxBuffer: 4 * 1024 * 1024,
  });
  assert.equal(help.status, 0, `tauri ${subcommand} --help must exit 0 (stderr: ${help.stderr})`);
  for (const line of help.stdout.split("\n")) {
    const parsed = parseHelpLine(line);
    if (!parsed) continue;
    if (parsed.valueTakes) {
      cliLongValueFlags.add(`--${parsed.long}`);
      if (parsed.short) cliShortValueChars.add(parsed.short);
    } else if (parsed.short) {
      cliBooleanShorts.add(parsed.short);
    }
  }
}

// Set equality, both directions: a missing member lets its value shadow a
// real subcommand (round-8 dev-flag hole); a stale member makes the
// scanners skip a token the CLI would classify differently.
const byByteOrder = (left, right) => (left < right ? -1 : left > right ? 1 : 0);
assert.deepEqual(
  [...cliLongValueFlags].sort(byByteOrder),
  [...TAURI_VALUE_FLAGS].filter((flag) => flag.startsWith("--")).sort(byByteOrder),
  "TAURI_VALUE_FLAGS long members drifted from the pinned CLI's value flags"
    + ` (CLI: ${[...cliLongValueFlags].sort(byByteOrder).join(", ")})`,
);
assert.deepEqual(
  [...cliShortValueChars].sort(byByteOrder),
  [...SHORT_VALUE_CHARS].sort(byByteOrder),
  "SHORT_VALUE_CHARS drifted from the pinned CLI's value-taking shorts"
    + ` (CLI: ${[...cliShortValueChars].sort(byByteOrder).join(", ")})`,
);
// The wrapper sets must not contain shorts the CLI resolves as booleans or
// count flags (`-v` is a count flag; `-d`/`-e` are booleans).
for (const boolShort of cliBooleanShorts) {
  assert.ok(
    !SHORT_VALUE_CHARS.has(boolShort),
    `-${boolShort} is boolean/count upstream and must not sit in SHORT_VALUE_CHARS`,
  );
}
console.log(`    # pinned against @tauri-apps/cli at ${cliPath}`);
console.log(
  `    # CLI value flags: ${[...cliLongValueFlags].sort(byByteOrder).join(", ")}`,
);
