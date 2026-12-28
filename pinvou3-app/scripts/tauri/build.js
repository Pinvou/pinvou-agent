const { spawn, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const { writeEffectiveArtifacts } = require("./effective-config.js");
const {
  prepareCodexBridge,
  prepareWindowsCodexBridge,
  WINDOWS_BRIDGE_CONFIG_PATH,
} = require("./codex-bridge.js");
const {
  outputRoot: chromeDevtoolsMcpOutputRoot,
  prepareChromeDevtoolsMcp,
} = require("./chrome-devtools-mcp.js");
const {
  APP_ROOT,
  platformArchitectureConfigPath,
  platformConfigPath,
} = require("./platform-config.js");
const { linuxStartupWindowConfigSpec } = require("./startup-window-config.js");
const { prepareLinuxAsrRuntime } = require("./linux-asr-runtime.js");
const { prepareKnowledgeHost } = require("./knowledge-host.js");
const { WRAPPER_ENV } = require("./require-wrapper.js");
const { stageWindowsInstaller } = require("./windows-installer.js");
const {
  describeWindowsRuntime,
  stageWindowsOnnxRuntime,
  stageWindowsRuntime,
} = require("./windows-runtime.js");

const TAURI_ROOT = path.join(APP_ROOT, "src-tauri");
// The staging config path is spelled out in three places (this file,
// stage-resources.ps1 and the package.json bundle:nsis scripts); the suffix
// below is the detector's half of that contract.
const NSIS_STAGING_CONFIG_SUFFIX =
  "/src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json";
const NSIS_STAGING_HOOKS_REFERENCE = "target/release/nsis-stage/installer-hooks.nsh";
const RUST_TOOLCHAIN_CONFIG_PATH = path.join(APP_ROOT, "src-tauri", "rust-toolchain.toml");
const RUST_TOOLCHAIN_SCRIPT_PATH = path.join(
  APP_ROOT,
  "scripts",
  "ci",
  "ensure-rust-toolchain.ps1",
);
const RUSTC_STACK_WRAPPER_SCRIPTS_PATH = path.join(APP_ROOT, "src-tauri", "scripts");

function pinnedRustToolchainChannel(configPath = RUST_TOOLCHAIN_CONFIG_PATH) {
  const config = fs.readFileSync(configPath, "utf8");
  const match = config.match(/^\s*channel\s*=\s*"([^"]+)"/mu);
  if (!match) throw new Error(`Unable to read Rust channel from: ${configPath}`);
  return match[1];
}

function windowsRustHostTriple(architecture = process.arch) {
  const triples = {
    arm64: "aarch64-pc-windows-msvc",
    ia32: "i686-pc-windows-msvc",
    x64: "x86_64-pc-windows-msvc",
  };
  const triple = triples[architecture];
  if (!triple) throw new Error(`Unsupported Windows Rust architecture: ${architecture}`);
  return triple;
}

// Points rustup at a workspace-scoped RUSTUP_HOME that the repair script is
// allowed to reset. The build account's shared rustup installation is never
// selected for destructive recovery.
function configureIsolatedWindowsRustToolchain(
  {
    env = process.env,
    architecture = process.arch,
    appRoot = APP_ROOT,
    configPath = RUST_TOOLCHAIN_CONFIG_PATH,
  } = {},
) {
  const channel = pinnedRustToolchainChannel(configPath);
  const hostTriple = windowsRustHostTriple(architecture);
  const cacheName = `${channel}-${hostTriple}`.replace(/[^a-zA-Z0-9._-]/gu, "_");
  const configuredHome = env.PINVOU3_RUSTUP_HOME?.trim();
  const rustupHome = configuredHome
    ? path.resolve(appRoot, configuredHome)
    : path.join(appRoot, ".cache", "rustup", cacheName);
  env.RUSTUP_HOME = rustupHome;
  env.PINVOU3_MANAGED_RUSTUP = "1";
  env.RUSTUP_TOOLCHAIN = channel;
  return { channel, hostTriple, rustupHome };
}

function runRustToolchainScript(
  {
    args = [],
    env,
    spawnChild,
    appRoot,
    scriptPath,
  },
) {
  const child = spawnChild(
    "powershell.exe",
    [
      "-NoProfile",
      "-NonInteractive",
      "-ExecutionPolicy",
      "Bypass",
      "-File",
      scriptPath,
      ...args,
    ],
    { cwd: appRoot, env: { ...env }, stdio: "inherit" },
  );
  return new Promise((resolve, reject) => {
    let settled = false;
    child.once("error", (error) => {
      if (settled) return;
      settled = true;
      reject(error);
    });
    child.once("exit", (code, signal) => {
      if (settled) return;
      settled = true;
      if (signal) {
        reject(new Error(`Rust toolchain check stopped by signal: ${signal}`));
        return;
      }
      resolve(Number.isInteger(code) ? code : 1);
    });
  });
}

// Windows build machines have failed at `cargo metadata` because the
// configured toolchain was only partially installed (missing cargo, rustc,
// clippy or rustfmt). A complete account toolchain is reused read-only;
// otherwise the build switches to an isolated, marker-protected RUSTUP_HOME
// and repairs it there with download-source fallback. Exit code 2 from
// -CheckOnly means "incomplete"; any other non-zero code is a hard failure.
async function ensureWindowsRustToolchain(
  {
    env = process.env,
    spawnChild = spawn,
    architecture = process.arch,
    appRoot = APP_ROOT,
    configPath = RUST_TOOLCHAIN_CONFIG_PATH,
    scriptPath = RUST_TOOLCHAIN_SCRIPT_PATH,
    log = console.log,
  } = {},
) {
  const channel = pinnedRustToolchainChannel(configPath);
  const hostTriple = windowsRustHostTriple(architecture);
  const accountEnv = { ...env };
  delete accountEnv.PINVOU3_MANAGED_RUSTUP;
  const accountExitCode = await runRustToolchainScript({
    args: ["-CheckOnly"],
    env: accountEnv,
    spawnChild,
    appRoot,
    scriptPath,
  });
  if (accountExitCode === 0) {
    env.RUSTUP_TOOLCHAIN = channel;
    log(`[build] Reusing account Rust toolchain: ${channel} (${hostTriple})`);
    return {
      channel,
      hostTriple,
      rustupHome: env.RUSTUP_HOME?.trim() || null,
      source: "account",
    };
  }
  if (accountExitCode !== 2) {
    throw new Error(`Account Rust toolchain check failed with exit code ${accountExitCode}`);
  }

  const toolchain = configureIsolatedWindowsRustToolchain({
    env,
    architecture,
    appRoot,
    configPath,
  });
  log(`[build] Account Rust toolchain is unavailable; using cache: ${toolchain.rustupHome}`);
  const isolatedExitCode = await runRustToolchainScript({
    env,
    spawnChild,
    appRoot,
    scriptPath,
  });
  if (isolatedExitCode !== 0) {
    throw new Error(`Isolated Rust toolchain repair failed with exit code ${isolatedExitCode}`);
  }
  return { ...toolchain, source: "isolated" };
}

// Compiling codewhale-tui with the default 2 MiB compiler thread stack
// overflows (STATUS_STACK_OVERFLOW on Windows). run-dev.sh and CI inject the
// rustc stack wrapper themselves, but `npm run dev` / `npm run build*` started
// directly from PowerShell or cmd bypass them. Build (or reuse) the native .exe
// wrapper here and inject it through RUSTC_WRAPPER so only compiler child
// processes receive RUST_MIN_STACK; the app runtime never inherits it.
function prepareWindowsRustcStackWrapper(
  {
    environment = process.env,
    platform = process.platform,
    scriptsPath = RUSTC_STACK_WRAPPER_SCRIPTS_PATH,
    spawnCompiler = spawnSync,
    log = console.log,
  } = {},
) {
  if (platform !== "win32") return null;

  const configuredWrapper = environment.RUSTC_WRAPPER?.trim();
  const stackWrapperPath = path.join(scriptsPath, "rustc-stack-wrapper.exe");
  if (configuredWrapper) {
    // The caller's wrapper wins (same precedence as run-dev.sh). run-dev.sh
    // and the release-packages Windows job get here with this very stack
    // wrapper, so only a different wrapper (sccache and friends) forgoes the
    // RUST_MIN_STACK injection and keeps the default 2 MiB compiler stacks
    // that are known to overflow on codewhale-tui.
    environment.RUSTC_WRAPPER = configuredWrapper;
    const isStackWrapper = path.win32.resolve(configuredWrapper).toLowerCase()
      === path.win32.resolve(stackWrapperPath).toLowerCase();
    log(
      isStackWrapper
        ? `[build] Reusing caller-provided RUSTC_WRAPPER (the Windows rustc stack wrapper): ${configuredWrapper}`
        : `[build] Reusing caller-provided RUSTC_WRAPPER: ${configuredWrapper}; ` +
          "the 16 MiB compiler stack fix is NOT applied to compiler children.",
    );
    return { path: configuredWrapper, source: "environment" };
  }

  const sourcePath = path.join(scriptsPath, "rustc-stack-wrapper.rs");
  const wrapperPath = stackWrapperPath;
  if (!fs.existsSync(sourcePath)) {
    throw new Error(`Windows rustc stack wrapper source is missing: ${sourcePath}`);
  }

  const needsCompilation = !fs.existsSync(wrapperPath)
    || fs.statSync(sourcePath).mtimeMs > fs.statSync(wrapperPath).mtimeMs;
  if (needsCompilation) {
    // Compile to a unique temporary name and rename atomically: an interrupted
    // build (Ctrl-C, CI kill) must never leave a partial executable that the
    // mtime cache would then reuse forever.
    const tempWrapperPath = `${wrapperPath}.${process.pid}.tmp`;
    // MSVC links with /DEBUG, so the temp compile also writes a sibling
    // "<temp base>.pdb" beside the temporary executable; both twins go.
    const tempPdbPath = `${wrapperPath}.${process.pid}.pdb`;
    let result;
    try {
      result = spawnCompiler(
        "rustc",
        ["-O", sourcePath, "-o", tempWrapperPath],
        {
          cwd: APP_ROOT,
          env: { ...environment },
          stdio: "inherit",
          windowsHide: true,
        },
      );
      // Never fall back to an unwrapped compiler: it is known to overflow.
      if (result.error) {
        throw new Error(`Failed to compile Windows rustc stack wrapper: ${result.error.message}`);
      }
      if (result.status !== 0 || !fs.existsSync(tempWrapperPath)) {
        throw new Error(
          `Failed to compile Windows rustc stack wrapper (exit ${result.status ?? "unknown"})`,
        );
      }
      fs.renameSync(tempWrapperPath, wrapperPath);
    } finally {
      for (const leftover of [tempWrapperPath, tempPdbPath]) {
        if (fs.existsSync(leftover)) {
          fs.rmSync(leftover, { force: true });
        }
      }
    }
  }

  environment.RUSTC_WRAPPER = wrapperPath;
  log(
    `[build] ${needsCompilation ? "Prepared" : "Reused"} Windows rustc stack wrapper: ${wrapperPath}`,
  );
  return { path: wrapperPath, source: needsCompilation ? "compiled" : "cached" };
}

// Value-taking Tauri flags whose next token must never be mistaken for the
// subcommand: `--config build` would otherwise shadow a real `bundle`.
// Complete set of the pinned CLI's value-taking flags across ALL subcommand
// helps (`tauri build --help`, `tauri bundle --help`, `tauri dev --help` —
// round 8: the set mirrored only `tauri build --help`, so the dev-only value
// flags `--additional-watch-folders`/`--port` were missing and a dev folder
// named `build` flipped a dev run into the build branch, probed). A missing
// member lets its value shadow a real subcommand (`-t build bundle`
// mis-detects the command index and misplaces the injected overlays); the
// differential test pins this set against the pinned CLI's actual help
// output, so a CLI bump that adds a value flag fails loudly instead of
// drifting silently. `-v/--verbose...` is a count flag (trailing `...`, no
// value) and `-d`/`-e`/`--release`/`--no-watch`/`--ci`/`--no-bundle` & co.
// are booleans, so none of them belongs here.
const TAURI_VALUE_FLAGS = new Set([
  "--additional-watch-folders",
  "--bundles",
  "--config",
  "--features",
  "--port",
  "--target",
  "--runner",
  "-b",
  "-c",
  "-f",
  "-r",
  "-t",
]);

/**
 * The members of `TAURI_VALUE_FLAGS` that are OPTIONAL-MULTI upstream
 * (`[<BUNDLES>...]` / `[<FEATURES>...]`, greedy space runs): bare and
 * group-space spellings take a run of values, while every other value flag
 * is single-value per occurrence (probed round 10: `--port`,
 * `--additional-watch-folders`, `--target`, `--runner` and `--config` all
 * stop after one). The CLI-flag differential test derives the optional-multi
 * set from the installed CLI's own `--help` output and holds it equal to
 * this table, so a CLI bump that re-arms a single-value flag as a run —
 * which would flip the dev boundary's single-value skip into a fail-open
 * hole — expires loudly.
 */
const TAURI_SPACE_RUN_FLAGS = new Set(["--bundles", "--features", "-b", "-f"]);

/**
 * Index of the subcommand slot: the first bare token (skipping flags, their
 * values, and combined-short groups that consume the next token), or -1 when
 * a `--` mark or argv end comes first. clap binds exactly this token as the
 * subcommand — `tauri dev build` runs `dev` with `build` as its runner
 * argument (probed round 9: the CLI executed dev and streamed `-c` to the
 * runner unvalidated), so a `build`/`bundle` spelled after another bare
 * token is never a subcommand.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {number} Subcommand slot index, or -1 when argv has no bare token
 *   before `--`/end.
 */
function tauriSubcommandIndex(args) {
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    // Post-`--` tokens are positionals upstream (clap's end-of-options
    // rule): none of them is the subcommand.
    if (argument === "--") return -1;
    if (TAURI_VALUE_FLAGS.has(argument)) {
      index += 1;
      continue;
    }
    // A combined-short group whose value short is last (`-dc x`, `-db x`)
    // takes its value from the NEXT token upstream; without this skip the
    // value (`tauriSubcommand(["-dc", "dev", "build"])` → "dev", probed)
    // was mistaken for the subcommand (round-8 fix, same shape as the
    // long-flag skip above).
    if (shortGroupConsumesNext(args, index)) {
      index += 1;
      continue;
    }
    // Boolean flags (`-v`, `--no-watch`), unknown flags (argv the CLI
    // rejects outright), and count flags never occupy the subcommand slot.
    if (argument.startsWith("-")) continue;
    return index;
  }
  return -1;
}

/**
 * Classify the token at `index` within the `--bundles`/`--features`/`-b`/`-f`
 * family, whose members are multi-value upstream (`[<BUNDLES>...]`,
 * `[<FEATURES>...]`) but whose spellings differ in where the values live and
 * whether a value run continues past the first one (all probed on the pinned
 * CLI):
 *
 * - 0 — a bare flag (`--bundles`, `-b`, …): values follow as a space run
 *   until the next dash-leading token (`--bundles nsis msi` reads BOTH as
 *   bundle values — "invalid value 'msi'" proves the run continued).
 * - 1 — an inline-value spelling (`--bundles=x`, `-b=x`, the attached shorts
 *   `-bx`): the value is inside the token and the spelling ENDS there — the
 *   next bare token is a positional, never a further value (`bundle
 *   --bundles=nsis msi` and `bundle -bnsis msi` both die on "unexpected
 *   argument 'msi'", probed round 10).
 * - 2 — a combined-short group space form (`-db` with the value in the next
 *   token): the group consumes that token and the run CONTINUES after it
 *   (`build -db nsis msi` dies on 'msi' as the SECOND bundles value, probed
 *   round 8 — the same multi-value option as the bare spelling).
 * - -1 — any other token.
 *
 * This drives the dev runner boundary below: bare tokens after a 0/2
 * spelling are VALUES until the next dash-leading token, never runner
 * positionals, while a 1 spelling leaves the very next token to the normal
 * scan (where a bare one is dev's first runner positional).
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {number} index Candidate token index.
 * @returns {number} Spelling class (0, 1, or 2), or -1 when not the family.
 */
function bundlesFeaturesInlineValues(args, index) {
  const argument = args[index];
  if (TAURI_SPACE_RUN_FLAGS.has(argument)) {
    return 0;
  }
  if (argument.startsWith("--bundles=") || argument.startsWith("--features=")) return 1;
  if (/^-[bf]=/.test(argument) || (argument.length > 2 && /^-[bf]/.test(argument))) return 1;
  if (shortGroupConsumesNext(args, index) && "bf".includes(argument[argument.length - 1])) {
    return 2;
  }
  return -1;
}

/**
 * Where `dev`'s runner arguments begin. clap's `dev` streams every token
 * after its first bare positional to the wrapped command: flags there are
 * never applied by tauri (probed round 9: `tauri dev build -c x` runs dev
 * with `-c` streamed to the runner, unvalidated), while flags between `dev`
 * and that positional are dev's own and still parse. Bare tokens after a
 * bundles/features spelling in the space-run classes (0 and 2 above) are
 * that option's VALUES (greedy `num_args(0..)`, probed: `dev -f x y build`
 * swallows `x y build` as features — none of them is a positional), so the
 * boundary consumes the whole run. An inline-value spelling (1) ends at its
 * own token: the next token is scanned normally, so a bare one becomes dev's
 * first runner positional (`dev --features=x build` runs dev with `build`
 * streamed — probed round 10, where consuming it as a feature value
 * mis-bounded the scan and false-red'd legal dev argv).
 *
 * `bundle` takes no positionals (`tauri bundle build` → "unexpected
 * argument"), and `build` parses flags even after its runner positionals
 * (`build foo -c x` applies the config, probed round 10), so neither needs a
 * bound: their scans run to the end of argv unchanged.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {number} Index of dev's first runner positional (or `--` mark),
 *   `args.length` when dev takes none, or -1 when the subcommand is not dev.
 */
function tauriDevArgsStart(args) {
  const commandIndex = tauriSubcommandIndex(args);
  if (commandIndex < 0 || args[commandIndex] !== "dev") return -1;
  // One cursor convention for every branch below: `index` is always the NEXT
  // candidate token to test (never a token the previous branch consumed).
  for (let index = commandIndex + 1; index < args.length;) {
    const argument = args[index];
    if (argument === "--") return index;
    const spelling = bundlesFeaturesInlineValues(args, index);
    if (spelling === 1) {
      // The value is inline and the spelling ends there (`--features=x`,
      // `-bx`): upstream reads the next token as a positional, so leave it
      // for the normal scan below instead of consuming a value run.
      index += 1;
      continue;
    }
    if (spelling === 0 || spelling === 2) {
      // Space-run classes: values follow until the next dash-leading token.
      // Both class 0 (bare `-f`/`--features`) and class 2 (group space form
      // `-ef`/`-df` whose value short sits last in the group) carry their
      // first value in the token right after the spelling, and the greedy
      // run continues through every following non-dash token. Advancing
      // `cursor` from `index + 1` leaves it ON the first dash token after
      // the run (or on that dash token immediately for an empty run), which
      // is the next candidate token to test. Stepping past it (the old
      // `index + spelling` start with `cursor + 1` lookahead) skipped a bare
      // runner positional and scanned `--config` tokens that belong to the
      // runner (`dev -ef a -v runnerpos --config S`, probed on CLI 2.13.0:
      // upstream passes `--config S` to the runner and never loads S).
      // A lone `-` does NOT end the run: clap consumes it (and subsequent
      // non-dash words) as a feature/bundle value (`dev -f - --config S`
      // loads S on CLI 2.13.0; `dev -f - runnerpos --config S` streams only
      // from `--config` — `-` and `runnerpos` are both feature values).
      let cursor = index + 1;
      while (
        cursor < args.length
        && (args[cursor] === "-" || !args[cursor].startsWith("-"))
      ) cursor += 1;
      index = cursor;
      continue;
    }
    if (TAURI_VALUE_FLAGS.has(argument) || shortGroupConsumesNext(args, index)) {
      // Single-value space flags (and combined groups whose value short is
      // last) consume the next token when present: the next candidate is
      // `index + 2` (capped at `args.length` by the loop guard / return).
      index += 2;
      continue;
    }
    if (argument.startsWith("-") && argument !== "-") {
      // A lone `-` is a positional upstream, not a flag.
      index += 1;
      continue;
    }
    return index;
  }
  return args.length;
}

/**
 * Exclusive scan limit for the value scanners: under `dev`, reading past
 * dev's runner positionals made the gate classify arguments the CLI never
 * parses — `dev --no-watch build -c <staging config>` refused with "serves
 * only the `tauri bundle` flow" while upstream ran plain dev (round-9
 * false-red). Build/bundle keep the unbounded scan: `bundle` takes no
 * positionals (they die at arg-parse), and `build` parses flags even after
 * its runner positionals (`build foo -c x` applies the config, probed
 * round 10), so every token there is gate-relevant and over-reading is
 * verdict-consistent.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {number} Exclusive end index for scanner loops.
 */
function tauriScanLimit(args) {
  const devArgsStart = tauriDevArgsStart(args);
  return devArgsStart < 0 ? args.length : devArgsStart;
}

function tauriCommandIndex(args) {
  const index = tauriSubcommandIndex(args);
  if (index < 0) return -1;
  return args[index] === "build" || args[index] === "bundle" ? index : -1;
}

/**
 * Whether the token at `index` is a combined-short group whose value-taking
 * short sits LAST in the token, so clap reads the group's value from the
 * next token (`-dc x`). `-dcx` (attached) and `-dc=x` (equals) carry the
 * value inside the token and consume nothing extra; a group whose value
 * short is followed by `=` after boolean shorts only (`-d=c`) is rejected
 * by the CLI outright, so its classification is moot.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {number} index Index of the candidate group token.
 * @returns {boolean} Whether the group consumes the next token as its value.
 */
function shortGroupConsumesNext(args, index) {
  const token = args[index];
  if (token.length < 3 || !token.startsWith("-") || token[1] === "-") return false;
  // A value short in the first position is the attached-short spelling
  // (`-cvalue`); the exact-match members of TAURI_VALUE_FLAGS and the
  // attached branches own those.
  if (SHORT_VALUE_CHARS.has(token[1])) return false;
  for (let at = 1; at < token.length; at += 1) {
    const ch = token[at];
    if (SHORT_VALUE_CHARS.has(ch)) return at === token.length - 1;
    // An `=` before any value short (`-d=c`) is rejected by the CLI
    // ("unexpected argument '-=' "), so the argv never runs.
  }
  return false;
}

// The CLI's value-taking shorts; a token's first such short owns the rest of
// the token (clap's attached-value rule).
const SHORT_VALUE_CHARS = new Set(["b", "c", "f", "r", "t"]);

/**
 * Expand a clap combined-short group into the value its value-taking short
 * carries, if any. Clap merges boolean shorts and one value-taking short in
 * a single token: `-dc x`, `-dcx` and `-dc=x` all feed `x` to `--config`
 * (probed on the pinned CLI: `bundle -dc '{'` → "invalid value '{' for
 * '--config <CONFIG>'"). Bytes before the value short are boolean shorts;
 * the value short takes the rest of the token (one leading `=` stripped) or,
 * when nothing follows it in the token, the NEXT token. Without this
 * expansion a staging config carried as `-dc <path>` was invisible to every
 * argv scanner below — the gate missed it and the legacy path silently
 * degraded the staging (probed end-to-end, round-5 fix).
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {number} index Index of the group token.
 * @param {string} flagChar The value-taking short character to expand.
 * @returns {{value: string, consumesNext: boolean} | null} The group value,
 *   or null when the token is not a group carrying `flagChar`.
 */
function shortGroupValue(args, index, flagChar) {
  const token = args[index];
  if (token.length < 3 || !token.startsWith("-") || token[1] === "-") return null;
  // A value short in the first position owns the whole remainder (the
  // attached-short branches handle that spelling); this helper only expands
  // groups whose value short sits behind boolean shorts.
  if (SHORT_VALUE_CHARS.has(token[1])) return null;
  const at = token.indexOf(flagChar, 2);
  if (at === -1) return null;
  // Another value short between position 1 and `at` would own the rest of
  // the token upstream, leaving nothing for `flagChar` — mirror that by not
  // recognizing the member. Unknown shorts there are rejected by the CLI at
  // arg-parse, so any classification is moot for them. An `=` behind only
  // boolean shorts (`-d=c`) is rejected by the CLI outright ("unexpected
  // argument '-=' ", probed round 8) — also moot, so pass it through
  // unrecognized rather than reading a value the CLI never applies.
  for (const ch of token.slice(2, at)) {
    if (ch === "=" || SHORT_VALUE_CHARS.has(ch)) return null;
  }
  // The boolean shorts ahead of `flagChar` (`-db` → "d"): a caller that
  // absorbs the group for its value must re-emit them, or the request they
  // carry (e.g. `-d` debug) is dropped from the translated invocation.
  const prefix = token.slice(1, at);
  const rest = token.slice(at + 1);
  if (rest.startsWith("=")) {
    // `-dc=x` applies x exactly like `--config x` (the `=` is stripped).
    // `-dc=` alone is an explicitly EMPTY value: the CLI fails it at
    // value/config read and never applies the next token (probed on the
    // pinned CLI: `bundle -dc= x` dies on the empty config value), so
    // return the empty value for the caller to refuse WITHOUT consuming
    // the next token — consuming it would make the gate verify a config
    // the CLI never loads.
    return { value: rest.slice(1), consumesNext: false, prefix };
  }
  if (rest.length === 0) {
    // `-dc` with the value in the next token — clap takes it from there
    // unless the next token is flag-like, which leaves the group
    // value-less: for a required-value flag that is the CLI's "a value is
    // required" error (probed for the long form: `build --config -bnsis`),
    // and for the optional-multi `b` it is a zero-value request (probed:
    // `build -db -c x` and a dangling `-db` proceed with the default
    // targets). Return the raw next token and let each scanner apply its
    // flag's own verdict.
    return { value: args[index + 1] ?? "", consumesNext: true, prefix };
  }
  return { value: rest, consumesNext: false, prefix };
}

/**
 * The wrapper-owned error for a `--config`/`-c` spelling whose value is
 * missing, empty, or flag-like. Shared by every spelling family's refusal
 * (long, attached short, `=`, combined-short group) so the wording cannot
 * drift between the sites, like the bundles-none builders above.
 */
function configValueMissingError() {
  return new Error("--config 缺少配置值");
}

function configSpecs(args) {
  const specs = [];
  const scanLimit = tauriScanLimit(args);
  for (let index = 0; index < scanLimit; index += 1) {
    // Post-`--` tokens are positionals: a config spelled there is never
    // loaded by the CLI, so the gate must not see it (engaging on it would
    // take the skip path for an argv whose merged config carries no staging
    // overrides — installers without the runtime). The same holds for every
    // token after dev's first runner positional (round 9 — see
    // `tauriScanLimit`, which is the loop bound here).
    if (args[index] === "--") break;
    if (args[index] === "--config" || args[index] === "-c") {
      // `--config` requires a value (single-value option): a missing next
      // token, an empty token, and — round-8, probed — a `-`-leading token
      // (`build --config -bnsis` → "a value is required for '--config
      // <CONFIG>'"; clap never takes a flag-looking token as a value) all
      // fail the CLI at arg-parse, so refuse here with the same verdict.
      // (Round-9 stage precision: a lone `-` value is accepted at arg-parse
      // and fails later at the config read — "invalid value '-' ... failed
      // to read configuration file -" — so this refusal matches the CLI's
      // overall death with a stage that differs for that one spelling.)
      if (!args[index + 1] || args[index + 1].startsWith("-")) {
        throw configValueMissingError();
      }
      specs.push(args[index + 1]);
      index += 1;
    } else if (args[index].startsWith("--config=")) {
      const value = args[index].slice("--config=".length);
      // Same empty-value verdict as `-c=`: an empty spec is the one shape
      // no scanner can classify, and the CLI fails it at config read
      // ("failed to read configuration file"), so refuse here like the
      // attached short does instead of pushing an invisible "" spec.
      if (!value) throw configValueMissingError();
      specs.push(value);
    } else if (args[index].startsWith("-c=")) {
      // clap strips the `=` from an attached short value, so `-c=x` applies
      // config x exactly like `--config x` (probed on the pinned CLI: the
      // value reaches the config reader). An empty one fails the CLI's
      // config read ("invalid value '' for '--config <CONFIG>'") — refuse
      // here with the same verdict instead of pushing an invisible "" spec.
      const value = args[index].slice("-c=".length);
      if (!value) throw configValueMissingError();
      specs.push(value);
    } else if (args[index].startsWith("-c") && args[index].length > 2) {
      // clap-legal attached-short value, `-cx` — the same spelling family
      // `windowsBundleTargets` already reads for `-b`; the pinned CLI
      // applies it as the config, so the gate must see it too.
      specs.push(args[index].slice(2));
    } else {
      const group = shortGroupValue(args, index, "c");
      if (group) {
        // Combined-short group member (`-dc x`, `-dcx`, `-dc=x`): the CLI
        // applies the value exactly like `--config x`, so the gate must see
        // it too. An attached-empty value (`-dc=`) fails the CLI's config
        // read like `-c=`, and must not consume the next token (the CLI
        // never applies it). A dangling `-dc` or a `-`-leading next token
        // (`-dc -bnsis`) is the same "a value is required" arg-parse error
        // as the long form (round-8).
        if (!group.value || group.value.startsWith("-")) {
          throw configValueMissingError();
        }
        specs.push(group.value);
        if (group.consumesNext) index += 1;
      }
    }
  }
  return specs;
}

/**
 * Collect a `--bundles`/`-b` space-form multi-value run (the CLI reads
 * `[<BUNDLES>...]` as "Space or comma separated list of bundles") starting
 * AT `startIndex`, until the next `-`-prefixed token. Consuming only the
 * first value would let `--bundles nsis msi` read as nsis-only and walk
 * through the validated-staging target gate. An empty token anywhere in the
 * run is refused (round 8, was immediate-next-only): the CLI rejects `""`
 * at value validation, so filtering it out silently pretended to accept a
 * request the CLI never ran.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {number} startIndex First candidate value position.
 * @param {string} flag The flag spelling, for the error message.
 * @returns {{values: string[], end: number}} Collected values and the
 *   position of the first token after the run.
 */
function collectBundleRun(args, startIndex, flag) {
  const values = [];
  let cursor = startIndex;
  while (cursor < args.length && !args[cursor].startsWith("-")) {
    if (args[cursor] === "") throw new Error(`${flag} 缺少 bundle 类型`);
    values.push(args[cursor]);
    cursor += 1;
  }
  return { values, end: cursor };
}

function windowsBundleTargets(args) {
  const explicit = [];
  const scanLimit = tauriScanLimit(args);
  for (let index = 0; index < scanLimit; index += 1) {
    const argument = args[index];
    // Post-`--` tokens are positionals: a bundle list spelled there is never
    // applied by the CLI, so it must not enable the exactly-nsis skip path.
    // The same holds past dev's first runner positional (round 9 —
    // `tauriScanLimit`).
    if (argument === "--") break;
    if (argument === "--bundles" || argument === "-b") {
      // `[<BUNDLES>...]` is a multi-value option upstream: a flag with NO
      // usable following token supplies zero values and the CLI proceeds
      // with the default targets (probed: `build -b --config x` dies at the
      // config read, never "a value is required"; round 8 extended the same
      // verdict to the group spellings — `build -db -c x` and a dangling
      // `-db` both proceed — so a trailing `-b`/`-db` must not refuse an
      // invocation the CLI runs). An empty token anywhere in the run is
      // refused by `collectBundleRun` (an unrepresentable value).
      const run = collectBundleRun(args, index + 1, argument);
      explicit.push(...run.values);
      index = run.end - 1;
    } else if (argument.startsWith("--bundles=")) {
      explicit.push(argument.slice("--bundles=".length));
    } else if (argument.startsWith("-b=")) {
      // Same spellings `extractBundlesNone` recognizes for `none`.
      explicit.push(argument.slice("-b=".length));
    } else if (argument.startsWith("-b") && argument.length > 2) {
      // clap-legal attached-short value: `-bnsis`.
      explicit.push(argument.slice(2));
    } else {
      const group = shortGroupValue(args, index, "b");
      if (group) {
        // Combined-short group member (`-db nsis`, `-dbnsis`, `-db=nsis`):
        // upstream reads bundles=nsis exactly like `-b nsis` (probed), so
        // the target scan must see it or `-db nsis` would resolve to the
        // default [msi, nsis] and mislead both the exactly-nsis gate and
        // the installer staging. The space form is the same multi-value
        // option as the bare flag (probed round 8: `build -db nsis msi`
        // dies on 'msi' as the SECOND bundles value), so the run continues
        // past the group value; a valueless group (dangling `-db`, or a
        // `-`-leading next token like `-db -c x`) supplies zero values and
        // resolves the defaults. An attached-empty value (`-db=`) pushes
        // "" — without the next token, which the CLI never applies — and
        // filters to nothing, hitting the same refusal as `--bundles ,`.
        if (group.consumesNext && (!group.value || group.value.startsWith("-"))) {
          continue;
        }
        explicit.push(group.value);
        if (group.consumesNext) {
          const run = collectBundleRun(args, index + 2, argument);
          explicit.push(...run.values);
          index = run.end - 1;
        }
      }
    }
  }
  if (explicit.length === 0 || explicit.includes("all")) return ["msi", "nsis"];
  const parsed = [...new Set(explicit.flatMap((value) => value.split(",")).filter(Boolean))];
  if (parsed.length === 0) {
    // `--bundles ,` and `-b=` carry explicit value tokens that filter to
    // nothing; the CLI rejects them at arg-parse ("a value is required for
    // '--bundles [<BUNDLES>...]' but none was supplied", probed), so fail
    // here with the same verdict instead of handing callers an
    // unrepresentable empty target list.
    throw new Error(`--bundles 值不包含任何 bundle 类型: ${explicit.join(", ")}`);
  }
  return parsed;
}

/**
 * UTF-16 code-unit string order via `<` / `>` (StringComparer.Ordinal), so every
 * list compared below is sorted by the same total order regardless of locale.
 *
 * @param {string} left First string.
 * @param {string} right Second string.
 * @returns {number} Negative, zero or positive.
 */
function byByteOrder(left, right) {
  if (left < right) return -1;
  return left > right ? 1 : 0;
}

/**
 * Whether two paths name the same file. Windows paths are compared
 * case-insensitively (a case variant of the staging config is a legal argv
 * spelling there); every other platform compares exactly.
 *
 * @param {string} left First path.
 * @param {string} right Second path.
 * @returns {boolean} Whether both name the same file.
 */
function samePath(left, right) {
  return process.platform === "win32"
    ? left.toLowerCase() === right.toLowerCase()
    : left === right;
}

/**
 * Whether two string lists are exactly equal, element by element.
 *
 * @param {string[]} left First list.
 * @param {string[]} right Second list.
 * @returns {boolean} Whether both lists have the same length and content.
 */
function sameStringList(left, right) {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}

// stage-resources.ps1 sorts hook and manifest paths with
// [StringComparer]::Ordinal (UTF-16 code-unit order), which is culture- and
// NLS/ICU-independent and injective on distinct strings (zero ties). JS < / >
// on strings compares UTF-16 code units exactly, matching byByteOrder.

/**
 * Inventory every regular file and directory below `root` plus total bytes.
 *
 * @param {string} root Directory to walk.
 * @returns {{files: string[], directories: string[], bytes: number}}
 *   Sorted POSIX-style relative file paths, relative directory paths and
 *   summed regular-file sizes.
 */
function stagedTreeSummary(root) {
  const files = [];
  const directories = [];
  let bytes = 0;
  const walk = (directory, prefix) => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.isSymbolicLink()) {
        // The ps1 stages via `robocopy /E`, which follows links rather than
        // refusing them, so this walk is the only symlink refusal in the
        // staging pipeline. A symlink would make the set comparison below
        // blind to a target swapped after collection. Throw — the caller
        // turns any walk error into a refusal.
        throw new Error(`unexpected symlink in the staged tree: ${relative}`);
      }
      if (entry.isDirectory()) {
        directories.push(relative);
        walk(path.join(directory, entry.name), relative);
      } else if (entry.isFile()) {
        files.push(relative);
        bytes += fs.statSync(path.join(directory, entry.name)).size;
      } else {
        // Non-regular, non-directory entries (a FIFO, socket or device
        // file) are refused like the pet gate refuses non-regular asset
        // slots (round-8): a name-consistent FIFO passed the old
        // any-non-directory-is-a-file push, and makensis shipping the tree
        // with `File /a /r` would block forever reading a writer-less
        // FIFO.
        throw new Error(`unexpected non-regular staged entry: ${relative}`);
      }
    }
  };
  walk(root, "");
  return { files: files.sort(byByteOrder), directories, bytes };
}

function quoteNsisLiteral(value) {
  return value.replaceAll("$", () => "$$").replaceAll('"', () => '$\\"');
}

/**
 * Recompute the exact bytes stage-resources.ps1 writes to installer-hooks.nsh.
 *
 * Mirrors New-StagingInstallerHooksContent: generated lines joined with CRLF,
 * then the base packaging/windows/nsis/installer-hooks.nsh (UTF-8, BOM
 * stripped, trailing whitespace trimmed) and a final CRLF. Inputs are the
 * staged file bytes (`Ceiling(bytes / 1024)` KiB define), staged relative files
 * sorted by StringComparer.Ordinal code-unit order (byByteOrder), and staged
 * directories sorted deepest-first then ordinal. Written by Write-Utf8WithoutBom
 * (UTF-8 without BOM).
 *
 * @param {{tauriRoot: string, stagingResourcesRoot: string, stagedFiles: string[],
 *   stagedDirectories: string[], stagedBytes: number}} input Staging inputs.
 * @returns {Buffer} Expected installer-hooks.nsh bytes.
 */
function expectedNsisStagingHooksBuffer({
  tauriRoot,
  stagingResourcesRoot,
  stagedFiles,
  stagedDirectories,
  stagedBytes,
}) {
  const sizeKiB = Math.ceil(stagedBytes / 1024);
  const resourceGlob = quoteNsisLiteral(path.join(path.resolve(stagingResourcesRoot), "*.*"));
  const lines = [
    "; Generated by stage-resources.ps1. Do not edit.",
    `!define PINVOU_STAGED_RESOURCES_SIZE_KIB ${sizeKiB}`,
    "",
    "!macro PINVOU_INSTALL_STAGED_RESOURCES",
    '  SetOutPath "$INSTDIR"',
    `  File /a /r "${resourceGlob}"`,
    "!macroend",
    "",
    "!macro PINVOU_UNINSTALL_STAGED_RESOURCES",
  ];
  for (const relativeFile of [...stagedFiles].sort(byByteOrder)) {
    const targetPath = quoteNsisLiteral(relativeFile.split("/").join("\\"));
    lines.push(`  Delete /REBOOTOK "$INSTDIR\\${targetPath}"`);
  }
  const directoriesByStageOrder = [...stagedDirectories].sort(
    (left, right) => (right.split("/").length - left.split("/").length) || byByteOrder(left, right),
  );
  for (const relativeDirectory of directoriesByStageOrder) {
    const targetPath = quoteNsisLiteral(relativeDirectory.split("/").join("\\"));
    lines.push(`  RMDir /REBOOTOK "$INSTDIR\\${targetPath}"`);
  }
  lines.push("!macroend", "");
  const baseHooksPath = path.join(
    tauriRoot,
    "packaging",
    "windows",
    "nsis",
    "installer-hooks.nsh",
  );
  const baseHooks = fs.readFileSync(baseHooksPath, "utf8").replace(/^\uFEFF+/u, "").trimEnd();
  return Buffer.from(`${lines.join("\r\n")}\r\n${baseHooks}\r\n`, "utf8");
}

/**
 * Verify the on-disk NSIS staging that the validated-staging path depends on.
 *
 * The skip path (no `stage-runtime.ps1`, no runtime resource overlay) is only
 * correct when `stage-resources.ps1` has already collected the pre-signed
 * resources and nulled the original Tauri resource mappings. npm script
 * ordering is not something build.js can observe, so this re-checks the parts
 * of `stage-resources.ps1 -ValidateOnly` that decide whether skipping is
 * safe, and throws instead of returning false: a suffix-matching config whose
 * staging cannot be confirmed must never fall back to the legacy path, which
 * would re-enumerate and re-verify the pre-signed binaries the NSIS hook owns.
 *
 * Also re-checks the byte-for-byte generated installer hooks against exact
 * stage-resources.ps1 regeneration and cross-checks manifest mapping
 * sources/destinations and null overrides against the full `bundle.resources`
 * sets in base `tauri.conf.json` and `target/windows-runtime/tauri.generated.conf.json`
 * (the two files stage-resources.ps1 reads to build its mapping list). This
 * function never reports a staging valid when any input could not be read.
 * The CLI re-reads the staged tree later in the same run; a file swapped
 * between this check and that read is a local-tamper window this check
 * cannot close (both processes run with the caller's own privileges).
 *
 * @param {{tauriRoot?: string}} [options] The `src-tauri` root to validate.
 * @throws {Error} The staging is missing, unreadable or inconsistent.
 */
function assertValidatedNsisStaging({ tauriRoot = TAURI_ROOT } = {}) {
  const releaseRoot = path.join(tauriRoot, "target", "release");
  const stagingRoot = path.join(releaseRoot, "nsis-stage");
  const stagingResourcesRoot = path.join(stagingRoot, "resources");
  const stagingConfigPath = path.join(stagingRoot, "tauri.nsis-stage.conf.json");
  const installerHooksPath = path.join(stagingRoot, "installer-hooks.nsh");
  const manifestPath = path.join(stagingRoot, "manifest.json");
  const mainBinaryPath = path.join(releaseRoot, "pinvou3-tauri.exe");
  const vcRedistPath = path.join(
    tauriRoot,
    "target",
    "windows-runtime",
    "nsis",
    "vc_redist",
    "VC_redist.x64.exe",
  );
  const refuse = (detail) => {
    throw new Error(
      `Refusing to skip Windows runtime staging: ${detail}`
      + " Run 'npm run build:nsis:stage' and 'stage-resources.ps1 -ValidateOnly' first.",
    );
  };

  for (const [requiredPath, kind, label] of [
    [mainBinaryPath, "file", "the release executable"],
    [stagingResourcesRoot, "directory", "the staged resource tree"],
    [stagingConfigPath, "file", "the staging config"],
    [installerHooksPath, "file", "the generated installer hooks"],
    [manifestPath, "file", "the staging manifest"],
    [vcRedistPath, "file", "the VC++ redistributable"],
  ]) {
    // lstat, not stat: a symlinked required path would otherwise pass the
    // presence check while the reads below followed the link OUTSIDE the
    // staging tree — the same discipline the staged-tree walk enforces for
    // everything under resources/ (it refuses symlinks) and the pet gate
    // applies to every slot it reads. lstat never follows, so a symlinked
    // path fails both the isDirectory and isFile probes.
    const stat = fs.lstatSync(requiredPath, { throwIfNoEntry: false });
    const present = kind === "directory" ? stat?.isDirectory() : stat?.isFile();
    if (!present) refuse(`NSIS staging is incomplete, missing ${label}: ${requiredPath}.`);
  }

  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
  } catch (error) {
    refuse(`the staging manifest could not be parsed: ${error.message}.`);
  }
  if (manifest?.schemaVersion !== 3) {
    refuse(`the staging manifest schema is not 3 (found ${manifest?.schemaVersion}).`);
  }
  if (manifest.installerHooks !== NSIS_STAGING_HOOKS_REFERENCE) {
    refuse("the staging manifest does not reference the generated installer hooks.");
  }
  const expectedFiles = Array.isArray(manifest.files) && manifest.files.every((file) => typeof file === "string")
    ? [...manifest.files].sort(byByteOrder)
    : null;
  const mappingsWellFormed = Array.isArray(manifest.mappings) && manifest.mappings.every(
    (mapping) => mapping && typeof mapping === "object" && !Array.isArray(mapping)
      && typeof mapping.source === "string"
      && typeof mapping.destination === "string"
      && Array.isArray(mapping.files)
      && mapping.files.every((file) => typeof file === "string"),
  );
  const mappedFiles = mappingsWellFormed
    ? manifest.mappings.flatMap((mapping) => mapping.files).sort(byByteOrder)
    : null;
  if (!expectedFiles || !mappedFiles || !sameStringList(expectedFiles, mappedFiles)) {
    refuse("the staging mapping inventory does not exactly cover the staged file set.");
  }
  if (expectedFiles.length === 0) {
    // Stricter than the ps1 authority (stage-resources.ps1 -ValidateOnly only
    // demands mapping coverage): an empty inventory can never be a real
    // runtime staging, and the set-equality checks would happily accept one.
    refuse("the staging manifest lists no staged files.");
  }

  let stagedSummary;
  try {
    stagedSummary = stagedTreeSummary(stagingResourcesRoot);
  } catch (error) {
    refuse(`the staged resource tree could not be enumerated: ${error.message}.`);
  }
  if (!sameStringList(expectedFiles, stagedSummary.files)) {
    refuse("the staged file set changed after collection.");
  }

  let stagingConfig;
  try {
    stagingConfig = JSON.parse(fs.readFileSync(stagingConfigPath, "utf8"));
  } catch (error) {
    refuse(`the staging config could not be parsed: ${error.message}.`);
  }
  // The staging config participates in the CLI's config merge, so its key set
  // is constrained to exactly what stage-resources.ps1 writes. Anything else
  // (e.g. a re-added `bundle.targets`) would widen the merge from inside the
  // config the skip path trusts, past the argv-verified exactly-nsis target
  // gate.
  const stagingConfigShape = [
    [stagingConfig, ["bundle"], "top level"],
    [stagingConfig?.bundle, ["resources", "windows"], "bundle"],
    [stagingConfig?.bundle?.windows, ["nsis"], "bundle.windows"],
    [stagingConfig?.bundle?.windows?.nsis, ["installerHooks"], "bundle.windows.nsis"],
  ];
  for (const [node, expectedKeys, label] of stagingConfigShape) {
    if (
      !node
      || typeof node !== "object"
      || Array.isArray(node)
      || !sameStringList(Object.keys(node).sort(byByteOrder), expectedKeys)
    ) {
      refuse(`the staging config's ${label} must hold exactly: ${expectedKeys.join(", ")}.`);
    }
  }
  if (stagingConfig.bundle.windows.nsis.installerHooks !== NSIS_STAGING_HOOKS_REFERENCE) {
    refuse("the staging config does not reference the generated installer hooks.");
  }
  const overrides = stagingConfig?.bundle?.resources;
  if (!overrides || typeof overrides !== "object" || Array.isArray(overrides)) {
    refuse("the staging config does not remove the original Tauri resource mappings.");
  }
  const declaredSources = Object.keys(overrides).sort(byByteOrder);
  const mappedSources = manifest.mappings.map((mapping) => mapping.source).sort(byByteOrder);
  if (
    !sameStringList(declaredSources, mappedSources)
    || Object.values(overrides).some((value) => value !== null)
  ) {
    refuse("the staging config must only remove the original Tauri resource mappings.");
  }

  const readResourceSources = (configPath, label) => {
    let parsed;
    try {
      parsed = JSON.parse(fs.readFileSync(configPath, "utf8"));
    } catch (error) {
      refuse(`the ${label} could not be read or parsed: ${error.message}.`);
    }
    const resources = parsed?.bundle?.resources;
    if (!resources || typeof resources !== "object" || Array.isArray(resources)) {
      refuse(`the ${label} does not declare a bundle.resources object.`);
    }
    return Object.entries(resources);
  };
  // stage-resources.ps1 builds both manifest.mappings and the null overrides
  // from these exact two configs (base tauri.conf.json + generated runtime
  // config). Checking only manifest self-consistency accepted partial or
  // self-referential manifests that drop real runtime resource sources.
  const expectedEntries = [
    ...readResourceSources(path.join(tauriRoot, "tauri.conf.json"), "base tauri.conf.json"),
    ...readResourceSources(
      path.join(tauriRoot, "target", "windows-runtime", "tauri.generated.conf.json"),
      "generated Windows runtime config",
    ),
  ];
  if (expectedEntries.length === 0) {
    refuse("the base and Windows runtime configs declare no bundle.resources mappings.");
  }
  if (expectedEntries.some(([source]) => source.includes("*") || source.includes("?") || source.includes("["))) {
    refuse("the base or Windows runtime bundle.resources contains an unsupported glob mapping.");
  }
  const expectedMappingPairs = expectedEntries
    .map(([source, destination]) => ({
      source,
      destination: destination === null || destination === undefined ? "" : String(destination),
    }))
    .sort((left, right) => byByteOrder(left.source, right.source) || byByteOrder(left.destination, right.destination));
  const actualMappingPairs = manifest.mappings
    .map((mapping) => ({ source: mapping.source, destination: mapping.destination }))
    .sort((left, right) => byByteOrder(left.source, right.source) || byByteOrder(left.destination, right.destination));
  const mappingPairsMatch = actualMappingPairs.length === expectedMappingPairs.length
    && actualMappingPairs.every(
      (entry, index) => entry.source === expectedMappingPairs[index].source
        && entry.destination === expectedMappingPairs[index].destination,
    );
  const expectedOverrideSources = [...new Set(expectedEntries.map(([source]) => source))].sort(byByteOrder);
  if (
    !mappingPairsMatch
    || !sameStringList(declaredSources, expectedOverrideSources)
  ) {
    refuse(
      "the staging mappings and null overrides must cover every base and Windows runtime bundle.resources source.",
    );
  }
  if (
    manifest.mainBinary !== "target/release/pinvou3-tauri.exe"
    || manifest.resourceFileCount !== expectedFiles.length
    || manifest.resourceBytes !== stagedSummary.bytes
  ) {
    refuse("the staging manifest file count or byte size does not match the staged tree.");
  }

  let expectedHooks;
  let actualHooks;
  try {
    expectedHooks = expectedNsisStagingHooksBuffer({
      tauriRoot: path.resolve(tauriRoot),
      stagingResourcesRoot,
      stagedFiles: stagedSummary.files,
      stagedDirectories: stagedSummary.directories,
      stagedBytes: stagedSummary.bytes,
    });
    actualHooks = fs.readFileSync(installerHooksPath);
  } catch (error) {
    refuse(`the installer hooks could not be verified: ${error.message}.`);
  }
  if (!actualHooks.equals(expectedHooks)) {
    refuse("the generated installer hooks do not match exact stage-resources.ps1 regeneration.");
  }
}

/**
 * Whether this invocation targets the pre-validated NSIS staging.
 *
 * True only when the subcommand is `bundle`, one of the `--config` specs is
 * exactly the staging config, the resolved bundle targets are exactly nsis
 * (the staging config's nulled resource mappings must never leak into another
 * bundle), and the staging on disk passes `assertValidatedNsisStaging`.
 *
 * Matching runs on the RESOLVED spec (`path.resolve` collapses `.`/`..` dot
 * segments, duplicate separators and trailing separators), then compares
 * case-insensitively with normalized separators. Resolution-first closes the
 * spelling holes of the raw-string end-anchor: the CLI loads `foo/./bar`,
 * `foo//bar` and `foo/x/../bar` as the same file as `foo/bar` (probed on the
 * pinned CLI), so a raw-textual miss would silently delegate the real staging
 * config to the legacy double-staging path — the overlay injection ahead of
 * the caller's `--config` that makes its null overrides delete the runtime's
 * resource mappings. `path.resolve` is purely lexical, so resolution-first
 * alone still misses alias spellings the CLI's file reads open as the real
 * staging config — a symlinked parent segment (`alias → src-tauri`, spelled
 * `-c alias/target/release/nsis-stage/…`, probed end-to-end) or the Win32
 * normalization classes (trailing dot/space, `::$DATA`, 8.3 short names).
 * Those are closed by identity: every existing spec also engages the gate
 * when `fs.realpathSync` resolves it to the same file as the canonical
 * config — differently-named symlinks and 8.3 filename aliases included
 * (round-6: the identity check used to be pre-gated on exact basename
 * resemblance, which silently excluded exactly those two classes) — and,
 * since round 8, a hard link to the canonical config engages through the
 * inode comparison (realpath cannot see through a hard link; the CLI opens
 * the same inode). A spec that realpaths elsewhere with a different inode —
 * a copy under another name — or that does not exist keeps riding the
 * legacy path by design (the gate's contract is the staged file's
 * identity, not its content; recorded follow-up together with inline JSON).
 * An invocation on any other
 * subcommand that carries a suffix-matching config is refused, never
 * delegated to the legacy path, and a `--config` spec that merges AFTER
 * the staging config is refused too — the CLI merges every config in argv
 * order, so a later spec can null the staging overrides after the gate
 * (round 8, probed; the wrapper's own platform config merges BEFORE the
 * staging config on the real flow and is unaffected). The verification
 * throws rather than
 * returning false: refusing is the only safe answer when the staging cannot
 * be confirmed.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {{tauriRoot?: string, verify?: Function, platform?: string}} [options] Root,
 *   verification and platform seam; tests inject stubs, production uses real values.
 * @returns {boolean} Whether the validated-staging skip path applies.
 * @throws {Error} A suffix-matching config whose staging is not valid, whose
 *   bundle targets are not exactly nsis, whose subcommand is not `bundle`,
 *   or whose --config points elsewhere.
 */
/**
 * Normalize Win32 trailing-dot / trailing-space segments and the default
 * `:$DATA` stream suffix on a path. Windows open/stat APIs strip these even
 * when libuv `realpathSync.native` probes via `\\?\` verbatim paths and
 * returns ENOENT (Node 26 behavior on trailing-dot spellings).
 *
 * @param {string} resolved Absolute resolved spec path.
 * @returns {string} Win32-normalized candidate path.
 */
function normalizeWin32AliasPath(resolved) {
  const streamStripped = resolved.replace(/:{1,2}\$DATA$/iu, "");
  return streamStripped
    .split(/[\\/]/u)
    .map((segment, index) => (index === 0 ? segment : segment.replace(/[ .]+$/u, "")))
    .join(path.sep);
}

function usesValidatedNsisStaging(args, options = {}) {
  const platform = options.platform ?? process.platform;
  const tauriRoot = options.tauriRoot ?? TAURI_ROOT;
  const verify = options.verify ?? (() => assertValidatedNsisStaging({ tauriRoot }));

  const canonical = path.join(
    tauriRoot,
    "target",
    "release",
    "nsis-stage",
    "tauri.nsis-stage.conf.json",
  );
  const resolvedSpecs = configSpecs(args).map((spec) => [
    spec,
    path.resolve(path.dirname(tauriRoot), spec.replaceAll("\\", "/")),
  ]);
  // Realpath identity for the alias spellings `path.resolve` cannot
  // normalize (see the JSDoc). Cost is bounded by the config specs actually
  // present: one realpath probe per spec plus one for the canonical path —
  // the canonical probe runs on every invocation (round-8 comment
  // correction: it is not "zero on a config-less invocation"), one failed
  // probe on a clean checkout where the canonical config does not exist yet.
  const realpathOf = (resolved) => {
    try {
      return fs.realpathSync.native(resolved);
    } catch {
      return null;
    }
  };
  const statOf = (resolved) => {
    try {
      return fs.statSync(resolved);
    } catch {
      return null;
    }
  };
  const canonicalRealPath = realpathOf(canonical);
  const canonicalStat = statOf(canonical);
  // Identity, not name. Every existing spec engages the gate when it
  // realpaths to the same file as the canonical config — differently named
  // symlinks and the Win32 filename normalization classes (8.3 aliases like
  // `TAURIN~1.JSON`, `::$DATA`, trailing dots/spaces) included. Round-6:
  // this identity pass used to be pre-gated on exact basename resemblance,
  // which silently excluded a differently-named symlink and the 8.3
  // filename aliases from the gate — both rode the legacy path while the
  // CLI opened the real staging config. Hard links are path-invisible to
  // realpath (the alias resolves to itself, not to the canonical path), so
  // round 8 added an inode comparison as the second identity leg: a hard
  // link to the canonical config opens the SAME inode upstream, and the
  // legacy verdict for it would re-inject the runtime overlay ahead of the
  // staging nulls — the silent runtime-less direction. The comparison
  // requires nonzero inodes (filesystems without inode semantics report 0,
  // where 0 === 0 would false-match everything) and equal device ids.
  // A spec that realpaths elsewhere and has a different inode — a copy
  // under another name — or that does not exist stays out: for the copy
  // the CLI opens the copied file, whose null-override content then merges
  // on the legacy path (the recorded stageId/sha256 trust family: the
  // gate's contract is the staged file's identity, not its content), and a
  // nonexistent spec fails the CLI's config read.
  const sameFileOnDisk = (resolved) => {
    // Lexical identity: a resolved spec naming the canonical path exactly
    // is the staging config by definition. This leg keeps the identity
    // check total on a clean checkout (no staging on disk), where both the
    // realpath and the stat probes fail — the argv-wiring checks rely on
    // it.
    if (samePath(resolved, canonical)) return true;
    const specRealPath = realpathOf(resolved);
    if (specRealPath !== null && canonicalRealPath !== null
      && samePath(specRealPath, canonicalRealPath)) {
      return true;
    }
    const specStat = statOf(resolved);
    if (specStat !== null && canonicalStat !== null
      && specStat.ino > 0 && canonicalStat.ino > 0
      && specStat.ino === canonicalStat.ino && specStat.dev === canonicalStat.dev) {
      return true;
    }
    if (platform === "win32") {
      // Win32 strips trailing dots/spaces and resolves default `:$DATA`
      // streams when the CLI opens the config, even though libuv realpath
      // and stat reject the unnormalized spelling through `\\?\` paths.
      const aliasCandidate = normalizeWin32AliasPath(resolved);
      if (aliasCandidate !== resolved && samePath(aliasCandidate, canonical)) {
        return true;
      }
      const aliasStat = statOf(aliasCandidate);
      return aliasStat !== null && canonicalStat !== null
        && aliasStat.ino > 0 && canonicalStat.ino > 0
        && aliasStat.ino === canonicalStat.ino && aliasStat.dev === canonicalStat.dev;
    }
    return false;
  };
  const matchesStaging = (resolved) => {
    if (`/${resolved.replaceAll("\\", "/")}`.toLowerCase().endsWith(NSIS_STAGING_CONFIG_SUFFIX)) {
      return true;
    }
    return sameFileOnDisk(resolved);
  };
  const matchFlags = resolvedSpecs.map(([, resolved]) => matchesStaging(resolved));
  if (!matchFlags.some(Boolean)) return false;

  // Round-8 (probed end to end): the gate identity-checks only the
  // staging-matching specs, but the CLI merges EVERY `--config` in argv
  // order (last wins). A non-matching config that merges AFTER the staging
  // config — e.g. an inline JSON
  // `{"bundle":{"windows":{"nsis":{"installerHooks":null}}}}`, which is
  // schema-valid after the merge — used to engage the skip path while the
  // merge deleted the hooks key: makensis ran hookless and the staged
  // resources were never embedded, at exit 0. The refusal is
  // position-aware by design: the wrapper itself injects the platform
  // config BEFORE the caller's staging config on the real `bundle:nsis`
  // flow, and a spec merging BEFORE the staging config cannot neutralize
  // it — every key the staging config sets wins the last-wins merge, and
  // its null overrides still delete the platform mappings. Only a
  // non-matching spec after the LAST staging-matching spec is refused.
  // (A suffix-matching decoy anywhere is already refused by the identity
  // loop below.)
  const lastMatch = matchFlags.lastIndexOf(true);
  const foreignAfter = matchFlags.slice(lastMatch + 1).filter((flag) => !flag).length;
  if (foreignAfter > 0) {
    throw new Error(
      `Refusing to skip Windows runtime staging: ${foreignAfter} config`
      + ` spec(s) merge AFTER the NSIS staging config. The CLI merges every`
      + ` --config in argv order, so a later config can null the staging`
      + ` overrides after the gate and package installers without the`
      + ` runtime. The staging config must be the last --config.`,
    );
  }

  for (const [index, [spec, resolved]] of resolvedSpecs.entries()) {
    if (matchFlags[index] && !sameFileOnDisk(resolved)) {
      throw new Error(
        `Refusing to skip Windows runtime staging: --config ${spec} is not the`
        + ` NSIS staging config ${canonical}.`,
      );
    }
  }
  // The staging config only serves the NSIS installer, and only through
  // `tauri bundle`: on any other subcommand the legacy path re-runs staging
  // and injects the runtime overlay ahead of the caller's --config, so the
  // staging config's null overrides would then delete the runtime's resource
  // mappings from the merged config and package installers without the
  // runtime. Refuse rather than fall back.
  const subcommand = tauriSubcommand(args);
  if (subcommand !== "bundle") {
    throw new Error(
      `Refusing to skip Windows runtime staging: the NSIS staging config`
      + ` serves only the \`tauri bundle\` flow (subcommand:`
      + ` ${subcommand ?? "none"}). Run`
      + " `npm run bundle:nsis` with the staging config, or the regular build"
      + " flow without it.",
    );
  }
  // The staging config's resource mappings are nulled and the runtime overlay
  // is skipped, so any other resolved bundle target would package silently
  // without the runtime. Refuse rather than fall back — the legacy path would
  // re-stage the runtime the NSIS hook already owns.
  const resolvedTargets = windowsBundleTargets(args);
  if (resolvedTargets.length !== 1 || resolvedTargets[0] !== "nsis") {
    throw new Error(
      `Refusing to skip Windows runtime staging: the validated NSIS staging`
      + ` serves only the nsis bundle (resolved targets: ${resolvedTargets.join(", ")}).`
      + " Run the regular build flow without the staging config for any other"
      + " bundle target.",
    );
  }
  verify();
  return true;
}

/**
 * Remove every `--bundles none` request from `args` and report whether at
 * least one was present.
 *
 * `none` is a value owned by this wrapper, not by the Tauri CLI: the
 * lockfile-pinned @tauri-apps/cli rejects it at arg-parse time ("error:
 * invalid value 'none'" — its `--bundles` possible values on Linux are
 * deb/rpm/appimage), and tauri-bundler could not bundle it anyway
 * (`binary_arch()` has no LoongArch variant and panics on the loongarch64
 * triple). It means "run the
 * full pipeline (frontend, sidecar preparation, tauri build) but skip
 * bundling", for pipelines that assemble the installer themselves — the
 * loong64 release build hands the compiled binary to
 * `scripts/package-deb-loongarch64.sh`. The CLI's own equivalent is
 * `--no-bundle` ("Skip the bundling step even if `bundle > active` is
 * `true`"), which `prepareTauriArgs` injects in its place.
 *
 * Accepted spellings mirror `windowsBundleTargets` (`--bundles none`,
 * `-b none`, the `=` forms, and the attached-short `-bnone`). A `none` mixed
 * with real bundle types (`--bundles none,deb`) is deliberately NOT absorbed:
 * it stays in the args and fails at the CLI's value validation, exactly like
 * any other unknown bundle type, instead of silently degrading to no-bundle.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {{args: string[], noBundle: boolean}} The args without the
 *   request, and whether at least one `none` request was found.
 */
/**
 * Every bundle-type word a `-b` spelling carries in a single token, for the
 * conflict scan below: the attached-short forms (`-bnsis`, `-bnsis,deb`) and
 * the combined-short group forms (`-dbnsis` — boolean shorts before `b`
 * carry no value, so the same real-type check applies; left unscanned the
 * token would sit next to the injected `--no-bundle`, where upstream
 * silently lets `--no-bundle` win).
 *
 * @param {string} argument A single argv token.
 * @returns {string[]} The comma-separated bundle-type words, possibly empty.
 */
function attachedOrGroupBundleValues(argument) {
  if (argument.startsWith("-b") && argument.length > 2) {
    return argument.slice(2).split(",");
  }
  if (
    argument.length > 2
    && argument.startsWith("-")
    && argument[1] !== "-"
    && !SHORT_VALUE_CHARS.has(argument[1])
  ) {
    const at = argument.indexOf("b", 2);
    if (at !== -1 && ![...argument.slice(2, at)].some((ch) => SHORT_VALUE_CHARS.has(ch))) {
      return argument.slice(at + 1).replace(/^=/, "").split(",");
    }
  }
  return [];
}

/**
 * Whether the token is a combined-short group whose value short is `b` with
 * the value in the NEXT token (`-db nsis`): upstream applies that value as
 * the bundles request, so next to an absorbed `--no-bundle` it is the same
 * silent win the conflict scan exists for. The attached forms
 * (`-dbnsis`, `-db=nsis,deb`) carry their value words inside the token and
 * are covered by `attachedOrGroupBundleValues`.
 *
 * @param {string} argument A single argv token.
 * @returns {boolean} Whether the token is a space-form `b` group.
 */
function isSpaceFormGroupBundles(argument) {
  if (argument.length < 3 || !argument.startsWith("-") || argument[1] === "-") return false;
  if (SHORT_VALUE_CHARS.has(argument[1])) return false;
  const at = argument.indexOf("b", 2);
  if (at === -1) return false;
  for (const ch of argument.slice(2, at)) {
    if (SHORT_VALUE_CHARS.has(ch)) return false;
  }
  return argument.slice(at + 1).replace(/^=/, "") === "";
}

function extractBundlesNone(args) {
  const rest = [];
  let none = false;
  // Post-`--` tokens are positionals: a `none` request spelled there is
  // never applied by the CLI, so absorbing it (and injecting `--no-bundle`
  // for it) would rewrite an argv the CLI runs verbatim. Stop CLASSIFYING
  // at the mark, but keep pushing the remaining tokens through unchanged —
  // this function builds the argv the CLI receives.
  let endOfOptions = false;
  // Round 9: classification also stops at dev's first runner positional —
  // the CLI streams that region to the runner and rejects `-b` under `dev`
  // outright, so a `none` spelled there is not a wrapper-owned request to
  // absorb (absorbing it would silently rewrite an argv the CLI rejects
  // into a different dev run).
  const scanLimit = tauriScanLimit(args);
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === "--" || index >= scanLimit) endOfOptions = true;
    if (
      !endOfOptions
      && (argument === "--bundles" || argument === "-b")
      && args[index + 1] === "none"
    ) {
      none = true;
      index += 1;
    } else if (
      !endOfOptions
      && (
        argument === "--bundles=none"
        || argument === "-b=none"
        // Attached-short value, same spelling `windowsBundleTargets` reads:
        // only the exact lowercase `none` is the wrapper-owned request; any
        // other attached value (including case variants) fails upstream's
        // value validation.
        || (argument.startsWith("-b") && argument.length > 2 && argument.slice(2) === "none")
      )
    ) {
      none = true;
    } else {
      // Combined-short group member carrying the wrapper-owned request
      // (`-dbnone`, `-db none`, `-db=none` — boolean shorts before `b`,
      // probed upstream as bundles=none). Same absorption family as
      // `-bnone`; any other group value is a real bundle request and stays
      // for the CLI. Absorption must re-emit the boolean shorts ahead of
      // `b` (review P2): `-db none` carries a real `-d` debug request, and
      // swallowing the whole group silently built the default profile with
      // its own output directory.
      const group = endOfOptions ? null : shortGroupValue(args, index, "b");
      if (group && group.value === "none") {
        none = true;
        if (group.consumesNext) index += 1;
        if (group.prefix) rest.push(`-${group.prefix}`);
      } else {
        rest.push(argument);
      }
    }
  }
  return { args: rest, noBundle: none };
}

/**
 * The wrapper-owned `--bundles none` error for a subcommand that has no
 * `--no-bundle`. Shared by the fail-fast validation and the translation so
 * the wording cannot drift between the two sites.
 */
function bundlesNoneCommandError() {
  return new Error(
    "--bundles none is a wrapper-owned build request: the `bundle` subcommand has"
      + " no --no-bundle and cannot skip bundling. Use `tauri build --bundles none`"
      + " (compile without bundling, package yourself) or pass real bundle types.",
  );
}

/**
 * Whether a continuation token next to an absorbed `none` carries a
 * conflicting request: a real bundle type OR a repeated `none`, in the bare
 * or comma-joined form (`--bundles none deb,rpm` is ONE multi-value option
 * upstream; `--bundles none none` is a repeated request). Without the
 * comma/none awareness the wrapper absorbed only `none` and let `deb,rpm`
 * ride as a bare positional, losing the arg-parse error that names
 * --bundles for an error that never mentions it.
 *
 * @param {string|undefined} token The continuation candidate token.
 * @returns {boolean} Whether the token carries a conflicting segment.
 */
function bundlesNoneConflictContinuation(token) {
  if (typeof token !== "string" || !token) return false;
  return token
    .split(",")
    .some((segment) => CLI_BUNDLE_TYPES.has(segment) || segment === "none");
}

/**
 * Wrapper-owned refusal for an unrecognized word inside the greedy
 * space-separated `--bundles` run of an absorbed `none` request. Upstream
 * clap (`num_args(0..)`, value enum validation) fails at arg-parse on the
 * first invalid value in that run rather than treating later non-dash
 * tokens as positionals — verified against the pinned CLI: `build -b app
 * bogus` fails `invalid value 'bogus' for '--bundles [<BUNDLES>...]'`.
 */
function invalidBundlesRunValueError(value) {
  return new Error(
    `invalid value '${value}' for '--bundles [<BUNDLES>...]': a space-separated`
      + " --bundles run after `none` accepts only bundle types or `none`; refusing"
      + " to spill unrecognized words into runner positionals.",
  );
}

/**
 * Validate the ENTIRE contiguous non-dash value run of a space-form
 * `--bundles none` / `-b none` (or group-space `-db none`) option. Only
 * checking the single token at `runStart` left `-b none bogus nsis` with
 * `bogus` and `nsis` spilled into `args` as positionals — silently dropping
 * the `nsis` bundle request once `--no-bundle` is injected. Real bundle
 * types and repeated `none` throw the conflict error; unknown words throw
 * the invalid-value error. Non-`none` space runs are never partially
 * rewritten by `extractBundlesNone`, so they pass to the CLI verbatim and
 * upstream validates their values itself (`-b nsis none` fails upstream on
 * `none`; `-b none nsis deb` fails here on the conflict before `deb` can
 * spill). A flag-first `--bundles none build ...` stops at the subcommand
 * token `build`, matching the wrapper's flag-first contract.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {number} runStart Index of the first token after `none`.
 * @param {number} subcommandIndex Raw-argv subcommand slot index (or -1).
 */
function assertAbsorbedBundlesRunContinuations(args, runStart, subcommandIndex) {
  for (let cursor = runStart; cursor < args.length; cursor += 1) {
    const token = args[cursor];
    if (token.startsWith("-")) break;
    if (cursor === subcommandIndex && token === "build") break;
    if (bundlesNoneConflictContinuation(token)) {
      throw bundlesNoneConflictError();
    }
    for (const segment of token.split(",")) {
      if (!CLI_BUNDLE_TYPES.has(segment) && segment !== "none") {
        throw invalidBundlesRunValueError(segment || token);
      }
    }
  }
}

/**
 * The wrapper-owned error for a real bundle type requested next to an
 * absorbed `--bundles none`. Shared by both conflict shapes (a second
 * `--bundles` spelling, a space-separated continuation of the absorbed one)
 * so the wording cannot drift between them.
 */
function bundlesNoneConflictError() {
  return new Error(
    "conflicting --bundles requests: a real bundle type was requested alongside"
      + " `--bundles none`, and the CLI's --no-bundle would silently win."
      + " Drop one of the two --bundles spellings.",
  );
}

/**
 * Bundle-type words the lockfile-pinned @tauri-apps/cli accepts for `--bundles`:
 * the `PackageType::short_name()` values of tauri-bundler 2.10.6, exposed as
 * the CLI's BundleFormat value enum (verified against the CLI source; the
 * --help listing filters them by host platform and hides `updater`). The
 * value parser is platform-gated too (probed round-6: `-b dmg`/`-b all`
 * fail arg-parse on Linux; round-9 re-probe of the Linux arg-parse set:
 * deb, rpm, appimage, nsis, updater — so `nsis` also applies everywhere,
 * and the original "only updater applies everywhere" note was stale), so
 * this
 * set is deliberately a SUPERSET: its only use is the none-conflict scan
 * below, where over-matching merely refuses argv the CLI rejects anyway,
 * while under-matching would let a real type sit next to the injected
 * `--no-bundle` and silently drop the bundle request.
 */
const CLI_BUNDLE_TYPES = new Set([
  "app",
  "appimage",
  "deb",
  "dmg",
  "ios",
  "msi",
  "nsis",
  "rpm",
  "updater",
]);

/**
 * Absorb the wrapper-owned `--bundles none` request and validate it. The
 * request shapes that can never succeed fail here, from argv alone:
 * `bundle --bundles none` (the subcommand has no --no-bundle), and a real
 * bundle type requested NEXT to an absorbed `none`. The latter has three
 * shapes: a second `--bundles` spelling (after absorption the leftover
 * spelling would sit next to the injected `--no-bundle`, where the CLI
 * silently lets --no-bundle win — the same silent degradation the `none,deb`
 * value mix above refuses); a space-separated continuation of the absorbed
 * spelling (the CLI's `--bundles` is multi-value (`Vec<BundleFormat>` with
 * `num_args(0..)`), so `--bundles none deb` is upstream ONE option with two
 * values, and absorbing only `none` leaves `deb` as a bare runner positional);
 * and the `=` spelling of the absorbed request followed by a bundle-type word
 * (`--bundles=none deb`). The CLI's usage is `tauri build [OPTIONS]
 * [ARGS]...`, so those bare words pass arg-parse and only die deep inside the
 * build with an error that never mentions `--bundles`.
 *
 * `main()` calls this before any preparation work (the sidecar steps take
 * minutes and the outcome is knowable from argv); `prepareTauriArgs` calls
 * it again on the same raw argv next to the translation.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {{args: string[], noBundle: boolean}} The args without the
 *   request, and whether at least one `none` request was found.
 */
/**
 * Index of a bare `build` token outside the subcommand slot, skipping flag
 * values like the scanners do. Round 9: the conflict scans below need this
 * for the flag-first shapes (`--bundles none deb build ...`) where a stray
 * continuation value occupies the subcommand slot — the CLI would reject
 * that argv as an unrecognized subcommand, and naming the `--bundles`
 * conflict beats an error that never mentions `--bundles` (the scans'
 * stated purpose). A `build` spelled after `--` is a positional and never
 * matches.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {number} Index of a bare `build` token, or -1.
 */
function bareBuildTokenIndex(args) {
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === "--") return -1;
    if (TAURI_VALUE_FLAGS.has(argument)) {
      index += 1;
      continue;
    }
    if (shortGroupConsumesNext(args, index)) {
      index += 1;
      continue;
    }
    if (argument === "build") return index;
  }
  return -1;
}

function bundlesNonePlan(args) {
  const { args: rest, noBundle } = extractBundlesNone(args);
  if (noBundle) {
    const commandIndex = tauriCommandIndex(rest);
    if (commandIndex >= 0 && rest[commandIndex] === "bundle") {
      throw bundlesNoneCommandError();
    }
    // Slot-model build, or the flag-first doomed shapes above. Under `dev`
    // a later `build` is a runner argument, not a subcommand — but that
    // argv carries `-b`, which upstream rejects under `dev` outright, so
    // the scans either name the conflict or stay silent on argv the CLI
    // never runs; no runnable shape regresses.
    const buildSubcommand = (commandIndex >= 0 && rest[commandIndex] === "build")
      || bareBuildTokenIndex(rest) !== -1;
    if (buildSubcommand) {
      // Every remaining `--bundles`/`-b` spelling carries a real bundle
      // type: the `none` values were absorbed above. Stop at `--` (and at
      // dev's runner boundary via `tauriScanLimit`): post-`--` tokens go to
      // cargo/runner, never to Tauri's `--bundles` option (`build --bundles
      // none -- -bnsis` is a legal no-bundle build with `-bnsis` streamed).
      const restDoubleDash = rest.indexOf("--");
      const restScanLimit = restDoubleDash === -1 ? rest.length : restDoubleDash;
      const conflicting = rest.slice(0, restScanLimit).some((argument) =>
        argument === "--bundles"
        || argument === "-b"
        || argument.startsWith("--bundles=")
        || argument.startsWith("-b=")
        // clap-legal attached-short value (`-bmsi`, `-bnsis,deb`) and the
        // combined-short group members (`-dbnsis`, `-db=nsis,deb`): the
        // same spelling families `extractBundlesNone` reads for `-bnone`/
        // `-dbnone`. Left unscanned they would sit next to the injected
        // `--no-bundle`, where the CLI silently lets --no-bundle win — so
        // scan the value for a real bundle type like the other spellings.
        // Case variants (`-bNone`) stay behind: upstream rejects them at
        // arg-parse.
        || attachedOrGroupBundleValues(argument)
          .some((value) => CLI_BUNDLE_TYPES.has(value))
        // Combined-short space form (`-db` with the value in the next
        // token): the group is another bundles spelling whose value the
        // CLI applies, so it conflicts like the bare flags above. Its
        // value word sits in the next token, so the real-type scan above
        // cannot see it.
        || isSpaceFormGroupBundles(argument));
      if (conflicting) throw bundlesNoneConflictError();
      // The space-separated continuation of the absorbed spelling, same
      // conflict: `--bundles none deb` is one multi-value option upstream,
      // so the wrapper absorbs `none` and `deb` is left behind as a bare
      // runner positional (the CLI's usage is `tauri build [OPTIONS]
      // [ARGS]...`, so the bare word passes arg-parse and only dies deep in
      // the build with an error that never mentions --bundles). Both the
      // space form and the `=` form of the absorbed spelling are scanned,
      // and the raw args cover both flag orders.
      const rawSubcommandIndex = tauriSubcommandIndex(args);
      const scanLimit = tauriScanLimit(args);
      for (let index = 0; index < scanLimit; index += 1) {
        if (args[index] === "--") break;
        if (
          (args[index] === "--bundles" || args[index] === "-b")
          && args[index + 1] === "none"
        ) {
          assertAbsorbedBundlesRunContinuations(
            args,
            index + 2,
            rawSubcommandIndex,
          );
        }
        if (
          isSpaceFormGroupBundles(args[index])
          && shortGroupValue(args, index, "b")?.consumesNext
          && args[index + 1] === "none"
        ) {
          assertAbsorbedBundlesRunContinuations(
            args,
            index + 2,
            rawSubcommandIndex,
          );
        }
        if (
          (args[index] === "--bundles=none" || args[index] === "-b=none")
          && bundlesNoneConflictContinuation(args[index + 1])
        ) {
          throw bundlesNoneConflictError();
        }
        if (
          (
            args[index] === "-bnone"
            || (shortGroupValue(args, index, "b")?.value === "none"
              && !shortGroupValue(args, index, "b")?.consumesNext)
          )
          && bundlesNoneConflictContinuation(args[index + 1])
        ) {
          // Attached-short or attached-group spelling of the absorbed
          // request: its value lives inside the token, so the next bare
          // token is upstream a runner positional — a real bundle type or
          // `none` there is the same conflict the `=` forms scan for.
          throw bundlesNoneConflictError();
        }
      }
    }
  }
  return { args: rest, noBundle };
}

/**
 * Machine segment of a `--target` triple -> Node `process.arch` notation.
 *
 * When adding an architecture here, the reverse machine map in
 * `codex-bridge.js` must gain it too; `tests/tauri_effective_config.test.js`
 * derives assertions from both tables and turns red if only one changes.
 */
const TARGET_MACHINE_ARCHITECTURES = {
  aarch64: "arm64",
  amd64: "x64",
  arm64: "arm64",
  loongarch64: "loong64",
  x86_64: "x64",
};

/**
 * Triples that deliberately fall back to the host architecture (darwin hosts
 * only). `universal-apple-darwin` builds x86_64 and aarch64 and merges them, so
 * it has no single target architecture; rejecting it as unknown would block
 * macOS packaging. On Linux this triple cannot produce anything, so it must
 * not become a way around the unknown-architecture failure.
 */
const HOST_FALLBACK_TARGET_TRIPLES = new Set(["universal-apple-darwin"]);

/**
 * Refuse cargo `--target` options placed after `--` on `build` and `dev`.
 *
 * Tauri CLI forwards post-`--` tokens verbatim to cargo: `tauri build
 * --no-bundle -- --target aarch64-unknown-linux-gnu` runs `cargo build
 * --target aarch64-unknown-linux-gnu ...`, and `tauri dev -- --target ...`
 * runs `cargo run --target ...` (probed on the lockfile-pinned CLI 2.13.0).
 * Tauri itself computes the binary directory from its OWN `--target`
 * option (unset here, so it looks in `target/release/` or `target/debug/`),
 * while `targetTriple` / `targetArchitecture` stop at `--` and select host
 * overlays/sidecars. On a non-clean tree Tauri can use a stale host binary
 * while cargo compiled the target triple elsewhere. Parsing post-`--`
 * `--target` into wrapper state would not fix Tauri's lookup, so refuse and
 * tell the caller to pass `--target` before `--`.
 *
 * Matches exact `--target` and `--target=<triple>` only: `--target-dir` is a
 * different option, and cargo's `--target` has no `-t` short (`cargo build
 * --help`). Non-`build`/`dev` subcommands (including `bundle`, where the CLI
 * rejects trailing args itself) do not get the refusal.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {string|null} The offending post-`--` token, or null when allowed.
 */
function postDoubleDashCargoTarget(args) {
  const commandIndex = tauriSubcommandIndex(args);
  if (commandIndex < 0 || (args[commandIndex] !== "build" && args[commandIndex] !== "dev")) return null;
  const doubleDashIndex = args.indexOf("--");
  if (doubleDashIndex === -1) return null;
  for (let index = doubleDashIndex + 1; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === "--target" || argument.startsWith("--target=")) {
      return argument;
    }
  }
  return null;
}

function assertNoPostDoubleDashCargoTarget(args) {
  const offending = postDoubleDashCargoTarget(args);
  if (offending === null) return;
  const command = args[tauriSubcommandIndex(args)];
  throw new Error(
    `Refusing cargo target option "${offending}" after "--" on ${command}: Tauri forwards`
      + " post-\"--\" arguments to cargo (cargo would place the binary in"
      + " target/<triple>/release/ or target/<triple>/debug/), while Tauri itself still looks in target/release/"
      + " (or target/debug/ on dev) and the wrapper selects host-architecture overlays/sidecars. Pass --target"
      + ` BEFORE -- to Tauri (for example: ${command} --target <triple> -- <runner args>).`,
  );
}

/**
 * Extract the `--target <triple>` value (`--target X`, `--target=X`, `-t X`,
 * `-t=X`, the attached `-tX`, or the combined-short group members `-dt X`,
 * `-dtX`, `-dt=X`); a repeated `--target` is refused — the pinned CLI is
 * not multi-valued here and rejects the second occurrence at arg-parse
 * ("the argument '--target <TARGET>' cannot be used multiple times",
 * probed round 8; unlike cargo's own `--target`, tauri's is single-valued).
 *
 * The parsing rules and their error messages are shared with
 * `targetArchitecture`, which consumes the machine segment. `main()` also uses
 * the full triple to locate pre-built cross artifacts: cargo target
 * directories are keyed by the whole triple, not by the machine segment.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @returns {string|null} The triple, or null without `--target`.
 * @throws {Error} `--target` is present without a usable value, or repeated.
 */
function targetTriple(args) {
  let triple = null;
  let seen = false;
  const setTriple = (value) => {
    if (seen) {
      throw new Error(
        "--target cannot be used multiple times: the pinned CLI rejects a"
          + ` repeated --target at arg-parse (second value was "${value}").`,
      );
    }
    seen = true;
    triple = value;
  };
  const scanLimit = tauriScanLimit(args);
  for (let i = 0; i < scanLimit; i += 1) {
    const argument = args[i];
    // Post-`--` tokens are positionals to Tauri's own clap parser, so Tauri's
    // `--target` is not one of them and must not steer wrapper target state.
    // On `build` and `dev`, cargo DOES apply a post-`--` `--target` (Tauri forwards it);
    // that bypass is refused up front by assertNoPostDoubleDashCargoTarget
    // rather than misread here into state that cannot fix Tauri's lookup.
    // Past dev's first runner positional the same holds (`tauriScanLimit`).
    if (argument === "--") break;
    if (argument === "--target" || argument === "-t") {
      // A missing value, or a next token that starts with `-` (another flag
      // — round 8 tightened `--`-only to any dash-leading token, matching
      // the probed CLI verdict `build --target -d` → "a value is required
      // for '--target <TARGET>'"), is reported as such; otherwise
      // `--bundles` would be parsed as the machine segment and the error
      // would point at a non-existent architecture problem.
      const value = args[i + 1];
      if (!value || value.startsWith("-")) {
        throw new Error(
          "--target must be followed by a target triple (e.g. aarch64-unknown-linux-gnu),"
            + ` got "${value ?? "(no next argument)"}".`,
        );
      }
      setTriple(value);
      i += 1;
    } else if (argument.startsWith("--target=")) {
      const value = argument.slice("--target=".length);
      if (!value) throw new Error("--target= must be followed by a target triple; the value is empty.");
      setTriple(value);
    } else if (argument.startsWith("-t=")) {
      // clap strips the `=` from an attached short value, so `-t=x` applies
      // target x exactly like `--target x` (same spelling family `-c=`
      // already reads).
      const value = argument.slice("-t=".length);
      if (!value) {
        throw new Error(
          "-t= must be followed by a target triple (a --target spelling);"
            + " the value is empty.",
        );
      }
      setTriple(value);
    } else if (argument.startsWith("-t") && argument.length > 2) {
      // clap-legal attached-short value, `-taarch64-...`: the pinned CLI
      // applies it exactly like `--target` (probed round-6 — extraction
      // used to read only the long forms, so `-t <triple>` cross builds
      // silently picked the host architecture's overlays and sidecars).
      setTriple(argument.slice(2));
    } else {
      const group = shortGroupValue(args, i, "t");
      if (group) {
        // Combined-short group member (`-dt X`, `-dtX`, `-dt=X`): the pinned
        // CLI applies the value exactly like `--target X` (probed round-7:
        // `build -dt <triple> -b bogusv` dies on the -b value validation, so
        // the triple was consumed). Round 6 closed the bare short forms and
        // stopped there — the group spellings kept extracting null, and a
        // `-dt <triple>` cross build silently picked the host
        // architecture's overlays and sidecars, the same wrong-package
        // direction. An attached-empty group value (`-dt=`) must NOT
        // consume the next token (the CLI never applies it); round-9 stage
        // precision: the empty value passes upstream arg-parse (probed:
        // `build --target= -b bogusv` dies on `bogusv` first) and its
        // downstream target-validation fate was not probed, so this
        // refusal matches the unusable-value direction without claiming
        // the stage. A dangling `-dt` or a `-`-leading next token is the
        // CLI's "a value is required" arg-parse error (round 8).
        if (!group.value || group.value.startsWith("-")) {
          throw new Error(
            "--target must be followed by a target triple (e.g. aarch64-unknown-linux-gnu);"
              + " the combined-short spelling (-dt= / -dt without a usable next argument)"
              + " is empty.",
          );
        }
        setTriple(group.value);
        if (group.consumesNext) i += 1;
      }
    }
  }
  return triple;
}

/**
 * Parse the target architecture (Node notation) from `--target <triple>`.
 *
 * Cross builds must pick overlays by the target architecture, not the host
 * one: otherwise `--target aarch64-unknown-linux-gnu` applies the x86_64
 * overlay, which references resources of the wrong architecture and misses
 * what the target overlay actually packages.
 *
 * Reuses the `--target` parsing of `targetTriple` (accepts `--target X`,
 * `--target=X`, `-t X`, `-t=X`, the attached `-tX` and the combined-short
 * group members `-dt X`/`-dtX`/`-dt=X`, last occurrence wins). Returns null
 * without a target, so callers fall back to `process.arch` and the native
 * build is unchanged.
 *
 * An unknown machine segment (`riscv64gc-...`, `armv7-...`) must not return
 * null as well: the cross-build gate lets `!targetArch` through, so overlays,
 * the ASR runtime and the knowledge host would silently fall back to the host
 * architecture - exactly the "target main binary, host-architecture sidecars"
 * package the gate exists to prevent. That case throws. Two exceptions still
 * fall back, because neither is a cross build to an unknown architecture:
 * triples in HOST_FALLBACK_TARGET_TRIPLES (darwin hosts), and hosts whose own
 * arch is not in the table (a native riscv64 build, say), where we cannot tell
 * whether the build is cross at all. Only Linux hosts are gated: the sidecars
 * that are prepared for the host architecture exist only on that path.
 *
 * @param {string[]} args Full argument list passed to tauri.
 * @param {{platform?: string, hostArch?: string}} [options] Host platform and arch.
 * @returns {string|null} "arm64" / "loong64" / "x64", or null when falling back is allowed.
 * @throws {Error} A Linux host cross-builds to a machine segment not in the table.
 */
function targetArchitecture(
  args,
  { platform = process.platform, hostArch = process.arch } = {},
) {
  const triple = targetTriple(args);
  if (!triple) return null;
  if (platform === "darwin" && HOST_FALLBACK_TARGET_TRIPLES.has(triple)) return null;
  const machine = triple.split("-")[0];
  const architecture = TARGET_MACHINE_ARCHITECTURES[machine];
  if (architecture) return architecture;
  const hostIsKnown = Object.values(TARGET_MACHINE_ARCHITECTURES).includes(hostArch);
  if (platform !== "linux" || !hostIsKnown) return null;
  throw new Error(
    `Cannot determine the target architecture of --target ${triple}: the machine segment`
      + ` "${machine}" is not in the architecture table. The host is ${hostArch}; falling`
      + " back to it would pick the wrong overlay and prepare the speech-recognition runtime"
      + " and the shared knowledge host for the host architecture, silently producing a"
      + " package whose main binary targets one architecture while its sidecars target"
      + " another. To support this architecture, extend all of the following (missing (2)"
      + " or (4) silently reintroduces a wrong package; missing (1), (3), (5) or (6) fails the"
      + " build loudly): (1) TARGET_MACHINE_ARCHITECTURES in this file; (2)"
      + " ARCHITECTURE_CONFIG_NAMES in scripts/tauri/platform-config.js (without it"
      + " platformArchitectureConfigPath returns null and the whole architecture overlay is"
      + " skipped); (3) the matching architecture overlay under src-tauri/config/platforms/linux/;"
      + " (4) the Node arch -> machine map in scripts/tauri/codex-bridge.js (without it the"
      + " bridge script falls back to uname -m and packages a host-architecture Node);"
      + " (5) the target list in scripts/prepare-codex-bridge-runtime.sh; (6) the"
      + " LINUX_ASR_ARCHITECTURES table in scripts/tauri/linux-asr-runtime.js. If the triple has"
      + " no single target architecture (like universal binaries, darwin hosts only), add it"
      + " to HOST_FALLBACK_TARGET_TRIPLES instead.",
  );
}

/**
 * Remove the resource declarations matched by `markers` from an overlay and
 * return the result as a replacement for that overlay.
 *
 * This is the single place that documents the approach; the wrappers and the
 * tests only point here.
 *
 * Problem: cross builds may skip preparing the ASR runtime or the shared
 * knowledge host, but the overlays still declare their resource paths.
 * `main()` passes `configSpecs(preparedArgs)` to `writeEffectiveArtifacts`
 * before running Tauri, and it checks that every effective resource exists,
 * so the build stops with a missing-resource error.
 *
 * Why replace instead of layering `{key: null}`: layering null is a valid and
 * shorter route (overlays merge as JSON Merge Patch, see `mergeConfig` in
 * `effective-config.js`). The one
 * reason for replacing is that the removal is filtered from the overlay's own
 * keys, so a future declaration of the same unpreparable kind is removed
 * automatically instead of needing a second key list here. The costs, stated
 * so they are not forgotten: markers match substrings, which is wider than an
 * exact key, and rewriting the whole overlay trades "missed a key" for
 * "dropped a key", which the layer-by-layer comparisons in
 * `tests/tauri_skip_knowledge_host_overlay.test.js` and the near-miss marker
 * tests in the two skip-overlay test files guard against.
 *
 * A reason that does NOT hold: a missed declaration does not fail late in the
 * bundle stage; the `writeEffectiveArtifacts` check fails within seconds,
 * before cargo starts, with the same message for either approach.
 *
 * The tracked config files are not edited instead, because every cross build
 * would then have to restore them, and `tests/tauri_platform_layout.test.js`
 * would stay red. `--config` accepts inline JSON as well as paths (see
 * `linuxStartupWindowConfigSpec`), so no temporary file needs cleaning up;
 * resource paths resolve against src-tauri either way.
 *
 * @param {string} configPath Absolute path of the overlay.
 * @param {string[]} markers Resource source substrings to remove.
 * @returns {string} Inline JSON after removal, or the path when nothing matched.
 */
function configWithoutResources(configPath, markers) {
  let raw;
  try {
    raw = JSON.parse(fs.readFileSync(configPath, "utf8"));
  } catch (error) {
    // A bare SyntaxError does not say which file failed, and these paths are
    // assembled per platform/architecture; keep the original as the cause.
    throw new Error(`Failed to parse config ${configPath}: ${error.message}`, { cause: error });
  }
  const resources = raw?.bundle?.resources;
  if (!resources || typeof resources !== "object") return configPath;
  const kept = Object.fromEntries(
    Object.entries(resources).filter(
      ([source]) => !markers.some((marker) => source.includes(marker)),
    ),
  );
  if (Object.keys(kept).length === Object.keys(resources).length) return configPath;
  return JSON.stringify({ ...raw, bundle: { ...raw.bundle, resources: kept } });
}

/**
 * Drop the ASR resource declaration from the architecture overlay when the
 * ASR runtime build is skipped: `target/linux-asr-runtime/<machine>/sense-voice-main`
 * does not exist then. See `configWithoutResources` for the approach.
 * @param {string} configPath Absolute path of the architecture overlay.
 * @returns {string} Inline JSON after removal, or the path when nothing matched.
 */
function architectureConfigWithoutAsr(configPath) {
  return configWithoutResources(configPath, ["linux-asr-runtime"]);
}

/**
 * Drop the knowledge-host resource declaration from the platform overlay
 * when the shared knowledge host is skipped.
 *
 * The `knowledge-host/` declaration lives in the platform overlay
 * (`config/platforms/linux/tauri.conf.json`); architecture overlays only
 * declare ASR. Skipping the build without removing the declaration fails
 * silently either way: a clean tree packages an empty directory (no server),
 * and a dirty tree packages the server left by an earlier host-architecture
 * build into the other architecture's package. See `configWithoutResources`
 * for the approach.
 * @param {string} configPath Absolute path of the platform overlay.
 * @returns {string} Inline JSON after removal, or the path when nothing matched.
 */
function platformConfigWithoutKnowledgeHost(configPath) {
  return configWithoutResources(configPath, ["knowledge-host"]);
}

/**
 * When the target architecture differs from the host, check that every step
 * that can only prepare host-architecture artifacts has been dealt with.
 *
 * This is a hard failure, not a warning, because the symptoms without a
 * decision are late or silent:
 *   - without `PINVOU3_SKIP_LINUX_ASR`, the SenseVoice script is asked for
 *     the host architecture, so its `requested_arch == host_arch` assertion
 *     passes; the build only stops later at the effective-config resource
 *     check, because the target overlay declares a file that was never
 *     prepared;
 *   - without `PINVOU3_SKIP_KNOWLEDGE_HOST`, `cargo build` runs without
 *     `--target`, the host-architecture server lands where the platform
 *     overlay expects it, and it is packaged into the other architecture's
 *     deb with no warning at all.
 *
 * Each sidecar has two acceptable resolutions, and they are alternatives for
 * the same decision: skip the step (and drop its resource declaration), or
 * guarantee the target-architecture artifact up front via the matching
 * `PINVOU3_*_PREBUILT=1` switch. The pre-built route keeps the overlay
 * declaration, so the artifact is actually packaged; `main()` hands the
 * preparation steps the same decision (the ASR step then requires the
 * engine at `target/linux-asr-runtime/<machine>/sense-voice-main`, the
 * knowledge host copies from `pinvou-knowledge/target/<triple>/release/`).
 *
 * The codex bridge is not on this list: it prepares the target architecture
 * (`PINVOU3_BRIDGE_TARGET_ARCH` in `prepare-codex-bridge-runtime.sh`), so a
 * cross build produces a correct package without skipping it.
 *
 * @param {object} options Target/host architecture and the skip/pre-built switches.
 * @returns {string[]} Descriptions of the violations; empty when the build is fine.
 */
function crossBuildViolations({
  platform,
  targetArch,
  hostArch,
  skipLinuxAsr,
  skipKnowledgeHost,
  prebuiltLinuxAsr = false,
  prebuiltKnowledgeHost = false,
}) {
  if (platform !== "linux" || !targetArch || targetArch === hostArch) return [];
  const problems = [];
  if (!skipLinuxAsr && !prebuiltLinuxAsr) {
    problems.push(
      "the SenseVoice speech-recognition runtime can only be built natively on the target"
        + " architecture; set PINVOU3_SKIP_LINUX_ASR=1 for cross builds, or pre-build the"
        + " engine for the target architecture and set PINVOU3_LINUX_ASR_PREBUILT=1",
    );
  }
  if (!skipKnowledgeHost && !prebuiltKnowledgeHost) {
    problems.push(
      "the shared knowledge host build ignores --target and only produces host-architecture"
        + " binaries; set PINVOU3_SKIP_KNOWLEDGE_HOST=1 for cross builds, or pre-build the"
        + " server for the target triple and set PINVOU3_KNOWLEDGE_HOST_PREBUILT=1",
    );
  }
  return problems;
}

function prepareTauriArgs(
  args,
  {
    platform = process.platform,
    architecture = process.arch,
    stageRuntime = stageWindowsRuntime,
    additionalConfigs = [],
    tauriRoot = TAURI_ROOT,
    verifyValidatedNsisStaging,
    // Normally both skip switches arrive as parameters: `main()` reads the
    // environment once and the gate, the preparation steps and the overlay
    // removal here all use that one result. Reading the variables again here
    // could yield a different answer (the environment changed, or a refactor
    // moved a read after a step that edits env), and a mismatch means either
    // "declaration removed but the artifact still built" or "artifact skipped
    // but still declared" - the latter fails the bundle with a missing
    // resource. The defaults only serve callers that bypass `main()` (tests,
    // other scripts requiring this module).
    skipLinuxAsr = process.env.PINVOU3_SKIP_LINUX_ASR === "1",
    skipKnowledgeHost = process.env.PINVOU3_SKIP_KNOWLEDGE_HOST === "1",
  } = {},
) {
  // Absorb the wrapper-owned `--bundles none` request (see the helper doc):
  // the value never reaches the Tauri CLI, which rejects it at arg-parse
  // time. `main()` hands the raw argv here unfiltered — its own
  // `windowsBundleTargets` pre-parse is unaffected because staging returns
  // null unless the targets include "nsis" — so this is the single point
  // where the request is translated into the CLI's `--no-bundle`. The plan
  // also fails the two never-succeedable request shapes from argv alone
  // (bundle+none, none next to a real bundle type); `main()` already ran it
  // for fail-fast, and re-running it here keeps the translation site honest
  // for direct callers that bypass `main()`.
  // Refuse post-`--` cargo `--target` before overlay/sidecar decisions so a
  // direct caller bypassing `main()` cannot build one triple and package
  // another (`main()` also calls this ahead of every preparation step).
  assertNoPostDoubleDashCargoTarget(args);
  const { args: withoutBundlesNone, noBundle } = bundlesNonePlan(args);
  const prepared = [...withoutBundlesNone];
  const commandIndex = tauriCommandIndex(prepared);
  if (commandIndex < 0) {
    // dev 不注入 packaging overlay。macOS 复用平台 overlay 保持原生顶栏一致；
    // Linux 只注入 dev overlay，让冷启动窗口等 React 首次提交后再显示，避开
    // Mutter/XWayland 首次映射期间视觉表面与输入表面短暂错位。
    // Round 9: dev is identified at the subcommand slot, not by any bare
    // `dev` token — a `dev` spelled after `--` is a positional the CLI
    // rejects ("remove the '--' before it"), and a `build`/`bundle` spelled
    // after `dev` is its runner argument (round-9 probe). Injecting right
    // after the dev token keeps the configs inside dev's own flag region,
    // which the CLI still parses (`dev --config x build` applies the
    // config, then streams `build` to the runner).
    const devIndex = tauriSubcommandIndex(prepared);
    const isDevSubcommand = devIndex >= 0 && prepared[devIndex] === "dev";
    const devConfig = platform === "darwin"
      ? platformConfigPath(platform)
      : platform === "linux"
        ? linuxStartupWindowConfigSpec()
        : null;
    const automaticConfigs = [devConfig, ...additionalConfigs].filter(Boolean);
    if (isDevSubcommand && automaticConfigs.length > 0) {
      // 与 build/bundle 保持相同优先级:自动平台配置在前,调用方显式
      // --config 在后,从而仍可有意覆盖平台默认值。
      const injected = automaticConfigs.flatMap((configPath) => ["--config", configPath]);
      prepared.splice(devIndex + 1, 0, ...injected);
    }
    return prepared;
  }

  // Platform overlay. Skipping the shared knowledge host also removes its
  // resource declaration, which lives in this platform layer.
  const platformConfig = platformConfigPath(platform);
  const automaticConfigs = [
    skipKnowledgeHost && platform === "linux"
      ? platformConfigWithoutKnowledgeHost(platformConfig)
      : platformConfig,
  ];
  if (platform === "linux") automaticConfigs.push(linuxStartupWindowConfigSpec());
  // Cross builds pick the architecture overlay by --target, not by the host.
  // The host platform/arch are passed so targetArchitecture can tell a cross
  // build to an unknown machine (rejected) from a native one (fallback).
  const effectiveArchitecture = targetArchitecture(prepared, {
    platform,
    hostArch: architecture,
  }) || architecture;
  const architectureConfig = platformArchitectureConfigPath(platform, effectiveArchitecture);
  if (architectureConfig) {
    // The Linux guard mirrors the knowledge-host one: the ASR replacement only
    // targets Linux `target/linux-asr-runtime/...` declarations. Without it
    // macOS/Windows overlays would be rewritten too; harmless today only
    // because the marker happens not to match there.
    automaticConfigs.push(
      skipLinuxAsr && platform === "linux"
        ? architectureConfigWithoutAsr(architectureConfig)
        : architectureConfig,
    );
  }
  // The validated-staging path skips both the runtime re-staging and the
  // runtime resource overlay: the NSIS installer hook owns the pre-signed
  // binaries, and injecting the original mappings again would make Tauri
  // enumerate and verify them. The detector re-verifies the staging on disk
  // and refuses when it cannot confirm exact regenerated hooks bytes and full
  // base/runtime resource mappings, so direct build.js skip needs valid staging.
  const stagedRuntime = usesValidatedNsisStaging(prepared, {
    tauriRoot,
    verify: verifyValidatedNsisStaging,
  })
    ? null
    : stageRuntime({ platform });
  const runtimeConfig =
    typeof stagedRuntime === "string" ? stagedRuntime : stagedRuntime?.configPath;
  if (runtimeConfig) automaticConfigs.push(runtimeConfig);
  automaticConfigs.push(...additionalConfigs);
  const injected = automaticConfigs.flatMap((configPath) => ["--config", configPath]);
  // Automatic overlays must precede explicit signing/staging overlays so the
  // caller can intentionally override or remove inherited resource mappings.
  prepared.splice(commandIndex + 1, 0, ...injected);
  // `build`-gated: `bundlesNonePlan` already threw for `bundle` (no
  // --no-bundle there) and for a contradictory second spelling, and `dev`
  // falls through on purpose (it never bundles, so stripping IS the
  // requested semantics). Translate the absorbed `--bundles none` request
  // into the flag the lockfile-pinned @tauri-apps/cli actually accepts
  // (verified against `tauri build --help`: `--no-bundle`, "Skip the
  // bundling step even if `bundle > active` is `true`"). The compiled
  // binary stays at the cargo target dir (`target/<triple>/release/`) for
  // the caller's own packager; value-flag pairs (`--config <spec>`) keep
  // their value adjacency, which is why the flag is spliced before them.
  // Read the subcommand from `prepared`, not the raw argv: the absorbed
  // `--bundles none` tokens shift every index after them, so when the
  // request precedes the subcommand, an index computed on `prepared`
  // points at the wrong token in `args`.
  if (noBundle && prepared[commandIndex] === "build") {
    prepared.splice(commandIndex + 1, 0, "--no-bundle");
  }
  return prepared;
}

function formatElapsed(milliseconds) {
  const totalSeconds = Math.max(0, Math.floor(milliseconds / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  return [
    hours > 0 ? `${hours}h` : null,
    minutes > 0 || hours > 0 ? `${minutes}m` : null,
    `${seconds}s`,
  ].filter(Boolean).join(" ");
}

/**
 * The first bare token of the argv — the subcommand the CLI applies, under
 * the same scanning rules as `tauriCommandIndex`: values of value-taking
 * flags are skipped (`--features dev build` is a BUILD with a cargo feature
 * named `dev`, not a dev run), flag tokens are skipped, and a bare `--` ends
 * the options. Returns null when no bare token exists.
 *
 * `main()` used to detect dev mode with `args.includes("dev")`, which is
 * value-blind: any flag value spelled exactly `dev` (`-c dev`, a future
 * `--features dev`) flipped the wrapper into dev mode — dev-only
 * preparation and the development knowledge-host config merged into a
 * packaged build's effective config.
 *
 * @param {string[]} args Full argument list.
 * @returns {string|null} The subcommand token, or null.
 */
function tauriSubcommand(args) {
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    // Post-`--` tokens are positionals: none of them is the subcommand.
    if (argument === "--") break;
    if (TAURI_VALUE_FLAGS.has(argument)) {
      index += 1;
      continue;
    }
    // Same group-value rule as `tauriCommandIndex`: `-dc dev build` applies
    // `dev` as the config value upstream, so the subcommand is `build`
    // (round-8 fix).
    if (shortGroupConsumesNext(args, index)) {
      index += 1;
      continue;
    }
    if (!argument.startsWith("-")) return argument;
  }
  return null;
}

function tauriPhase(preparedArgs) {
  const subcommand = tauriSubcommand(preparedArgs);
  if (subcommand === "dev") return "dev";
  return subcommand === "build" || subcommand === "bundle" ? subcommand : "command";
}

// Runs the Tauri CLI asynchronously and prints a periodic heartbeat (PID,
// phase, elapsed time) so long release compiles on CI or build machines can be
// told apart from a hung process.
function runTauri(
  preparedArgs,
  {
    environment = process.env,
    spawnChild = spawn,
    heartbeatIntervalMs = 60_000,
    now = Date.now,
    log = console.log,
    setIntervalFn = setInterval,
    clearIntervalFn = clearInterval,
  } = {},
) {
  const tauriCli = require.resolve("@tauri-apps/cli/tauri.js");
  const startedAt = now();
  const phase = tauriPhase(preparedArgs);
  const child = spawnChild(process.execPath, [tauriCli, ...preparedArgs], {
    cwd: APP_ROOT,
    env: { ...environment, [WRAPPER_ENV]: "1" },
    stdio: "inherit",
  });
  const pid = child.pid ?? "unknown";
  log(`[build] Tauri CLI started: pid=${pid}, phase=${phase}`);

  let heartbeat = null;
  if (heartbeatIntervalMs > 0) {
    heartbeat = setIntervalFn(() => {
      log(
        `[build] Tauri CLI still running: pid=${pid}, phase=${phase}, elapsed=${formatElapsed(now() - startedAt)}`,
      );
    }, heartbeatIntervalMs);
    heartbeat?.unref?.();
  }

  return new Promise((resolve, reject) => {
    let settled = false;
    const cleanup = () => {
      if (heartbeat !== null) clearIntervalFn(heartbeat);
    };
    child.once("error", (error) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(error);
    });
    child.once("exit", (code, signal) => {
      if (settled) return;
      settled = true;
      cleanup();
      const elapsed = formatElapsed(now() - startedAt);
      if (signal) {
        log(
          `[build] Tauri CLI stopped by signal: pid=${pid}, phase=${phase}, elapsed=${elapsed}, signal=${signal}`,
        );
        resolve(1);
        return;
      }
      const exitCode = Number.isInteger(code) ? code : 1;
      log(
        `[build] Tauri CLI finished: pid=${pid}, phase=${phase}, elapsed=${elapsed}, exit=${exitCode}`,
      );
      resolve(exitCode);
    });
  });
}

function tauriRuntimeEnvironment(runtime, environment = process.env) {
  return runtime
    ? { ...environment, ORT_DYLIB_PATH: runtime.onnxRuntimeDylib }
    : environment;
}

function supportsChromeDevtoolsMcp(platform = process.platform) {
  return platform === "win32";
}

// Returns the vendor preparation result; the real prepare step downloads the
// vendored tarball asynchronously, so callers must await it to keep staging
// ahead of the resource manifest computation and the Tauri bundle step.
function prepareChromeDevtoolsMcpForPlatform({
  platform = process.platform,
  prepare = prepareChromeDevtoolsMcp,
} = {}) {
  if (!supportsChromeDevtoolsMcp(platform)) return false;
  return prepare({ platform });
}

function withoutChromeDevtoolsMcpOverride(environment) {
  if (!Object.prototype.hasOwnProperty.call(environment, "PINVOU3_CDMCP_BIN")) {
    return environment;
  }
  const sanitized = { ...environment };
  delete sanitized.PINVOU3_CDMCP_BIN;
  return sanitized;
}

function chromeDevtoolsMcpEnvironment(
  development,
  environment = process.env,
  platform = process.platform,
) {
  // Only the Windows WebView2 host currently exposes the app-owned CDP endpoint.
  // Never leak a caller-provided MCP binary override into packaged builds or into
  // the currently inactive WKWebView/WebKitGTK substrate.
  if (!development || !supportsChromeDevtoolsMcp(platform)) {
    return withoutChromeDevtoolsMcpOverride(environment);
  }
  return {
    ...environment,
    PINVOU3_CDMCP_BIN: path.join(
      chromeDevtoolsMcpOutputRoot(platform),
      "build",
      "src",
      "bin",
      "chrome-devtools-mcp.js",
    ),
  };
}

/**
 * @param {object} [overrides] Optional step-function replacements (test seam
 *   for orchestration assertions; production callers pass nothing). Each key
 *   names a step function shadowed locally below so call sites stay verbatim.
 */
const MAIN_DEFAULT_STEPS = {
  ensureWindowsRustToolchain,
  usesValidatedNsisStaging,
  describeWindowsRuntime,
  stageWindowsRuntime,
  stageWindowsOnnxRuntime,
  stageWindowsInstaller,
  prepareCodexBridge,
  prepareChromeDevtoolsMcpForPlatform,
  prepareWindowsCodexBridge,
  prepareKnowledgeHost,
  prepareLinuxAsrRuntime,
  prepareTauriArgs,
  writeEffectiveArtifacts,
  prepareWindowsRustcStackWrapper,
  runTauri,
};

async function main(overrides = {}) {
  const {
    ensureWindowsRustToolchain,
    usesValidatedNsisStaging,
    describeWindowsRuntime,
    stageWindowsRuntime,
    stageWindowsOnnxRuntime,
    stageWindowsInstaller,
    prepareCodexBridge,
    prepareChromeDevtoolsMcpForPlatform,
    prepareWindowsCodexBridge,
    prepareKnowledgeHost,
    prepareLinuxAsrRuntime,
    prepareTauriArgs,
    writeEffectiveArtifacts,
    prepareWindowsRustcStackWrapper,
    runTauri,
  } = { ...MAIN_DEFAULT_STEPS, ...overrides };
  const args = process.argv.slice(2);
  const validateOnly = args[0] === "--validate-only";
  if (validateOnly) args.shift();

  // Smoke-exit for contract tests: validates nothing, runs no gate. The
  // on-disk staging verification lives in `assertValidatedNsisStaging`, and
  // `-ValidateOnly` on stage-resources.ps1 is the hooks authority.
  if (validateOnly) return 0;

  // Value-aware (see tauriSubcommand): a flag VALUE spelled `dev` used to
  // flip the wrapper into dev mode via the bare token search.
  const isDev = tauriSubcommand(args) === "dev";
  const hasTauriBuildCommand = tauriCommandIndex(args) >= 0;
  // Fail fast on a never-succeedable `--bundles none` request before any
  // preparation work: `bundle` + none (and a real bundle type requested next
  // to none) are knowable from argv alone, while the sidecar preparation
  // below takes minutes. `prepareTauriArgs` re-runs the same plan next to
  // the translation for callers that bypass `main()`.
  bundlesNonePlan(args);
  assertNoPostDoubleDashCargoTarget(args);
  // The two skip switches are read exactly once, here: the gate, the
  // preparation steps and the overlay removal (`prepareTauriArgs`) all
  // receive this one result, however many awaits lie in between. See the
  // parameter comment in `prepareTauriArgs` for what a mismatch costs.
  const skipLinuxAsr = process.env.PINVOU3_SKIP_LINUX_ASR === "1";
  const skipKnowledgeHost = process.env.PINVOU3_SKIP_KNOWLEDGE_HOST === "1";
  // The pre-built switches are the alternative resolution of the same two
  // decisions (see crossBuildViolations): they keep the overlay declarations
  // and make the preparation steps accept a target-architecture artifact
  // instead of building one. Read once here and passed down, like the skip
  // switches.
  const prebuiltLinuxAsr = process.env.PINVOU3_LINUX_ASR_PREBUILT === "1";
  const prebuiltKnowledgeHost = process.env.PINVOU3_KNOWLEDGE_HOST_PREBUILT === "1";
  const additionalConfigs = [];
  // Dev compiles with cargo exactly like build/bundle, so a partially
  // installed toolchain must be repaired before `tauri dev` too; the wrapper
  // injection below already covers both paths the same way.
  if (process.platform === "win32" && (hasTauriBuildCommand || isDev)) {
    await ensureWindowsRustToolchain();
  }
  // The detector runs on every subcommand and platform: the door refusal is
  // the documented contract, and a suffix-matching staging config must never
  // silently degrade to the legacy path (its null overrides would delete the
  // runtime's resource mappings from any merge that carries them). Its true
  // result only steers the Windows build doors below.
  // Windows 的 fastembed 使用动态 ONNX Runtime。正式包 staging 完整运行时并通过
  // resource overlay 携带 DLL；dev 只校验并展开 ONNX 组件，避免为 UI 开发准备无关工具。
  const validatedNsisStaging = usesValidatedNsisStaging(args);
  const windowsRuntime = hasTauriBuildCommand && process.platform === "win32"
    ? (validatedNsisStaging
        ? describeWindowsRuntime()
        : stageWindowsRuntime())
    : null;
  const windowsDevRuntime = isDev && process.platform === "win32"
    ? stageWindowsOnnxRuntime()
    : null;
  if (windowsRuntime) {
    stageWindowsInstaller({
      bundleTargets: windowsBundleTargets(args),
      runtime: windowsRuntime,
    });
  }
  const windowsBridgeOptions = windowsRuntime
    ? {
        nodeExecutable: windowsRuntime.nodeExecutable,
        npmExecPath: windowsRuntime.npmExecPath,
      }
    : undefined;
  if (isDev) {
    prepareCodexBridge();
    // Tauri dev does not apply the package resource overlay, so the development process
    // points directly to the verified workspace vendor entry. Only Windows WebView2 exposes
    // app-owned CDP. Linux uses BrowserCore/WebKitWebDriver and macOS product capability is
    // currently disabled; neither platform may prepare or fall back to external Chrome.
    await prepareChromeDevtoolsMcpForPlatform();
    prepareWindowsCodexBridge();
    const developmentHost = prepareKnowledgeHost({ development: true });
    if (developmentHost?.configSpec) additionalConfigs.push(developmentHost.configSpec);
  }
  if (hasTauriBuildCommand) {
    const hostArch = process.arch;
    const triple = targetTriple(args);
    // An unknown machine segment throws here (see `targetArchitecture`)
    // instead of reaching the gate, which lets a null target through.
    const targetArch = targetArchitecture(args);
    const isCrossBuild = targetArch !== null && targetArch !== hostArch;

    // Cross-build consistency gate: fail now rather than ship a package
    // with sidecars of the wrong architecture.
    const violations = crossBuildViolations({
      platform: process.platform,
      targetArch,
      hostArch,
      skipLinuxAsr,
      skipKnowledgeHost,
      prebuiltLinuxAsr,
      prebuiltKnowledgeHost,
    });
    if (violations.length > 0) {
      const detail = violations.map((line) => `  - ${line}`).join("\n");
      throw new Error(
        `Cross build (host ${hostArch} -> target ${targetArch}) is not fully configured:\n${detail}`,
      );
    }

    // SenseVoice can only be built natively on the target architecture
    // (build-sensevoice-runtime.sh requires requested_arch == host_arch and
    // links the host glibc). Cross builds request the target architecture:
    // either the pipeline pre-built the engine and set
    // PINVOU3_LINUX_ASR_PREBUILT=1 (the step then requires it), or the
    // script's architecture assertion fails fast; the overlay declaration is
    // removed in prepareTauriArgs only when the step is skipped.
    if (!skipLinuxAsr) prepareLinuxAsrRuntime(isCrossBuild ? { architecture: targetArch, prebuilt: prebuiltLinuxAsr } : {});
    // The bridge prepares the target architecture: it compiles nothing, it
    // only downloads, verifies and unpacks the official Node tarball, so a
    // cross build can produce a correct package. Without a target the script
    // falls back to uname -m and the native build is unchanged.
    prepareCodexBridge(targetArch ? { targetArch } : {});
    await prepareChromeDevtoolsMcpForPlatform();
    prepareWindowsCodexBridge(windowsBridgeOptions);
    // The shared knowledge host builds host-architecture binaries (cargo build
    // without --target), which would be wrong inside another architecture's
    // package; same class of problem as SenseVoice. Cross builds either skip
    // it or, with PINVOU3_KNOWLEDGE_HOST_PREBUILT=1, copy the server the
    // pipeline pre-built for the exact target triple.
    if (!skipKnowledgeHost) prepareKnowledgeHost(isCrossBuild ? { targetTriple: triple, prebuilt: prebuiltKnowledgeHost } : {});
    if (process.platform === "win32") {
      additionalConfigs.push(WINDOWS_BRIDGE_CONFIG_PATH);
    }
  }

  const preparedArgs = prepareTauriArgs(args, {
    additionalConfigs,
    stageRuntime: () => windowsRuntime,
    // Pass the values computed above instead of letting prepareTauriArgs read
    // the environment again: removing a declaration and skipping its
    // preparation must be the same decision.
    skipLinuxAsr,
    skipKnowledgeHost,
  });
  if (hasTauriBuildCommand) {
    const artifacts = writeEffectiveArtifacts(configSpecs(preparedArgs));
    console.log(`[build] 有效 Tauri 配置: ${artifacts.effectiveConfigPath}`);
    console.log(
      `[build] 安装包资源清单: ${artifacts.resourceManifestPath} (${artifacts.resourceManifest.resourceFileCount} files)`,
    );
  }

  const tauriEnvironment = chromeDevtoolsMcpEnvironment(
    isDev,
    tauriRuntimeEnvironment(windowsRuntime || windowsDevRuntime),
  );
  prepareWindowsRustcStackWrapper({ environment: tauriEnvironment });
  return runTauri(preparedArgs, { environment: tauriEnvironment });
}

if (require.main === module) {
  main().then((exitCode) => {
    process.exitCode = exitCode;
  // eslint-disable-next-line unicorn/prefer-top-level-await -- this CommonJS script runs directly (package.json has no type:module), so top-level await is unavailable; then/catch carry the exit code and the error fallback.
  }).catch((error) => {
    console.error(`[build] ${error.message}`);
    process.exitCode = 1;
  });
}

module.exports = {
  assertNoPostDoubleDashCargoTarget,
  postDoubleDashCargoTarget,
  // Exported for tests: the tables that must change together when adding an
  // architecture are checked by assertions derived from this one.
  TARGET_MACHINE_ARCHITECTURES,
  SHORT_VALUE_CHARS,
  TAURI_VALUE_FLAGS,
  TAURI_SPACE_RUN_FLAGS,
  assertValidatedNsisStaging,
  architectureConfigWithoutAsr,
  configWithoutResources,
  configSpecs,
  configureIsolatedWindowsRustToolchain,
  crossBuildViolations,
  bundlesNonePlan,
  extractBundlesNone,
  platformConfigWithoutKnowledgeHost,
  targetArchitecture,
  chromeDevtoolsMcpEnvironment,
  ensureWindowsRustToolchain,
  formatElapsed,
  main,
  pinnedRustToolchainChannel,
  prepareChromeDevtoolsMcp,
  prepareChromeDevtoolsMcpForPlatform,
  prepareCodexBridge,
  prepareKnowledgeHost,
  prepareLinuxAsrRuntime,
  prepareWindowsCodexBridge,
  prepareWindowsRustcStackWrapper,
  stageWindowsInstaller,
  stageWindowsOnnxRuntime,
  stageWindowsRuntime,
  prepareTauriArgs,
  runTauri,
  supportsChromeDevtoolsMcp,
  targetTriple,
  tauriRuntimeEnvironment,
  tauriCommandIndex,
  tauriSubcommand,
  tauriPhase,
  usesValidatedNsisStaging,
  windowsBundleTargets,
  windowsRustHostTriple,
};
