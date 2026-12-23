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
// that adds, removes, or reshapes a value flag into a boolean fails loudly
// here instead of drifting the scanners silently. Round 10 adds two more
// nets: the optional-multi ARITY class (`[<X>...]` — the space-run family
// the dev boundary consumes as a run; a bump that re-arms a single-value
// flag as a run flips that boundary into a fail-open hole while the
// membership assertions above stay green), and the ROOT help (a root-local
// value flag could shadow the subcommand with no earlier bare token, which
// no subcommand help exposes). What still has no automated net here is a
// required-to-optional arity reshape and the group-consumption grammar —
// the CLI-bump runbook in docs/fork-modifications.md owns those.
//
// Skips loudly when the CLI package is not resolvable (a bare checkout
// without node_modules); CI always runs after `npm ci`. Round 9: the CLI
// resolution therefore runs before test registration and a missing package
// registers the suite with `{ skip: reason }`, so node --test reports
// `# skipped 1` for a bare checkout instead of counting the old
// console.log + process.exit(0) path as a pass.

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");

const {
  configSpecs,
  SHORT_VALUE_CHARS,
  TAURI_SPACE_RUN_FLAGS,
  TAURI_VALUE_FLAGS,
} = require("../scripts/tauri/build.js");

// Resolve the CLI before registering the test: the skip decision must be
// part of the registration options, not a mid-file exit, or node --test
// counts the skipped file as a pass.
let cliPath = null;
let skipReason = null;
try {
  cliPath = require.resolve("@tauri-apps/cli/tauri.js");
} catch {
  skipReason = "@tauri-apps/cli is not installed; the flag differential cannot run";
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
    // `<X>` is a required single value; `[<X>...]` is clap's optional-multi
    // spelling (the greedy space run).
    multiValue: /\[<[^>]+>\.{3}\]/u.test(tail),
  };
}

test(
  "tauri CLI flag differential",
  // The skip option must be absent entirely when there is nothing to skip:
  // a present-but-falsy `skip` (even `null`) makes node --test report a
  // failing run as `# SKIP` with exit 0, masking a real red as a skip.
  ...(skipReason === null ? [] : [{ skip: skipReason }]),
  () => {
    const cliLongValueFlags = new Set();
    const cliShortValueChars = new Set();
    const cliBooleanShorts = new Set();
    const cliMultiLongs = new Set();
    const cliMultiShorts = new Set();
    // The root help: the slot model assumes a root-level token can never be
    // a value flag (a root-local value flag could shadow the subcommand with
    // no earlier bare token, and no subcommand help would expose it).
    const rootHelp = spawnSync(process.execPath, [cliPath, "--help"], {
      encoding: "utf8",
      timeout: 60_000,
      maxBuffer: 4 * 1024 * 1024,
    });
    assert.equal(rootHelp.status, 0, `tauri --help must exit 0 (stderr: ${rootHelp.stderr})`);
    for (const line of rootHelp.stdout.split("\n")) {
      const parsed = parseHelpLine(line);
      if (!parsed) continue;
      assert.ok(
        !parsed.valueTakes,
        `the root help carries a value flag --${parsed.long}: the slot model assumes none exists`,
      );
    }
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
          if (parsed.multiValue) {
            cliMultiLongs.add(`--${parsed.long}`);
            if (parsed.short) cliMultiShorts.add(parsed.short);
          }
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
    // Round 9: the long-flag filter above cannot see the exact-match short
    // entries (`-b`, `-c`, `-f`, `-r`, `-t`), and the CLI-side checks pin
    // SHORT_VALUE_CHARS, not TAURI_VALUE_FLAGS — deleting a short entry left
    // this file green. The short members must be exactly the `-<char>` forms
    // of SHORT_VALUE_CHARS, so the two tables cannot drift apart either.
    assert.deepEqual(
      [...TAURI_VALUE_FLAGS].filter((flag) => !flag.startsWith("--")).sort(byByteOrder),
      [...SHORT_VALUE_CHARS].map((char) => `-${char}`).sort(byByteOrder),
      "TAURI_VALUE_FLAGS short members drifted from the -<char> forms of SHORT_VALUE_CHARS"
        + ` (mirror: ${[...TAURI_VALUE_FLAGS].filter((flag) => !flag.startsWith("--")).sort(byByteOrder).join(", ")})`,
    );
    // The wrapper sets must not contain shorts the CLI resolves as booleans or
    // count flags (`-v` is a count flag; `-d`/`-e` are booleans).
    for (const boolShort of cliBooleanShorts) {
      assert.ok(
        !SHORT_VALUE_CHARS.has(boolShort),
        `-${boolShort} is boolean/count upstream and must not sit in SHORT_VALUE_CHARS`,
      );
    }
    // Round 10: the optional-multi ARITY class. The dev boundary consumes a
    // value RUN only for the space-run family; a CLI bump that re-arms a
    // single-value flag as `[<X>...]` (e.g. --port) would flip the
    // boundary's single-value skip into a fail-open hole while the
    // membership assertions above stay green. Both directions are pinned:
    // a help-derived multi flag outside the table, and a table member the
    // CLI no longer reads as a run, both fail.
    assert.deepEqual(
      [...cliMultiLongs].sort(byByteOrder),
      [...TAURI_SPACE_RUN_FLAGS].filter((flag) => flag.startsWith("--")).sort(byByteOrder),
      "the CLI's optional-multi value flags drifted from TAURI_SPACE_RUN_FLAGS"
        + ` (CLI: ${[...cliMultiLongs].sort(byByteOrder).join(", ")})`,
    );
    assert.deepEqual(
      [...cliMultiShorts].sort(byByteOrder),
      [...TAURI_SPACE_RUN_FLAGS]
        .filter((flag) => !flag.startsWith("--"))
        .map((flag) => flag.slice(1))
        .sort(byByteOrder),
      "the CLI's optional-multi shorts drifted from TAURI_SPACE_RUN_FLAGS"
        + ` (CLI: ${[...cliMultiShorts].sort(byByteOrder).join(", ")})`,
    );
    console.log(`    # pinned against @tauri-apps/cli at ${cliPath}`);
    console.log(
      `    # CLI value flags: ${[...cliLongValueFlags].sort(byByteOrder).join(", ")}`,
    );
  },
);

// Differential probe of the dev runner boundary and greedy `-b` value run
// against real clap parsing — without compiling or syncing Cargo.toml. Each
// invocation runs with `cwd` set to a fresh EMPTY temp directory and a
// NONEXISTENT marker path as the `--config` value:
// - when clap binds `--config` to `dev`, value validation tries to read the
//   marker and exits 2 with `failed to read configuration file <marker>` in
//   stderr BEFORE any project/build step;
// - when `--config` sits after dev's first bare runner positional, clap
//   streams it to the runner (`trailing_var_arg`) and stderr never names the
//   marker (the CLI later stops on project lookup in the empty directory).
// A flag-first `--config` positive control keeps the probe from passing on a
// broken harness that never loads configs at all.
test(
  "tauri dev runner boundary and greedy value runs match pinned CLI parsing",
  ...(skipReason === null ? [] : [{ skip: skipReason }]),
  () => {
    const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), "tauri-cli-diff-"));
    const marker = path.join(probeDir, "marker-not-present-7c19.conf.json");
    const runs = (argv) => spawnSync(process.execPath, [cliPath, ...argv], {
      cwd: probeDir,
      encoding: "utf8",
      timeout: 15_000,
      maxBuffer: 4 * 1024 * 1024,
      env: { ...process.env, RUST_BACKTRACE: "0" },
    });
    try {
      const control = runs(["dev", "--config", marker]);
      assert.equal(control.status, 2, `control must fail config read (stderr: ${control.stderr})`);
      assert.ok(
        control.stderr.includes(marker) && control.stderr.includes("failed to read configuration file"),
        `control must prove the oracle reports --config loads via marker read: ${control.stderr}`,
      );

      const cases = [
        // The reported off-by-one shape: `-ef` = boolean `-e` + value short
        // `-f` at group end; `-v` dev flag; `runnerpos` first runner arg.
        { argv: ["dev", "-ef", "a", "-v", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "-vf", "a", "-v", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "--features", "a", "-v", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "-e", "-f", "a", "-v", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "-ef", "-v", "runnerpos", "--config", marker], loads: false },
        // Inline-value spellings end at their token: `runnerpos` is a runner arg.
        { argv: ["dev", "--features=a", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "-efoo", "runnerpos", "--config", marker], loads: false },
        { argv: ["dev", "-efeat", "runnerpos", "--config", marker], loads: false },
        // Greedy feature run swallows `runnerpos`, keeping `--config` a dev flag.
        { argv: ["dev", "-f", "a", "b", "runnerpos", "--config", marker], loads: true },
        { argv: ["dev", "-ef", "a", "runnerpos", "--config", marker], loads: true },
        // `--config` / `-c` before the first bare runner token belongs to dev.
        { argv: ["dev", "-ef", "a", "--config", marker, "runnerpos"], loads: true },
        { argv: ["dev", "-ef", "-c", marker, "runnerpos"], loads: true },
        { argv: ["dev", "--config", marker, "runnerpos"], loads: true },
      ];
      for (const { argv, loads } of cases) {
        const result = runs(argv);
        assert.equal(result.error, undefined, `spawn failed for ${JSON.stringify(argv)}: ${result.error}`);
        const oracleLoads = result.stderr.includes(marker);
        assert.equal(
          oracleLoads,
          loads,
          `oracle expectation drifted for ${JSON.stringify(argv)} (status=${result.status}, stderr=${result.stderr})`,
        );
        assert.deepEqual(
          configSpecs(argv),
          loads ? [marker] : [],
          `configSpecs must match CLI --config binding for ${JSON.stringify(argv)}`,
        );
      }

      // `-b` greedy space run: `bogus` first makes clap reject the value run at
      // arg-parse on every host (before project lookup, exit 2, naming --bundles).
      const bundlesProbe = runs(["build", "-b", "bogus", "nsis"]);
      assert.equal(bundlesProbe.status, 2, `invalid -b run must exit 2: ${bundlesProbe.stderr}`);
      assert.match(bundlesProbe.stderr, /invalid value 'bogus' for '--bundles/u);
    } finally {
      fs.rmSync(probeDir, { recursive: true, force: true });
    }
  },
);
