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
  assertNoPostDoubleDashCargoTarget,
  configSpecs,
  prepareTauriArgs,
  SHORT_VALUE_CHARS,
  TAURI_SPACE_RUN_FLAGS,
  TAURI_VALUE_FLAGS,
} = require("../scripts/tauri/build.js");

// POSIX cargo shim + minimal VALID Tauri project fixture. Running the real CLI
// in an EMPTY directory made `loads:false` rows pass only because Tauri died
// with SIGABRT ("Couldn't recognize the current folder as a Tauri project")
// before reaching a runner. In this fixture the CLI recognizes the project,
// parses argv, and either fails config read (exit 2) or invokes `cargo run`
// through the shim (recorded to a JSON-lines argv log, exit 0, no compilation).
function writeTauriCargoShimFixture(root) {
  const projectDir = path.join(root, "proj");
  const tauriDir = path.join(projectDir, "src-tauri");
  const binDir = path.join(root, "bin");
  fs.mkdirSync(tauriDir, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(
    path.join(projectDir, "package.json"),
    JSON.stringify({ name: "pinvou-cli-diff", version: "1.0.0" }),
  );
  fs.writeFileSync(
    path.join(tauriDir, "tauri.conf.json"),
    JSON.stringify({
      $schema: "https://schema.tauri.app/config/2",
      productName: "pinvou-cli-diff",
      version: "1.0.0",
      identifier: "com.pinvou.clidiff",
      build: { beforeBuildCommand: "", beforeDevCommand: "" },
      bundle: { active: false, targets: [] },
    }),
  );
  fs.writeFileSync(
    path.join(tauriDir, "Cargo.toml"),
    '[package]\nname = "pinvou-cli-diff"\nversion = "0.1.0"\nedition = "2021"\n',
  );
  // Tauri CLI compares cargo metadata `manifest_path` against its canonicalized
  // `tauri_dir` (`/private/var/...` vs `os.tmpdir()`'s `/var/...` on macOS).
  const canonicalTauriDir = fs.realpathSync(tauriDir);
  const metadata = JSON.stringify({
    packages: [{
      id: "path+file:///pinvou-cli-diff#0.1.0",
      name: "pinvou-cli-diff",
      version: "0.1.0",
      source: null,
      targets: [{
        name: "pinvou-cli-diff",
        kind: ["bin"],
        crate_types: ["bin"],
        required_features: [],
      }],
      dependencies: [],
      features: {},
      manifest_path: path.join(canonicalTauriDir, "Cargo.toml"),
    }],
    workspace_members: ["path+file:///pinvou-cli-diff#0.1.0"],
    resolve: { root: "path+file:///pinvou-cli-diff#0.1.0", nodes: [] },
    target_directory: path.join(canonicalTauriDir, "target"),
    workspace_root: canonicalTauriDir,
  });
  const shimJs = path.join(binDir, "cargo-shim.js");
  fs.writeFileSync(shimJs, [
    'const fs = require("node:fs");',
    "const argv = process.argv.slice(2);",
    'fs.appendFileSync(process.env.CARGO_SHIM_LOG, JSON.stringify(argv) + "\\n");',
    'if (argv[0] === "metadata") {',
    `  process.stdout.write(${JSON.stringify(metadata)});`,
    "}",
  ].join("\n"), "utf8");
  const cargoBin = path.join(binDir, "cargo");
  fs.writeFileSync(
    cargoBin,
    `#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(shimJs)} "$@"\n`,
    { mode: 0o755 },
  );
  const logFile = path.join(root, "cargo-argv.jsonl");
  const env = {
    ...process.env,
    PATH: binDir + path.delimiter + process.env.PATH,
    CARGO_SHIM_LOG: logFile,
    RUST_BACKTRACE: "0",
  };
  const run = (cliArgs) => {
    fs.writeFileSync(logFile, "");
    const result = spawnSync(process.execPath, [cliPath, ...cliArgs], {
      cwd: projectDir,
      env,
      encoding: "utf8",
      timeout: 20_000,
      maxBuffer: 4 * 1024 * 1024,
    });
    const calls = fs.readFileSync(logFile, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line));
    const cargoActionCalls = calls.filter(
      (args) => args[0] !== "metadata" && args[0] !== "--version" && args[0] !== "-V",
    );
    return { result, cargoActionCalls };
  };
  return { projectDir, run };
}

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

const shimSkipOptions = skipReason !== null
  ? [{ skip: skipReason }]
  : process.platform === "win32"
    ? [{ skip: "cargo-shim differential uses a POSIX shell wrapper for cargo" }]
    : [];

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
// against real clap parsing — without compiling Cargo sources. Each case runs
// in a minimal VALID Tauri project with a PATH `cargo` shim (see
// `writeTauriCargoShimFixture`):
// - when clap binds `--config` to `dev`, value validation fails with exit 2 and
//   `failed to read configuration file <marker>` BEFORE any cargo action runs;
// - when `--config` sits after dev's first bare runner positional, clap streams
//   it to the runner: the CLI reaches `cargo run` (recorded by the shim with
//   `--config <marker>` in its argv) and exits 0 without reading `<marker>` as a
//   Tauri config. Oracle assertions reject signal death / Rust panics explicitly
//   so an early crash can never masquerade as `loads: false`.
// A flag-first `--config` positive control keeps the probe from passing on a
// broken harness that never loads configs at all.
test(
  "tauri dev runner boundary and greedy value runs match pinned CLI parsing",
  ...shimSkipOptions,
  () => {
    const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), "tauri-cli-diff-"));
    const fixture = writeTauriCargoShimFixture(probeDir);
    const marker = path.join(probeDir, "marker-not-present-7c19.conf.json");
    try {
      const control = fixture.run(["dev", "--config", marker]);
      assert.equal(control.result.status, 2, `control must fail config read (stderr: ${control.result.stderr})`);
      assert.ok(
        control.result.stderr.includes(marker)
          && control.result.stderr.includes("failed to read configuration file"),
        `control must prove the oracle reports --config loads via marker read: ${control.result.stderr}`,
      );
      assert.deepEqual(control.cargoActionCalls, [], "config read fails before cargo run/build");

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
        // A lone `-` is consumed as a feature VALUE by clap (and the run keeps
        // consuming following non-dash words), so later --config still loads.
        { argv: ["dev", "-f", "-", "--config", marker], loads: true },
        { argv: ["dev", "-f", "-", "extra", "--config", marker], loads: true },
        { argv: ["dev", "-f", "-", "runnerpos", "--config", marker], loads: true },
        { argv: ["dev", "--features", "-", "--config", marker], loads: true },
        { argv: ["dev", "-f", "-", "-c", marker], loads: true },
      ];
      for (const { argv, loads } of cases) {
        const { result, cargoActionCalls } = fixture.run(argv);
        assert.equal(result.error, undefined, `spawn failed for ${JSON.stringify(argv)}: ${result.error}`);
        assert.equal(result.signal, null, `CLI died by signal ${result.signal} for ${JSON.stringify(argv)}: ${result.stderr}`);
        assert.doesNotMatch(
          result.stderr,
          /panicked|Couldn't recognize the current folder/u,
          `CLI crashed before flag/runner boundary for ${JSON.stringify(argv)}: ${result.stderr}`,
        );
        const oracleLoads = result.status === 2
          && result.stderr.includes("failed to read configuration file")
          && result.stderr.includes(marker);
        assert.equal(
          oracleLoads,
          loads,
          `oracle expectation drifted for ${JSON.stringify(argv)} (status=${result.status}, stderr=${result.stderr})`,
        );
        if (loads) {
          assert.equal(result.status, 2, `loads:true must fail config read for ${JSON.stringify(argv)}`);
          assert.deepEqual(
            cargoActionCalls,
            [],
            `loads:true must fail before reaching a cargo runner: ${JSON.stringify(cargoActionCalls)}`,
          );
        } else {
          assert.equal(
            result.status,
            0,
            `loads:false must complete the runner boundary cleanly for ${JSON.stringify(argv)}: ${result.stderr}`,
          );
          const runnerCalls = cargoActionCalls.filter((call) => call[0] === "run");
          assert.ok(runnerCalls.length > 0, `loads:false must reach cargo run: ${JSON.stringify(cargoActionCalls)}`);
          assert.ok(
            runnerCalls.some((call) => {
              const at = call.indexOf("--config");
              return at !== -1 && call[at + 1] === marker;
            }),
            `streamed --config ${marker} must reach the cargo runner argv: ${JSON.stringify(runnerCalls)}`,
          );
        }
        assert.deepEqual(
          configSpecs(argv),
          loads ? [marker] : [],
          `configSpecs must match CLI --config binding for ${JSON.stringify(argv)}`,
        );
      }

      // `-b` greedy space run: `bogus` first makes clap reject the value run at
      // arg-parse on every host (before project lookup, exit 2, naming --bundles).
      const bundlesProbe = fixture.run(["build", "-b", "bogus", "nsis"]);
      assert.equal(bundlesProbe.result.status, 2, `invalid -b run must exit 2: ${bundlesProbe.result.stderr}`);
      assert.match(bundlesProbe.result.stderr, /invalid value 'bogus' for '--bundles/u);
    } finally {
      fs.rmSync(probeDir, { recursive: true, force: true });
    }
  },
);

// Differential proof of P2-2 and the `--bundles none` post-`--` scan boundary
// against the real lockfile-pinned CLI 2.13.0 with the cargo argv recorder.
test(
  "tauri build forwards post--- --target to cargo but looks in target/release, while post--- -bnsis reaches cargo",
  ...shimSkipOptions,
  () => {
    const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), "tauri-target-diff-"));
    const fixture = writeTauriCargoShimFixture(probeDir);
    const wrapperOptions = {
      platform: "linux",
      architecture: "x64",
      stageRuntime: () => null,
      skipLinuxAsr: true,
      skipKnowledgeHost: true,
    };
    try {
      // P2-2 root cause: Tauri passes `--target aarch64-...` to cargo, yet
      // Tauri itself computes the artifact path from its OWN (unset) target
      // and reports `target/release/<bin>` — NOT `target/<triple>/release/`.
      const postTargetArgv = ["build", "--no-bundle", "--", "--target", "aarch64-unknown-linux-gnu"];
      const { result: postTarget, cargoActionCalls } = fixture.run(postTargetArgv);
      assert.equal(postTarget.status, 0, `CLI with post--- target must exit 0 under shim: ${postTarget.stderr}`);
      assert.equal(postTarget.signal, null);
      const buildCalls = cargoActionCalls.filter((call) => call[0] === "build");
      assert.ok(buildCalls.length > 0, `expected cargo build invocation: ${JSON.stringify(cargoActionCalls)}`);
      assert.ok(
        buildCalls.some((call) => {
          const at = call.indexOf("--target");
          return at !== -1 && call[at + 1] === "aarch64-unknown-linux-gnu";
        }),
        `cargo must receive post-\"--\" --target: ${JSON.stringify(buildCalls)}`,
      );
      assert.match(
        postTarget.stderr,
        /Built application at: .*[/\\]target[/\\]release[/\\]pinvou-cli-diff/u,
        `Tauri still looks in target/release (host dir): ${postTarget.stderr}`,
      );
      assert.doesNotMatch(postTarget.stderr, /target[/\\]aarch64-unknown-linux-gnu[/\\]release/u);

      // Wrapper refuses the shape cleanly before any CLI/runner invocation.
      assert.throws(
        () => assertNoPostDoubleDashCargoTarget(postTargetArgv),
        /BEFORE -- to Tauri/u,
      );
      assert.throws(
        () => prepareTauriArgs(postTargetArgv, wrapperOptions),
        /BEFORE -- to Tauri/u,
      );

      // `bundlesNonePlan` non-regression: translated `--no-bundle` plus a
      // post-`--` `-bnsis` passes the real CLI and reaches cargo/runner exit 0.
      const bundlesArgv = ["build", "--bundles", "none", "--", "-bnsis"];
      const preparedBundles = prepareTauriArgs(bundlesArgv, wrapperOptions);
      const bundlesRun = fixture.run(preparedBundles);
      assert.equal(
        bundlesRun.result.status,
        0,
        `post-wrapper argv must pass real CLI arg-parse and reach cargo: ${bundlesRun.result.stderr}`,
      );
      assert.equal(bundlesRun.result.signal, null);
      const bundlesBuilds = bundlesRun.cargoActionCalls.filter((call) => call[0] === "build");
      assert.ok(
        bundlesBuilds.some((call) => call.includes("-bnsis")),
        `cargo runner must receive post--- -bnsis: ${JSON.stringify(bundlesRun.cargoActionCalls)}`,
      );

      // `--target-dir` after `--` is NOT a `--target` refusal trigger and
      // reaches cargo verbatim too.
      const targetDirArgv = ["build", "--no-bundle", "--", "--target-dir", "custom-cargo-out"];
      const preparedTargetDir = prepareTauriArgs(targetDirArgv, wrapperOptions);
      assert.doesNotThrow(() => prepareTauriArgs(targetDirArgv, wrapperOptions));
      const targetDirRun = fixture.run(preparedTargetDir);
      assert.equal(targetDirRun.result.status, 0, `cargo --target-dir must pass: ${targetDirRun.result.stderr}`);
      assert.ok(
        targetDirRun.cargoActionCalls.some(
          (call) => call[0] === "build" && call.includes("--target-dir") && call.includes("custom-cargo-out"),
        ),
      );
    } finally {
      fs.rmSync(probeDir, { recursive: true, force: true });
    }
  },
);
