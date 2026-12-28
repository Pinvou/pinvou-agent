const assert = require("node:assert/strict");
const { EventEmitter } = require("node:events");
const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const {
  BASE_CONFIG_PATH,
  buildResourceManifest,
  composeEffectiveConfig,
  mergeConfig,
} = require("../scripts/tauri/effective-config.js");
const {
  TARGET_MACHINE_ARCHITECTURES,
  TAURI_VALUE_FLAGS,
  assertValidatedNsisStaging,
  chromeDevtoolsMcpEnvironment,
  configSpecs,
  prepareCodexBridge,
  prepareChromeDevtoolsMcpForPlatform,
  prepareWindowsCodexBridge,
  prepareTauriArgs,
  runTauri,
  tauriRuntimeEnvironment,
  tauriCommandIndex,
  tauriSubcommand,
  tauriPhase,
  targetTriple,
  usesValidatedNsisStaging,
  supportsChromeDevtoolsMcp,
  windowsBundleTargets,
  bundlesNonePlan,
  extractBundlesNone,
} = require("../scripts/tauri/build.js");
const {
  APP_ROOT,
  platformArchitectureConfigPath,
  platformConfigPath,
} = require("../scripts/tauri/platform-config.js");
const {
  linuxStartupWindowConfig,
  linuxStartupWindowConfigSpec,
} = require("../scripts/tauri/startup-window-config.js");
const { requireWrapper, WRAPPER_ENV } = require("../scripts/tauri/require-wrapper.js");
const { WINDOWS_BRIDGE_CONFIG_PATH } = require("../scripts/tauri/codex-bridge.js");
const {
  ADAPTED_RESPONSE_SHA256,
  ADAPTER_VERSION,
  GITKEEP,
  applyTargetIdAdapter,
  assertTargetIdAdapterIntegrity,
  expectedMarker,
  isPreparedRoot,
} = require("../scripts/tauri/chrome-devtools-mcp.js");

assert.equal(ADAPTER_VERSION, "pinvou-target-id-v2");
assert.equal(
  ADAPTED_RESPONSE_SHA256,
  "34ca75e0e02f94d55385cd29567cd2ad51570606bb64e63fd6877b45a303c6d6",
);
const thirdPartyNotices = fs.readFileSync(
  path.join(__dirname, "..", "..", "THIRD_PARTY_NOTICES.md"),
  "utf8",
);
const chromeDevtoolsMcpNotice = thirdPartyNotices.match(
  /- chrome-devtools-mcp: Modified by Pinvou Agent during vendoring:[\s\S]*?(?=\n- |\n\n)/,
)?.[0];
assert.ok(chromeDevtoolsMcpNotice, "the chrome-devtools-mcp adapter must be disclosed");
for (const requiredNoticeText of [
  "build/src/McpResponse.js",
  "target_id",
  "conversation and tab ownership",
  "SHA-256",
]) {
  assert.ok(
    chromeDevtoolsMcpNotice.includes(requiredNoticeText),
    `the chrome-devtools-mcp notice must include ${requiredNoticeText}`,
  );
}
assert.deepEqual(
  fs.readFileSync(
    path.join(
      __dirname,
      "..",
      "src-tauri",
      "resources",
      "platforms",
      "windows",
      "chrome-devtools-mcp",
      ".gitkeep",
    ),
  ),
  Buffer.from(GITKEEP, "utf8"),
  "the tracked placeholder must remain byte-for-byte identical to the vendor rewrite",
);
{
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-cdmcp-adapter-"));
  try {
    const sourceDir = path.join(root, "build", "src");
    const responsePath = path.join(sourceDir, "McpResponse.js");
    fs.mkdirSync(sourceDir, { recursive: true });
    const originalSource = [
      "function createStructuredPage(mcpPage) {",
      "    const entry = {",
      "        id: mcpPage.id,",
      "        url: mcpPage.url(),",
      "    };",
      "}",
    ].join("\n");
    const adaptedSource = originalSource.replace(
      "        id: mcpPage.id,\n        url: mcpPage.url(),",
      "        id: mcpPage.id,\n        target_id: mcpPage.targetId,\n        url: mcpPage.url(),",
    );
    const fixtureSha256 = crypto.createHash("sha256").update(adaptedSource).digest("hex");
    fs.writeFileSync(responsePath, originalSource);
    applyTargetIdAdapter(root, { expectedSha256: fixtureSha256 });
    applyTargetIdAdapter(root, { expectedSha256: fixtureSha256 }); // idempotent rebuild
    const adapted = fs.readFileSync(responsePath, "utf8");
    assert.equal(adapted, adaptedSource);
    assert.equal(
      adapted.split("target_id: mcpPage.targetId").length - 1,
      1,
    );
    assert.equal(
      assertTargetIdAdapterIntegrity(root, { expectedSha256: fixtureSha256 }),
      fixtureSha256,
    );

    const entry = path.join(sourceDir, "bin", "chrome-devtools-mcp.js");
    fs.mkdirSync(path.dirname(entry), { recursive: true });
    fs.writeFileSync(entry, "// fixture");
    fs.writeFileSync(path.join(root, "catalog-shim.json"), "{}");
    const fixtureMarker = expectedMarker(fixtureSha256);
    fs.writeFileSync(
      path.join(root, ".vendor-version.json"),
      JSON.stringify(fixtureMarker, null, 2),
    );
    assert.equal(isPreparedRoot(root, fixtureMarker), true);

    fs.appendFileSync(responsePath, "\n// unexpected mutation");
    assert.throws(
      () => assertTargetIdAdapterIntegrity(root, { expectedSha256: fixtureSha256 }),
      /SHA-256 mismatch/,
    );
    assert.equal(isPreparedRoot(root, fixtureMarker), false);

    fs.writeFileSync(responsePath, adaptedSource);
    fs.writeFileSync(
      path.join(root, ".vendor-version.json"),
      JSON.stringify({ ...fixtureMarker, responseSha256: "0".repeat(64) }, null, 2),
    );
    assert.equal(isPreparedRoot(root, fixtureMarker), false);

    fs.writeFileSync(responsePath, "// upstream drift");
    assert.throws(
      () => applyTargetIdAdapter(root, { expectedSha256: fixtureSha256 }),
      /adapter anchor state/,
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

// Hermeticity stub for the linux/default-architecture fixtures: without it
// the default stageWindowsRuntime call would exercise the real windows-runtime
// module on every host. Correction (round-7): the round-5 disclosure claimed
// the stub drops this file's only implicit pin of stageWindowsRuntime's
// off-win32 null guard — it does not. prepareTauriArgs calls stageRuntime
// unconditionally on build/bundle paths, and the darwin build fixture below
// deliberately carries no stub, so the off-win32 null return is still
// exercised and pinned here (mutation-proven: breaking the guard turns that
// fixture red). The stacked corpus's direct pin remains worthwhile since this
// one is incidental.
const noRuntime = () => null;

// Windows 工具链与 rustc stack wrapper 的行为契约(隔离 RUSTUP_HOME、账号
// 探针/隔离修复、wrapper 编译/缓存/显式优先)已统一移入
// tests/windows_rust_toolchain_contract.test.js(node:test),此处不再重复。

let preparedBridge = null;
prepareCodexBridge({
  platform: "linux",
  spawn: (command, args, options) => {
    preparedBridge = { command, args, options };
    return { status: 0 };
  },
});
assert.match(preparedBridge.command, /prepare-codex-bridge-runtime\.sh$/);
assert.deepEqual(preparedBridge.args, []);
preparedBridge = null;
prepareCodexBridge({
  platform: "darwin",
  spawn: (command, args, options) => {
    preparedBridge = { command, args, options };
    return { status: 0 };
  },
});
assert.match(preparedBridge.command, /prepare-codex-bridge-runtime\.sh$/);
assert.deepEqual(preparedBridge.args, []);
preparedBridge = null;
prepareCodexBridge({
  platform: "win32",
  spawn: () => {
    throw new Error("Windows 不应准备 Codex Bridge");
  },
});
assert.equal(preparedBridge, null);
assert.equal(
  prepareWindowsCodexBridge({ platform: "linux" }),
  false,
  "Linux 不应准备 Windows Codex Bridge",
);

// ---- 交叉构建：targetArch -> PINVOU3_BRIDGE_TARGET_ARCH 的映射与注入 ----
//
// 这条链是交叉构建备料的核心机制：build.js 从 `--target` 解析出 node 记法的
// targetArch，codex-bridge.js 把它映射成 machine 名注入环境变量，备料脚本按这个
// 词挑 Node 官方发行包。映射写反或丢键都不会让构建失败，只会**静默**备错架构的
// 料，所以这里必须逐项钉死。
function capturedBridgeSpawn(options) {
  let captured = null;
  prepareCodexBridge({
    ...options,
    spawn: (command, args, spawnOptions) => {
      captured = { command, args, options: spawnOptions };
      return { status: 0 };
    },
  });
  return captured;
}

const bridgeEnvFixture = { PINVOU_TEST_ENV: "kept" };
const hostBridgeSpawn = capturedBridgeSpawn({
  platform: "linux",
  env: bridgeEnvFixture,
});
// 非交叉构建回落到 uname -m：其余环境变量原样透传（deepEqual），但必须是复制的
// 新对象——prepareCodexBridge 在这条路径上要清掉调用环境里可能残留的
// PINVOU3_BRIDGE_TARGET_ARCH，不能动调用方的对象。
assert.deepEqual(
  hostBridgeSpawn.options.env,
  bridgeEnvFixture,
  "非交叉构建必须原样透传环境，让备料脚本回落到 uname -m",
);
assert.notEqual(
  hostBridgeSpawn.options.env,
  bridgeEnvFixture,
  "透传必须走副本，不能把调用方的 env 对象直接交给子进程改动",
);
assert.equal(
  hostBridgeSpawn.options.env.PINVOU3_BRIDGE_TARGET_ARCH,
  undefined,
  "不传 targetArch 时不能注入目标架构",
);

const injectedBridgeMachines = new Set();
for (const [targetArch, machine] of [
  ["arm64", "aarch64"],
  ["loong64", "loongarch64"],
  ["x64", "x86_64"],
]) {
  for (const platform of ["linux", "darwin"]) {
    const crossBridgeSpawn = capturedBridgeSpawn({
      platform,
      targetArch,
      env: bridgeEnvFixture,
    });
    assert.equal(
      crossBridgeSpawn.options.env.PINVOU3_BRIDGE_TARGET_ARCH,
      machine,
      `${platform} 上交叉到 ${targetArch} 必须注入 ${machine}`,
    );
    assert.equal(
      crossBridgeSpawn.options.env.PINVOU_TEST_ENV,
      "kept",
      "注入目标架构不能把其余环境变量丢掉",
    );
    injectedBridgeMachines.add(crossBridgeSpawn.options.env.PINVOU3_BRIDGE_TARGET_ARCH);
  }
}
assert.equal(
  bridgeEnvFixture.PINVOU3_BRIDGE_TARGET_ARCH,
  undefined,
  "注入必须复制一份环境，不能就地污染调用方的 env",
);
// machine 映射里没有的记法回落宿主行为：其余环境变量原样透传（复制，不就地污染），
// 且必须清掉调用环境里可能残留的 PINVOU3_BRIDGE_TARGET_ARCH——那是备料脚本的手动
// 开关，shell 里残留它时若原样透传，非交叉构建会被按残留值备出另一架构的 Node，
// 而 overlay 仍按 process.arch 挑，静默错包只是换了个入口。
// 反例现在用 riscv64（loongarch64 已进入 machine 映射，上面的循环就在注入它）；
// riscv64 是相对主流的目标，哪天真被支持，用它会把这个反例用例本身撞红，还得
// 回头改测试。
const leftoverBridgeEnv = { ...bridgeEnvFixture, PINVOU3_BRIDGE_TARGET_ARCH: "x86_64" };
const fallbackBridgeEnv = capturedBridgeSpawn({
  platform: "linux",
  targetArch: "riscv64",
  env: leftoverBridgeEnv,
}).options.env;
assert.deepEqual(
  fallbackBridgeEnv,
  bridgeEnvFixture,
  "回落时其余环境变量原样透传，残留的 PINVOU3_BRIDGE_TARGET_ARCH 必须被清掉",
);
assert.notEqual(
  fallbackBridgeEnv,
  leftoverBridgeEnv,
  "回落也必须复制一份环境，不能就地污染调用方的 env",
);
assert.equal(
  leftoverBridgeEnv.PINVOU3_BRIDGE_TARGET_ARCH,
  "x86_64",
  "残留值是调用方环境的一部分，只能清副本，不能动调用方的对象",
);

// 注入的词必须落在备料脚本的目标词表里，两个 OS 都要。
//
// 这是 Darwin 别名那条回归的钉子：三元组里 macOS 的 arm64 写作 aarch64
//（aarch64-apple-darwin），而 macOS 的 `uname -m` 返回 arm64。脚本只收
// `Darwin-arm64` 时，darwin 宿主上手工单架构构建会落到 `*)` 硬失败——CI 只用
// universal-apple-darwin（不注入），所以这个洞当时没被任何用例照到。
const bridgeScriptSource = fs.readFileSync(
  path.join(APP_ROOT, "scripts", "prepare-codex-bridge-runtime.sh"),
  "utf8",
);
const bridgeTargetDispatch = bridgeScriptSource.match(
  /case "\$OS_NAME-\$TARGET_MACHINE" in([\s\S]*?)\nesac/u,
)?.[1];
assert.ok(
  bridgeTargetDispatch,
  "备料脚本必须保留按 $OS_NAME-$TARGET_MACHINE 分派的目标词表",
);
const acceptedBridgeTargets = new Set(
  (bridgeTargetDispatch.match(/^[ \t]*[A-Za-z0-9_|-]+\)/gmu) ?? []).flatMap((label) =>
    label.trim().slice(0, -1).split("|"),
  ),
);
for (const machine of injectedBridgeMachines) {
  for (const osName of ["Linux", "Darwin"]) {
    // darwin Node distributions exist only for aarch64/x86_64; loongarch64 is
    // Linux-only and must fall into the bridge script's *) there (a darwin
    // host cannot package it - no darwin-loong64 build exists).
    if (osName === "Darwin" && !["aarch64", "x86_64"].includes(machine)) continue;
    assert.ok(
      acceptedBridgeTargets.has(`${osName}-${machine}`),
      `备料脚本的目标词表必须认得 ${osName}-${machine}，否则交叉构建会落到 *) 硬失败`,
    );
  }
}

// 上面那组分派检查只证明「哪些目标词被接受」，证明不了 `$TARGET_MACHINE` 真是拿
// 注入的变量喂的。哪天重构回落成只按 `uname -m` 推导，上面照样全绿，包里的
// Bridge node 又变回宿主架构——正是交叉构建那个原始 bug。
assert.match(
  bridgeScriptSource,
  /TARGET_MACHINE="\$\{PINVOU3_BRIDGE_TARGET_ARCH:-/u,
  "备料脚本必须从 PINVOU3_BRIDGE_TARGET_ARCH（回落宿主）推导 TARGET_MACHINE，"
    + "否则交叉构建会打出宿主架构的 Node",
);

// 扩展新架构时，build.js 的词表和 codex-bridge.js 的 machine 映射必须同步扩展。
//
// 上面那组用例把 arm64→aarch64 / loong64→loongarch64 / x64→x86_64 逐项写死，
// 钉的是**映射值对不对**；但因为对照表是硬编码的，往 TARGET_MACHINE_ARCHITECTURES
// 里加一个新架构而不动 machine 映射，上面照样全绿。而那正是要防的洞：machine 落成
// undefined → 环境变量不注入 → 备料脚本回落 `uname -m` 按**宿主**架构备 Node →
// 包里的 Bridge node 是宿主架构，全程零报错，恰是要消灭的静默错包。
//
// 所以这条断言两头都**从源码派生**，不硬编码任何架构名：
//   左边 = build.js 的 TARGET_MACHINE_ARCHITECTURES 能产出的全部 node arch；
//   右边 = 真跑一次 prepareCodexBridge、看它到底注没注入（即 machine 映射的键）；
//   再顺着链条查一层 = 注入的那个词必须在备料脚本的目标词表里。
// 任何一处漏改，这里就红。
for (const targetArch of new Set(Object.values(TARGET_MACHINE_ARCHITECTURES))) {
  const injected = capturedBridgeSpawn({
    platform: "linux",
    targetArch,
    env: bridgeEnvFixture,
  }).options.env.PINVOU3_BRIDGE_TARGET_ARCH;
  assert.ok(
    injected,
    `build.js 的 TARGET_MACHINE_ARCHITECTURES 能解析出 ${targetArch}，但 `
      + `codex-bridge.js 的 machine 映射里没有它：交叉构建会静默按宿主架构备 Node。`
      + "两张表必须一起改。",
  );
  for (const osName of ["Linux", "Darwin"]) {
    // darwin Node distributions exist only for aarch64/x86_64; a machine
    // without one (loongarch64) is rejected by the darwin dispatch on
    // purpose, so only its Linux acceptance is derived. The darwin aliases of
    // the machines that do exist stay pinned by the hard-coded loop above.
    if (osName === "Darwin" && !["aarch64", "x86_64"].includes(injected)) continue;
    assert.ok(
      acceptedBridgeTargets.has(`${osName}-${injected}`),
      `${targetArch} 注入的 ${injected} 不在备料脚本的目标词表里（${osName}），`
        + "交叉构建会落到 *) 硬失败",
    );
  }
}

// 派生链再补一环：每个 build.js 能解析出的目标架构，platform-config.js 的
// ARCHITECTURE_CONFIG_NAMES.linux 必须有对应的 overlay。漏配时
// platformArchitectureConfigPath 返回 null，prepareTauriArgs 的
// `if (architectureConfig)` 把整层架构 overlay **静默**跳过——上面那组映射断言
// 照绿，只有这条能照到。反例机器段在 gate 测试里，那边用 armv7（loongarch64 已是映射表里的正式架构）。
for (const targetArch of new Set(Object.values(TARGET_MACHINE_ARCHITECTURES))) {
  assert.ok(
    platformArchitectureConfigPath("linux", targetArch) !== null,
    `build.js 的 TARGET_MACHINE_ARCHITECTURES 能解析出 ${targetArch}，但 `
      + `platform-config.js 的 ARCHITECTURE_CONFIG_NAMES.linux 里没有它：整层架构 `
      + "overlay 会被静默跳过。两张表必须一起改。",
  );
}

assert.throws(() => requireWrapper({}), /禁止绕过平台 overlay/);
assert.doesNotThrow(() => requireWrapper({ [WRAPPER_ENV]: "1" }));

const linuxStartupOverlay = linuxStartupWindowConfigSpec();
const buildArgs = prepareTauriArgs(
  ["--verbose", "build", "--bundles", "deb"],
  { platform: "linux", stageRuntime: noRuntime },
);
assert.equal(tauriCommandIndex(buildArgs), 1, "build command may follow global options");
// Value-taking flags must shadow their next token: `--config build` used to
// make the subcommand scan land on the flag's VALUE, misrouting every gate
// that reads the subcommand. The skip set is load-bearing for the
// validated-staging detector above, so it is pinned directly — every member
// of the set, not just the two historically asserted flags: deleting any
// other member (e.g. `-t`) used to pass the whole suite silently.
for (const valueFlag of TAURI_VALUE_FLAGS) {
  assert.equal(
    tauriCommandIndex([valueFlag, "build", "bundle"]),
    2,
    `the value of ${valueFlag} must never be mistaken for the subcommand`,
  );
}
// The loop above iterates the set itself, so deleting a member only shrinks
// it — round-6 mutation checks proved deleting `-t` or `--config` passed the
// whole suite silently. Pin the membership against a hard-coded list so a
// deletion fails loudly instead.
assert.deepEqual(
  [...TAURI_VALUE_FLAGS].sort((left, right) => (left < right ? -1 : left > right ? 1 : 0)),
  [
    "--additional-watch-folders",
    "--bundles",
    "--config",
    "--features",
    "--port",
    "--runner",
    "--target",
    "-b",
    "-c",
    "-f",
    "-r",
    "-t",
  ],
  "TAURI_VALUE_FLAGS membership drifted: a deleted member lets its value"
    + " shadow a real subcommand again (round 8: the set must cover ALL"
    + " subcommand helps, not only `tauri build --help`)",
);
assert.equal(tauriCommandIndex(["build"]), 0, "a bare subcommand is found directly");
assert.equal(tauriCommandIndex(["--verbose"]), -1, "no subcommand means no index");
// Round-7: dev detection is value-aware (tauriSubcommand replaces the bare
// args.includes("dev")). A flag VALUE spelled `dev` used to flip the wrapper
// into dev mode - dev-only preparation and the development knowledge-host
// config merged into a packaged build's effective config. The repo's cargo
// features have no `dev` member today, so the shadow needs a subcommand-
// level flag value, but the wrapper must not depend on that accident.
assert.equal(tauriSubcommand(["dev"]), "dev");
assert.equal(
  tauriSubcommand(["--features", "dev", "build"]),
  "build",
  "a flag VALUE spelled dev must not flip the wrapper into dev mode",
);
assert.equal(tauriSubcommand(["build", "--features", "dev"]), "build");
assert.equal(
  tauriSubcommand(["-v", "dev"]),
  "dev",
  "a root boolean short before the subcommand must not hide it",
);
assert.equal(
  tauriSubcommand(["-cdev", "build"]),
  "build",
  "an attached short VALUE must not be mistaken for the subcommand",
);
assert.equal(tauriSubcommand(["--", "dev"]), null, "a post-`--` dev is a positional");
assert.equal(tauriSubcommand([]), null);
// Round-8 P2: the mirror previously listed only `tauri build --help`'s
// value flags, so a dev-only value flag's VALUE (`--additional-watch-folders
// build`, probed legal on the pinned CLI) flipped a dev run into the build
// branch — dev-only preparation and packaging overlays spliced into a dev
// argv. Both rows are RED against the build-help-only mirror.
// The misfire is on the build/bundle index scan (`tauriSubcommand` already
// returned `dev` correctly when `dev` led): the pre-round-8 index read the
// watch-folder VALUE as the subcommand (probed: index 2 instead of none).
assert.equal(
  tauriCommandIndex(["dev", "--additional-watch-folders", "build"]),
  -1,
  "a dev-only value flag's VALUE (build) must not flip a dev run to the build branch",
);
assert.equal(
  tauriCommandIndex(["dev", "--port", "bundle"]),
  -1,
  "the dev-only --port value must not shadow the subcommand index either",
);
assert.equal(
  tauriSubcommand(["dev", "--additional-watch-folders", "build"]),
  "dev",
  "the value-aware subcommand scan must also see through the dev value flags",
);
// Round-8: a combined-short group whose value short is last (`-dc x`) takes
// its value from the NEXT token; the value was mistaken for the subcommand
// (probed wrapper verdict: tauriSubcommand(["-dc","dev","build"]) → "dev").
assert.equal(
  tauriSubcommand(["-dc", "dev", "build"]),
  "build",
  "a group-short's space-form VALUE must not be mistaken for the subcommand",
);
assert.equal(
  tauriCommandIndex(["-dc", "build", "bundle"]),
  2,
  "the group value run must not shadow the real subcommand index",
);
// Round-9 P2: `dev` streams every token after its first bare positional to
// the runner (clap trailing_var_arg — probed on the pinned CLI: `tauri dev
// build -c x` ran dev with `-c` streamed to the runner, unvalidated), so a
// `build`/`bundle` spelled after `dev` is a runner argument, never the
// subcommand. The old scan bound ANY bare build/bundle token as the command
// index: `dev build` flipped a dev run into the build branch (full build
// preparation, win32 runtime staging, overlays spliced into the runner
// args). `npm run dev -- build` reaches the shape through the shipped
// wiring. Every row below is RED against the scan-anywhere model.
assert.equal(
  tauriCommandIndex(["dev", "build"]),
  -1,
  "a bare build after dev is dev's runner argument, not the subcommand",
);
assert.equal(
  tauriCommandIndex(["dev", "-f", "a", "build"]),
  -1,
  "dev runner args after a multi-value flag's run must not expose a subcommand either",
);
assert.equal(
  tauriCommandIndex(["dev", "--additional-watch-folders", "x", "build"]),
  -1,
  "dev runner args after a dev value flag must not expose a subcommand",
);
assert.equal(
  tauriCommandIndex(["dev", "--no-watch", "build"]),
  -1,
  "dev boolean flags do not change the runner-positional rule",
);
assert.equal(
  tauriCommandIndex(["dev", "--", "build"]),
  -1,
  "a build spelled after dev's -- mark is streamed to the runner",
);
assert.equal(
  tauriCommandIndex(["dev", "bundle"]),
  -1,
  "the same rule covers a runner argument spelled bundle",
);
assert.equal(
  tauriCommandIndex(["dev", "-", "build"]),
  -1,
  "dev's runner region starts even at a lone-dash positional",
);
// Round-9: the value scanners must not read past dev's runner positionals —
// the CLI never parses flags there, so classifying them produced false-reds
// (`dev --no-watch build -c <staging>` refused "serves only the `tauri
// bundle` flow" while upstream ran plain dev). The door contract below
// stays intact: a staging config in dev's OWN flag region loads upstream
// and is still refused, now naming the real subcommand. (Local literal: the
// shared `validatedNsisOverlay` fixture is declared further down.)
const devStagingSpec = "src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json";
assert.deepEqual(
  configSpecs(["dev", "build", "-c", devStagingSpec]),
  [],
  "a config after dev's runner positional is never loaded upstream — the scan must not see it",
);
assert.deepEqual(
  windowsBundleTargets(["dev", "build", "-b", "nsis"]),
  ["msi", "nsis"],
  "a bundle list after dev's runner positional must not enable the exactly-nsis path",
);
assert.equal(
  targetTriple(["dev", "build", "-t", "aarch64-pc-windows-msvc"]),
  null,
  "a target after dev's runner positional is never applied upstream",
);
assert.equal(
  extractBundlesNone(["dev", "build", "-b", "none"]).noBundle,
  false,
  "a none request in dev's streamed region is not a wrapper-owned request to absorb",
);
assert.equal(
  extractBundlesNone(["dev", "-b", "none"]).noBundle,
  true,
  "dev's own flag region keeps the none absorption (upstream rejects -b there, so the rewrite is the requested semantics)",
);
assert.deepEqual(
  configSpecs(["dev", "-f", "x", "y", "build", "-c", devStagingSpec]),
  [devStagingSpec],
  "bare tokens after a multi-value flag are its VALUES — the config behind the run still loads upstream",
);
for (const loneDashArgv of [
  ["dev", "-f", "-", "--config", "lone-dash.conf.json"],
  ["dev", "-f", "-", "extra-feature", "--config=lone-dash.conf.json"],
  ["dev", "--features", "-", "-c", "lone-dash.conf.json"],
  ["dev", "-f", "-", "runner-word", "--config", "lone-dash.conf.json"],
]) {
  assert.deepEqual(
    configSpecs(loneDashArgv),
    ["lone-dash.conf.json"],
    `clap consumes a lone "-" (and following non-dash words) as -f values, so --config still loads: ${loneDashArgv}`,
  );
}
assert.equal(
  usesValidatedNsisStaging(["dev", "--no-watch", "build", "-c", devStagingSpec]),
  false,
  "the staging skip must not engage — and not refuse — on a config dev never loads (round-9 false-red)",
);
assert.throws(
  () => usesValidatedNsisStaging(["dev", "-c", devStagingSpec]),
  /serves only the `tauri bundle` flow \(subcommand: dev\)/u,
  "a staging config in dev's own flag region loads upstream and must refuse, naming dev",
);
// Round-10: the multi-value families do NOT all continue their value run —
// only the space-run spellings do. An inline-value spelling (`--bundles=x`,
// `--features=x`, the attached shorts `-bx`, `-b=nsis`) ends at its own
// token: upstream reads the NEXT bare token as dev's first runner positional
// (probed on the pinned CLI: `bundle --bundles=nsis msi` and `bundle -bnsis
// msi` both die on "unexpected argument 'msi'", while `-db nsis msi` and
// `--bundles nsis msi` read msi as a SECOND value). The pre-fix boundary
// consumed the run after the inline spellings too, so the runner positional
// (and everything streamed behind it) was swallowed into dev's flag region
// and `dev --features=x build -c <staging>` false-red'd on config dev never
// loads. Every inline row below is RED against that pre-fix shape; the
// space-run control rows keep the bare/group contract pinned.
assert.deepEqual(
  configSpecs(["dev", "--features=x", "build", "-c", devStagingSpec]),
  [],
  "an inline = form ends the value — build is dev's runner positional, the streamed config is invisible",
);
assert.deepEqual(
  configSpecs(["dev", "--bundles=nsis", "build", "-c", devStagingSpec]),
  [],
  "the same inline end-of-value for the bundles = form",
);
assert.deepEqual(
  configSpecs(["dev", "-bx", "build", "-c", devStagingSpec]),
  [],
  "an attached short carries its value inline and ends there",
);
assert.deepEqual(
  configSpecs(["dev", "-b=nsis", "build", "-c", devStagingSpec]),
  [],
  "the attached = short ends the value like the long = form",
);
assert.deepEqual(
  configSpecs(["dev", "--features=x", "--no-watch", "build"]),
  [],
  "after an inline spelling, dev's own flags still parse before the runner positional",
);
assert.deepEqual(
  configSpecs(["dev", "--features", "x", "build", "-c", devStagingSpec]),
  [devStagingSpec],
  "the bare long spelling still owns a space run — build behind it is a feature value",
);
assert.deepEqual(
  configSpecs(["dev", "--bundles", "nsis", "msi", "build", "-c", devStagingSpec]),
  [devStagingSpec],
  "the bare long spelling's run is multi-value like the short form",
);
assert.deepEqual(
  configSpecs(["dev", "-db", "nsis", "build", "-c", devStagingSpec]),
  [devStagingSpec],
  "the group-space spelling continues the run like its bare flag",
);
assert.deepEqual(
  configSpecs(["dev", "-db", "-c", devStagingSpec, "build"]),
  [devStagingSpec],
  "a dangling group takes zero values — the dash token behind it is dev's own flag",
);
assert.equal(
  usesValidatedNsisStaging(["dev", "--features=x", "build", "-c", devStagingSpec]),
  false,
  "the staging gate must not false-red a dev run whose runner positional follows an inline spelling (round-10)",
);
assert.equal(
  usesValidatedNsisStaging(["dev", "-bx", "build", "-c", devStagingSpec]),
  false,
  "same for the attached-short inline spelling",
);
// Round-10: the space-run and inline spellings can sit in ONE argv, and the
// run must stop where the CLI's value ends — a second `--bundles` spelling
// behind a group run carries a real type that must keep the exactly-nsis
// gate from engaging (`bundle -db nsis --bundles msi -c <staging>` resolves
// targets [nsis, msi], and the skip path would ship an msi without the
// runtime; the group-run off-by-one mutant resolves [nsis] and walked
// straight through).
assert.throws(
  () =>
    usesValidatedNsisStaging(["bundle", "-db", "nsis", "--bundles", "msi", "-c", devStagingSpec]),
  /resolved targets: nsis, msi/u,
  "a real type behind a group run must refuse the exactly-nsis skip (multi-spelling interaction)",
);
// Round-10: an attached group member carrying a config (`-dcx`) must not
// occupy or shadow the subcommand slot — the CLI applies config x and binds
// `build`; the wrapper must inject the build overlays there (the attached-
// group slot mutant left a real build without overlays).
assert.equal(
  tauriCommandIndex(["-dcx", "build"]),
  1,
  "an attached group member carrying a config leaves the next bare token in the subcommand slot",
);
assert.deepEqual(
  configSpecs(["-dcx", "build"]),
  ["x"],
  "the attached group's value reaches the config scanners like -c x",
);
assert.deepEqual(
  configSpecs(prepareTauriArgs(["-dcx", "build"], { platform: "linux", stageRuntime: noRuntime })),
  [
    "x",
    platformConfigPath("linux"),
    linuxStartupOverlay,
    platformArchitectureConfigPath("linux", process.arch),
  ],
  "a build behind an attached config group still gets the full build overlay set",
);
// Round-9: dev overlays inject at the subcommand slot — right after `dev`,
// inside dev's own flag region (upstream still parses flags there) — and
// never after a runner positional (`dev -f a build` used to splice the
// configs into the runner args). A `dev` spelled after `--` is a positional
// the CLI rejects ("remove the '--' before it"), so nothing injects.
assert.deepEqual(
  prepareTauriArgs(["dev", "-f", "a", "build"], { platform: "linux", stageRuntime: noRuntime }),
  ["dev", "--config", linuxStartupOverlay, "-f", "a", "build"],
  "dev configs must land in dev's flag region, before any runner positional",
);
assert.deepEqual(
  prepareTauriArgs(["--", "dev"], { platform: "linux", stageRuntime: noRuntime }),
  ["--", "dev"],
  "a post-`--` dev is not a subcommand — no overlay injection into doomed argv",
);
// The phase label reads the same value-aware scan: `tauri -v dev` used to
// log phase=command while the dev branch injected correctly.
assert.equal(tauriPhase(["dev"]), "dev");
assert.equal(tauriPhase(["-v", "dev"]), "dev", "the phase label must see through root boolean shorts");
assert.equal(tauriPhase(["--verbose", "build"]), "build");
assert.equal(tauriPhase(["--config", "x"]), "command");
// architecture 没显式传时默认 process.arch，期望值跟着宿主走：别硬编码 x64，
// 否则这条断言在 arm64 宿主上预存红，而这个文件是顶层脚本式断言、首错即中断，
// 会把它后面的所有断言（含本 PR 新增的接线断言）一起截断。
assert.deepEqual(configSpecs(buildArgs), [
  platformConfigPath("linux"),
  linuxStartupOverlay,
  platformArchitectureConfigPath("linux", process.arch),
]);
const linuxArmArgs = prepareTauriArgs(
  ["build", "--bundles", "deb"],
  { platform: "linux", architecture: "arm64", stageRuntime: noRuntime },
);
assert.deepEqual(configSpecs(linuxArmArgs), [
  platformConfigPath("linux"),
  linuxStartupOverlay,
  platformArchitectureConfigPath("linux", "arm64"),
]);

const explicitOverlay = "custom-signing.json";
const windowsRuntimeOverlay = "target/windows-runtime/tauri.generated.conf.json";
const bundleArgs = prepareTauriArgs(
  ["bundle", "-c", explicitOverlay],
  { platform: "win32", stageRuntime: () => "runtime.generated.json" },
);
assert.deepEqual(configSpecs(bundleArgs), [
  platformConfigPath("win32"),
  "runtime.generated.json",
  explicitOverlay,
]);
const windowsDescriptorArgs = prepareTauriArgs(
  ["bundle", "-c", explicitOverlay],
  {
    platform: "win32",
    stageRuntime: () => ({ configPath: windowsRuntimeOverlay }),
    additionalConfigs: [WINDOWS_BRIDGE_CONFIG_PATH],
  },
);
// 钉住完整合并顺序：runtime overlay 必须先于 additionalConfigs 注入，否则调用方
// 显式 config 里的 null 覆盖语义会随注入顺序改变。
assert.deepEqual(configSpecs(windowsDescriptorArgs), [
  platformConfigPath("win32"),
  windowsRuntimeOverlay,
  WINDOWS_BRIDGE_CONFIG_PATH,
  explicitOverlay,
]);
const validatedNsisOverlay =
  "src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json";
let stagedRuntimeCallCount = 0;
// Round-8: the caller's staging config must be the LAST --config — a
// config merging after it could null the staging overrides (the
// position-aware gate refusal pins that), so the wiring pin carries the
// staging spec last. The injection-ordering claim this row pins (runtime
// overlay before the caller's configs) is unchanged.
const validatedNsisArgs = prepareTauriArgs(
  ["bundle", "--bundles", "nsis", "--config", explicitOverlay, "--config", validatedNsisOverlay],
  {
    platform: "win32",
    stageRuntime: () => {
      stagedRuntimeCallCount += 1;
      return windowsRuntimeOverlay;
    },
    // The staging on disk is what the real gate verifies; this case pins the
    // argv wiring only, so the verification seam is stubbed.
    verifyValidatedNsisStaging: () => {},
  },
);
assert.equal(
  usesValidatedNsisStaging(validatedNsisArgs, { verify: () => {} }),
  true,
);
assert.equal(stagedRuntimeCallCount, 0);
assert.deepEqual(configSpecs(validatedNsisArgs), [
  platformConfigPath("win32"),
  explicitOverlay,
  validatedNsisOverlay,
]);
// The staging config must never reach the legacy path through another
// subcommand door: there the wrapper re-stages the runtime and injects the
// runtime overlay ahead of the caller's --config, so the staging config's
// null overrides would delete the runtime's resource mappings from the
// merged config and package installers without the runtime (the merge is
// last-write-wins). Refusing — not delegating — is the only safe answer;
// no shipped npm script passes the staging config to `build`.
assert.throws(
  () => usesValidatedNsisStaging(["build", "--config", validatedNsisOverlay]),
  /serves only the `tauri bundle` flow/u,
  "a staging config carried by `build` must refuse, not fall back to the"
    + " legacy path",
);
assert.throws(
  () => usesValidatedNsisStaging(["dev", "--config", validatedNsisOverlay]),
  /serves only the `tauri bundle` flow/u,
  "a staging config carried by `dev` must refuse, not fall back",
);
// The subcommand refusal precedes the bundle-target check: even an
// nsis-only request on the wrong door refuses with the flow error.
assert.throws(
  () => usesValidatedNsisStaging(["build", "--config", validatedNsisOverlay, "--bundles", "nsis"]),
  /serves only the `tauri bundle` flow/u,
  "an nsis-only request must still arrive through `tauri bundle`",
);
// The canonical-path check is subcommand-agnostic: a spec that
// end-anchor-matches the staging suffix but resolves elsewhere refuses on
// any door instead of failing open to the legacy path.
assert.throws(
  () => usesValidatedNsisStaging(["build", "--config", `foo/${validatedNsisOverlay}`]),
  /is not the NSIS staging config/u,
  "a suffix-matching but non-canonical config must refuse on the build door too",
);
// The detector must trip on the real package.json argv, not just this
// test's hand-built spelling: a suffix constant drifting away from the
// bundling script would silently downgrade every real bundle:nsis run
// to the legacy re-staging path.
const bundleNsisScript = JSON.parse(
  fs.readFileSync(path.join(__dirname, "..", "package.json"), "utf8"),
).scripts["bundle:nsis"];
const bundleNsisArgv = bundleNsisScript
  .split("&&")
  .map((segment) => segment.trim())
  .filter((segment) => segment.startsWith("node scripts/tauri/build.js "))
  .map((segment) => segment.slice("node scripts/tauri/build.js ".length).split(/\s+/u))
  .flat();
assert.equal(
  usesValidatedNsisStaging(bundleNsisArgv, { verify: () => {} }),
  true,
  "the real bundle:nsis script argv must trip the validated-staging gate",
);
// Fail-open boundary: a config path merely containing the staging suffix
// (not ending with it) must keep the legacy path, so a widened includes()
// match cannot skip runtime validation.
assert.equal(
  usesValidatedNsisStaging(["bundle", "--config", `${validatedNsisOverlay}.bak`]),
  false,
  "a config path containing but not ending with the staging suffix must not trip the gate",
);
// The suffix match runs on the RESOLVED spec, not the raw spelling: the CLI
// loads `nsis-stage/./tauri…`, `release/../release/nsis-stage/tauri…` and
// `release//nsis-stage/tauri…` as the same file as the canonical spelling
// (probed on the pinned CLI), so a raw-textual miss would silently delegate
// the real staging config to the legacy path — the overlay injection that
// makes its null overrides delete the runtime's mappings. Every
// OS-equivalent spelling must engage the gate (bundle door) and refuse on
// any other door, exactly like the canonical spelling.
for (const deviantSpelling of [
  validatedNsisOverlay.replace("nsis-stage/", "nsis-stage/./"),
  validatedNsisOverlay.replace("release/", "release/../release/"),
  validatedNsisOverlay.replace("release/", "release//"),
  `${validatedNsisOverlay}/`,
]) {
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", deviantSpelling],
      { verify: () => {} },
    ),
    true,
    `the OS-equivalent spelling ${deviantSpelling} must engage the gate on the bundle door`,
  );
  assert.throws(
    () => usesValidatedNsisStaging(["build", "--config", deviantSpelling]),
    /serves only the `tauri bundle` flow/u,
    `the OS-equivalent spelling ${deviantSpelling} must refuse on the build door, not fail open`,
  );
}
// The clap-legal attached-short config spellings reach the same config
// reader (`-c=x` strips the `=`, `-cx` attaches the value), so they must be
// visible to the gate like `--config x`.
assert.throws(
  () => usesValidatedNsisStaging(["build", "-c=" + validatedNsisOverlay]),
  /serves only the `tauri bundle` flow/u,
  "an attached `-c=` staging config must refuse on the build door",
);
assert.equal(
  usesValidatedNsisStaging(
    ["bundle", "--bundles", "nsis", "-c" + validatedNsisOverlay],
    { verify: () => {} },
  ),
  true,
  "an attached `-c` staging config must trip the gate on the bundle door",
);
assert.throws(
  () => configSpecs(["-c="]),
  /缺少配置值/u,
  "an empty attached `-c=` value must refuse like a missing --config value",
);
assert.throws(
  () => configSpecs(["--config="]),
  /缺少配置值/u,
  "an empty long-form `--config=` value must refuse like its short form",
);
// Combined-short group members (`-dc x`, `-dcx`, `-dc=x`): clap merges the
// boolean shorts with one value-taking short, and the pinned CLI applies the
// value exactly like `--config x` (probed: `bundle -dc '{'` → "invalid value
// '{' for '--config <CONFIG>'"). A staging config carried this way used to be
// invisible to every scanner — the gate missed it and the legacy path
// silently degraded the staging (probed end-to-end through a symlinked
// parent segment, round-5 fix).
for (const groupSpelling of [
  ["-dc", validatedNsisOverlay],
  ["-dc" + validatedNsisOverlay],
  ["-dc=" + validatedNsisOverlay],
]) {
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", ...groupSpelling],
      { verify: () => {} },
    ),
    true,
    `the ${JSON.stringify(groupSpelling[0])} combined-short config spelling must engage the gate`,
  );
  assert.throws(
    () => usesValidatedNsisStaging(["build", ...groupSpelling]),
    /serves only the `tauri bundle` flow/u,
    `the ${JSON.stringify(groupSpelling[0])} combined-short config spelling must refuse on the build door`,
  );
}
assert.deepEqual(
  configSpecs(["bundle", "-db", "nsis", "-dc", "x"]),
  ["x"],
  "a `-b` group member must not be misread as a config; only the `-c` member carries the value",
);
assert.throws(
  () => configSpecs(["bundle", "-dc="]),
  /缺少配置值/u,
  "an empty combined-short `-dc=` value must refuse like `-c=`",
);
// Round-6: `-dc=` with a FOLLOWING token must refuse WITHOUT consuming it —
// the CLI strips the `=`, fails on the empty config value, and never
// applies the next token (probed: `bundle -dc= x` dies on the empty value).
// Consuming the token made the gate verify a config the CLI never loads.
assert.throws(
  () => configSpecs(["bundle", "-dc=", "following.json"]),
  /缺少配置值/u,
  "an attached-empty group value must refuse without consuming the next token",
);
assert.deepEqual(
  configSpecs(["bundle", "-dc", "taken.json"]),
  ["taken.json"],
  "the bare group form still takes its value from the next token (control)",
);
// Round-7: a bare `--` ends the options upstream (clap's end-of-options
// rule) — everything after it is a positional the CLI never applies as a
// flag. The scanners must stop classifying there. Refusing to see them is
// the safe direction on every door: a post-`--` staging config must NOT
// engage the gate (the CLI never loads it; engaging would take the skip
// path for a merged config that carries no staging overrides — installers
// without the runtime), a post-`--` `nsis` must not enable the exactly-nsis
// skip, and a post-`--` `none` must not be absorbed into an injected
// `--no-bundle`. Without the stop the wrapper rewrites or skips on argv the
// CLI runs verbatim.
assert.deepEqual(
  configSpecs(["build", "--", "--config", "somewhere.json"]),
  [],
  "a post-`--` --config is a positional, not a config the CLI applies",
);
assert.deepEqual(
  windowsBundleTargets(["build", "--", "--bundles", "nsis"]),
  ["msi", "nsis"],
  "a post-`--` --bundles nsis must not enable the exactly-nsis skip path",
);
assert.equal(
  usesValidatedNsisStaging(
    ["bundle", "--", "--config", validatedNsisOverlay, "--bundles", "nsis"],
    { verify: () => {} },
  ),
  false,
  "a staging config spelled after -- must not engage the gate",
);
assert.deepEqual(
  extractBundlesNone(["build", "--", "--bundles", "none"]),
  { args: ["build", "--", "--bundles", "none"], noBundle: false },
  "a post-`--` none request is a positional: pass it through unabsorbed",
);
assert.equal(tauriCommandIndex(["--", "build"]), -1,
  "a post-`--` build is a positional, not the subcommand");
assert.deepEqual(
  bundlesNonePlan(["build", "--", "--bundles", "none"]),
  { args: ["build", "--", "--bundles", "none"], noBundle: false },
  "the plan must not translate a post-`--` none request into --no-bundle",
);
// Spelling completeness matrix: every CLI-applied spelling of each
// wrapper-owned token must reach the scanner that owns its decision. This
// is the net under the per-spelling pins above — the drift bugs this PR's
// history caught (the space-form `--bundles` run, `-bnone`, `-c=`) were all
// single-spelling omissions, so a new spelling family must land in every
// scanner at once.
// Config spellings — the pinned CLI applies all five as one config value,
// so all five must engage the gate:
for (const configSpelling of [
  ["--config", validatedNsisOverlay],
  ["-c", validatedNsisOverlay],
  ["--config=" + validatedNsisOverlay],
  ["-c=" + validatedNsisOverlay],
  ["-c" + validatedNsisOverlay],
]) {
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", ...configSpelling],
      { verify: () => {} },
    ),
    true,
    `the ${JSON.stringify(configSpelling[0])} config spelling must engage the gate`,
  );
}
// Bundle-type spellings keep the skip path for exactly-nsis; only the
// multi-value space form can hide a second type in its value run (the `=`
// and attached forms take exactly one value upstream — probed on the pinned
// CLI: `bundle -bnsis msi` rejects the trailing token at arg-parse with
// "unexpected argument 'msi' found", so nothing bundles and the wrapper's
// single-value read is safe), while comma lists hide one in every spelling:
for (const nsisSpelling of [
  ["--bundles", "nsis"],
  ["-b", "nsis"],
  ["--bundles=nsis"],
  ["-b=nsis"],
  ["-bnsis"],
  // Combined-short group members: upstream reads `-db nsis`/`-dbnsis`
  // exactly like `-b nsis` (probed), so the target scan must see them or
  // `-db nsis` would resolve to the default [msi, nsis].
  ["-db", "nsis"],
  ["-dbnsis"],
  ["-db=nsis"],
]) {
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", ...nsisSpelling, "--config", validatedNsisOverlay],
      { verify: () => {} },
    ),
    true,
    `the ${JSON.stringify(nsisSpelling[0])} bundle spelling must keep the skip path for exactly-nsis`,
  );
}
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "--bundles", "nsis", "msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a space-form value run hiding msi must refuse at the target gate",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-b", "nsis", "msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a space-form short value run hiding msi must refuse at the target gate",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "--bundles=nsis,msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a comma list hiding msi must refuse at the target gate",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-b", "nsis,msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a short space-form comma list hiding msi must refuse at the target gate",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-b=nsis,msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a short equals-form comma list hiding msi must refuse at the target gate",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-dbnsis,msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a combined-short comma list hiding msi must refuse at the target gate",
);
assert.throws(
  () => bundlesNonePlan(["build", "--bundles", "none", "-dbnsis"]),
  /conflicting --bundles requests/u,
  "a combined-short real type next to an absorbed none must refuse",
);
assert.throws(
  () => bundlesNonePlan(["build", "--bundles", "none", "-db", "nsis"]),
  /conflicting --bundles requests/u,
  "a combined-short space-form real type next to an absorbed none must refuse",
);
assert.deepEqual(
  extractBundlesNone(["build", "-dbnone"]),
  { args: ["build", "-d"], noBundle: true },
  "the combined-short -dbnone spelling absorbs the request but keeps the -d short",
);
assert.deepEqual(
  extractBundlesNone(["build", "-db", "none"]),
  { args: ["build", "-d"], noBundle: true },
  "the combined-short space-form -db none spelling absorbs the request but keeps the -d short",
);
assert.deepEqual(
  extractBundlesNone(["build", "-dbnsis"]),
  { args: ["build", "-dbnsis"], noBundle: false },
  "a combined-short real-type value must stay for the CLI (not be absorbed as none)",
);
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-bnsis,msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "an attached comma list hiding msi must refuse at the target gate",
);
// The none-request family must be absorbed wholesale by the plan, case
// variants excepted:
for (const noneSpelling of [
  ["--bundles", "none"],
  ["-b", "none"],
  ["--bundles=none"],
  ["-b=none"],
  ["-bnone"],
]) {
  assert.deepEqual(
    extractBundlesNone(["build", ...noneSpelling]),
    { args: ["build"], noBundle: true },
    `the ${JSON.stringify(noneSpelling[0])} none spelling must be absorbed`,
  );
}
// A staging config with no subcommand token still refuses (the door
// refusal's "subcommand: none" row), never degrading to the legacy path:
assert.throws(
  () => usesValidatedNsisStaging(["--config", validatedNsisOverlay]),
  /subcommand: none/u,
  "a suffix-matching config with no subcommand must refuse, not fall back",
);
// Missing-value refusals at end-of-argv, per parser:
assert.throws(() => configSpecs(["--config"]), /缺少配置值/u,
  "a dangling --config must refuse");
assert.throws(() => configSpecs(["-c"]), /缺少配置值/u,
  "a dangling -c must refuse");
// Round-8: a `-`-leading token can never be a config value (clap refuses it
// with "a value is required for '--config <CONFIG>'", probed for the long
// form: `build --config -bnsis`), for the long spelling, the bare short,
// and the group form alike. All three rows are RED against the pre-round-8
// scanner, which classified the flag-looking token as a spec.
assert.throws(() => configSpecs(["build", "--config", "-bnsis"]), /缺少配置值/u,
  "a -leading token must refuse as a missing --config value");
assert.throws(() => configSpecs(["build", "-c", "-bnsis"]), /缺少配置值/u,
  "a -leading token must refuse as a missing -c value");
assert.throws(() => configSpecs(["build", "-dc", "-bnsis"]), /缺少配置值/u,
  "a -leading token must refuse as a missing -dc group value");
// Round-8: `-d=c` (`=` after boolean shorts only) is rejected by the CLI
// outright ("unexpected argument '-=' "), so the scanner must not classify
// the following token as the group's value.
assert.deepEqual(configSpecs(["build", "-d=c", "staging.json"]), [],
  "an =-after-boolean-short group spelling is CLI-rejected and carries no config");
// A dangling --bundles/-b at end-of-argv supplies ZERO values upstream
// ([<BUNDLES>...] is a multi-value option; probed round-7: the CLI proceeds
// with the default targets and never prints "a value is required"), so the
// scanner must resolve the default list instead of refusing a legal
// invocation. An explicit empty-string token stays refused.
assert.deepEqual(windowsBundleTargets(["--bundles"]), ["msi", "nsis"],
  "a dangling --bundles is a zero-value request upstream: default targets");
assert.deepEqual(windowsBundleTargets(["-b"]), ["msi", "nsis"],
  "a dangling -b is a zero-value request upstream: default targets");
assert.throws(() => windowsBundleTargets(["--bundles", ""]), /缺少 bundle 类型/u,
  "an explicit empty-string bundle token stays unrepresentable");
// Round-8: the group spelling is the SAME multi-value option upstream
// (probed: `build -db nsis msi` dies on 'msi' as the SECOND bundles value),
// so its space form must consume the whole run too — the old first-value
// read resolved [nsis] and walked the exactly-nsis gate on an nsis+msi
// request. Both rows are RED against the pre-round-8 scanner.
assert.throws(
  () => usesValidatedNsisStaging(
    ["bundle", "-db", "nsis", "msi", "--config", validatedNsisOverlay],
  ),
  /serves only the nsis bundle/u,
  "a group space-form value run hiding msi must refuse at the target gate",
);
assert.deepEqual(
  windowsBundleTargets(["build", "-db", "nsis", "msi"]),
  ["nsis", "msi"],
  "the group spelling must consume the same multi-value run as the bare flag",
);
// A valueless group (dangling `-db`, or a `-`-leading next token) supplies
// ZERO values upstream exactly like the bare dangling flag (probed round 8:
// `build -db -c x` and a dangling `-db` both proceed), so the scanner must
// resolve the default targets instead of classifying the next flag as a
// bundle type or refusing.
assert.deepEqual(windowsBundleTargets(["build", "-db"]), ["msi", "nsis"],
  "a dangling -db is a zero-value request upstream: default targets");
assert.deepEqual(windowsBundleTargets(["build", "-db", "-c", "x"]), ["msi", "nsis"],
  "a -db group followed by a flag is a zero-value request: default targets");
// Round-8: an empty token anywhere in a multi-value run is refused — the
// CLI rejects "" at value validation, so filtering it out silently
// pretended to accept a request the CLI never ran (the old check fired
// only in the immediate-next position).
assert.throws(() => windowsBundleTargets(["--bundles", "nsis", "", "msi"]),
  /缺少 bundle 类型/u,
  "an empty token mid-run stays unrepresentable");
assert.throws(() => windowsBundleTargets(["-db", "nsis", ""]), /缺少 bundle 类型/u,
  "an empty token in a group value run stays unrepresentable");
// Repeated flags accumulate across spelling pairs instead of shadowing:
assert.deepEqual(
  windowsBundleTargets(["--bundles", "nsis", "--bundles", "msi"]),
  ["nsis", "msi"],
  "repeated --bundles space forms must accumulate",
);
assert.deepEqual(
  windowsBundleTargets(["-b=nsis", "--bundles=msi"]),
  ["nsis", "msi"],
  "repeated --bundles `=` forms must accumulate",
);
const windowsCodexArgs = prepareTauriArgs(
  ["build", "-c", explicitOverlay],
  {
    platform: "win32",
    // 这里只验证 Codex Bridge overlay 顺序；私有 runtime staging 由上一个用例
    // 和独立 Windows 发布契约覆盖，不能让通用 Windows Rust CI 依赖私有仓凭据。
    stageRuntime: noRuntime,
    additionalConfigs: [WINDOWS_BRIDGE_CONFIG_PATH],
  },
);
assert.deepEqual(configSpecs(windowsCodexArgs), [
  platformConfigPath("win32"),
  WINDOWS_BRIDGE_CONFIG_PATH,
  explicitOverlay,
]);
assert.deepEqual(
  prepareTauriArgs(["dev"], { platform: "linux", stageRuntime: noRuntime }),
  ["dev", "--config", linuxStartupOverlay],
  "Linux dev must hide the main window until the first React commit",
);
assert.deepEqual(
  prepareTauriArgs(["dev"], { platform: "win32", stageRuntime: noRuntime }),
  ["dev"],
  "Windows dev must not receive packaging overlays",
);
assert.deepEqual(
  configSpecs(prepareTauriArgs(["dev", "-c", explicitOverlay], { platform: "linux", stageRuntime: noRuntime })),
  [linuxStartupOverlay, explicitOverlay],
  "explicit Linux dev overlays must override the automatic cold-start overlay",
);
const linuxKnowledgeHostDevOverlay = JSON.stringify({
  bundle: { resources: { "target/knowledge-host-dev/": "runtime/knowledge-host" } },
});
assert.deepEqual(
  configSpecs(prepareTauriArgs(["dev", "-c", explicitOverlay], {
    platform: "linux",
    additionalConfigs: [linuxKnowledgeHostDevOverlay],
  })),
  [linuxStartupOverlay, linuxKnowledgeHostDevOverlay, explicitOverlay],
  "Linux dev host resources must be injected before caller overrides",
);
assert.deepEqual(
  prepareTauriArgs(["dev"], { platform: "darwin" }),
  ["dev", "--config", platformConfigPath("darwin")],
  "macOS dev must receive the platform overlay (native titlebar) to match packaged output",
);
assert.deepEqual(
  prepareTauriArgs(["dev", "--features", "benchmark-hooks"], { platform: "darwin" }),
  [
    "dev",
    "--config",
    platformConfigPath("darwin"),
    "--features",
    "benchmark-hooks",
  ],
  "opt-in Cargo features must reach the Tauri Cargo build unchanged",
);
assert.deepEqual(
  prepareTauriArgs(
    ["build", "--features", "benchmark-hooks", "--target", "universal-apple-darwin"],
    { platform: "darwin" },
  ),
  [
    "build",
    "--config",
    platformConfigPath("darwin"),
    "--features",
    "benchmark-hooks",
    "--target",
    "universal-apple-darwin",
  ],
  "opt-in features must stay caller-supplied instead of being baked into normal macOS builds",
);
assert.deepEqual(
  configSpecs(prepareTauriArgs(["dev", "-c", explicitOverlay], { platform: "darwin" })),
  [platformConfigPath("darwin"), explicitOverlay],
  "explicit macOS dev overlays must override the automatic platform overlay",
);
const buildSource = fs.readFileSync(
  path.join(__dirname, "..", "scripts", "tauri", "build.js"),
  "utf8",
);
assert.match(
  buildSource,
  /if \(isDev\)[\s\S]*?prepareWindowsCodexBridge\(\)/,
  "Windows dev must prepare the ACP Bridge without packaging overlays",
);
// What is pinned here is "the direct npm/Tauri entry injects the Windows
// compiler stack wrapper, and does so before the Tauri CLI runs" — not the
// exact statement main() ends with. A verbatim `return runTauri(preparedArgs,
// { environment: tauriEnvironment });` pin went red on a semantically
// equivalent refactor (assigning or awaiting the exit code) while claiming to
// pin stack-wrapper injection, so the call and its ordering are checked
// instead.
const stackWrapperCall =
  "prepareWindowsRustcStackWrapper({ environment: tauriEnvironment })";
const stackWrapperIndex = buildSource.indexOf(stackWrapperCall);
assert.ok(
  stackWrapperIndex >= 0,
  "the direct npm/Tauri entry must inject the Windows compiler stack wrapper",
);
const runTauriAfterWrapper = buildSource.indexOf("runTauri(", stackWrapperIndex);
assert.ok(
  runTauriAfterWrapper > stackWrapperIndex,
  "the stack wrapper must be injected before the Tauri CLI is spawned",
);
// 这条要钉的是**顺序**：备料必须发生在清单生成之前，否则 bundle 会以
// 「安装包资源不存在」失败。
//
// 原先它是逐字匹配那一行的写法（`if (process.env.PINVOU3_SKIP_LINUX_ASR !== "1")
// prepareLinuxAsrRuntime();`）。那样任何等价重构都会把它弄红，而真正要守的顺序
// 反倒没被检查——把开关读取上移成局部常量就是这么撞上的。改成按位置比较。
// 交叉构建可能给备料调用传选项（目标架构、预构建引擎），所以钉的是打包路径上的
// 这次调用本身，而不是无参形态。
assert.ok(
  buildSource.includes("prepareLinuxAsrRuntime("),
  "Linux packaging must still prepare the SenseVoice runtime",
);
assert.ok(
  buildSource.indexOf("prepareLinuxAsrRuntime(") < buildSource.indexOf("writeEffectiveArtifacts("),
  "Linux packaging must prepare the architecture-specific SenseVoice runtime before manifest generation",
);
// 共享知识库还有一条 dev 路径的调用（`development: true`），所以裸的
// prepareKnowledgeHost( 匹配证明不了打包路径已接线：钉打包路径的守卫，连同
// 「清单生成之前」的顺序一起。
assert.match(
  buildSource,
  /if \(!skipKnowledgeHost\) prepareKnowledgeHost\(/u,
  "Linux packaging must still prepare the knowledge host",
);
assert.ok(
  buildSource.indexOf("if (!skipKnowledgeHost) prepareKnowledgeHost(")
    < buildSource.indexOf("writeEffectiveArtifacts("),
  "Linux packaging must prepare the knowledge host before manifest generation",
);
// 交叉构建要能显式跳过 ASR（SenseVoice 只能在目标架构上原生构建）。
assert.match(buildSource, /skipLinuxAsr/u, "the ASR step must stay skippable for cross builds");
// 上面那组用例只证明「给了 targetArch 就会注入正确的词」；这条补上另一头的接线：
// 解析出来的目标架构确实被交给了 Bridge 备料。钉属性简写 `{ targetArch }`
// 本身，而不是只要求调用里出现 `targetArch` 字样——后者会让
// `prepareCodexBridge(targetArch ? {} : {})` 或 `{ targetArch: undefined }`
// 混过去（`targetArch` 还在三元条件里）。行为级转发断言在
// tauri_cross_build_gate.test.js 的 main(overrides) 用例里再钉一遍。
assert.match(
  buildSource,
  /prepareCodexBridge\(targetArch \? \{ targetArch \} : \{\}\);/u,
  "Bridge 必须按解析出的目标架构备料（完整 { targetArch } 实参），否则交叉构建会静默备一份宿主架构的料",
);
// 上面那条断言只要同一次调用里出现 targetArch 就过，所以 `{ targetArch: hostArch }`
// 这种错值也能混过去。这里反向禁止宿主架构出现在调用里：main() 里能交给 Bridge
// 的只能是解析出来的目标。
assert.doesNotMatch(
  buildSource,
  /prepareCodexBridge\([^)]*hostArch/u,
  "Bridge 不得按宿主架构备料，否则交叉构建会静默打出宿主架构的 Node",
);
const preparedBrowserPlatforms = [];
for (const platform of ["win32", "darwin", "linux"]) {
  const result = prepareChromeDevtoolsMcpForPlatform({
    platform,
    prepare: (options) => {
      preparedBrowserPlatforms.push(options.platform);
      return "prepared";
    },
  });
  assert.equal(
    result,
    platform === "win32" ? "prepared" : false,
    `${platform} must follow its declared Chrome MCP packaging capability`,
  );
  assert.equal(supportsChromeDevtoolsMcp(platform), platform === "win32");
}
assert.deepEqual(
  preparedBrowserPlatforms,
  ["win32"],
  "only the Windows WebView2 backend may prepare chrome-devtools-mcp",
);
const browserDevEnvironment = chromeDevtoolsMcpEnvironment(
  true,
  { PINVOU_TEST_ENV: "kept" },
  "win32",
);
assert.equal(browserDevEnvironment.PINVOU_TEST_ENV, "kept");
assert.match(
  browserDevEnvironment.PINVOU3_CDMCP_BIN,
  /resources[\\/]platforms[\\/]windows[\\/]chrome-devtools-mcp[\\/]build[\\/]src[\\/]bin[\\/]chrome-devtools-mcp\.js$/,
);
for (const platform of ["darwin", "linux"]) {
  const displayOnlyEnvironment = chromeDevtoolsMcpEnvironment(
    true,
    { PINVOU_TEST_ENV: "kept", PINVOU3_CDMCP_BIN: "stale-external-entry" },
    platform,
  );
  assert.deepEqual(
    displayOnlyEnvironment,
    { PINVOU_TEST_ENV: "kept" },
    `${platform} inactive browser substrate must neither inject nor inherit a Chrome MCP entry`,
  );
}
assert.deepEqual(
  chromeDevtoolsMcpEnvironment(
    false,
    { PINVOU_TEST_ENV: "kept", PINVOU3_CDMCP_BIN: "stale-external-entry" },
    "win32",
  ),
  { PINVOU_TEST_ENV: "kept" },
  "packaged Windows builds must resolve chrome-devtools-mcp only from the app resource directory",
);
const { test: runTauriTest } = require("node:test");

runTauriTest("runTauri resolves 0 and stops its heartbeat on child exit 0", async () => {
  let tauriInvocation = null;
  const tauriLogs = [];
  const fakeTauriChild = new EventEmitter();
  fakeTauriChild.pid = 4242;
  let currentTime = 0;
  let heartbeatCallback = null;
  let heartbeatCleared = false;
  let heartbeatUnrefed = false;
  const tauriResult = runTauri(["build"], {
    environment: { PINVOU_TEST_ENV: "kept" },
    spawnChild: (command, args, options) => {
      tauriInvocation = { command, args, options };
      return fakeTauriChild;
    },
    heartbeatIntervalMs: 60_000,
    now: () => currentTime,
    log: (message) => tauriLogs.push(message),
    setIntervalFn: (callback, interval) => {
      assert.equal(interval, 60_000);
      heartbeatCallback = callback;
      return {
        unref() {
          heartbeatUnrefed = true;
        },
      };
    },
    clearIntervalFn: () => {
      heartbeatCleared = true;
    },
  });
  assert.equal(tauriInvocation.command, process.execPath);
  assert.match(tauriInvocation.args[0], /@tauri-apps[\\/]cli[\\/]tauri\.js$/);
  assert.equal(tauriInvocation.args[1], "build");
  assert.equal(tauriInvocation.options.env[WRAPPER_ENV], "1");
  assert.equal(tauriInvocation.options.env.PINVOU_TEST_ENV, "kept");
  const ortEnvironment = tauriRuntimeEnvironment(
    { onnxRuntimeDylib: "C:\\runtime\\onnxruntime.dll" },
    { PINVOU_TEST_ENV: "kept" },
  );
  assert.equal(ortEnvironment.PINVOU_TEST_ENV, "kept");
  assert.equal(ortEnvironment.ORT_DYLIB_PATH, "C:\\runtime\\onnxruntime.dll");
  assert.match(tauriLogs[0], /pid=4242, phase=build/);
  currentTime = 61_000;
  heartbeatCallback();
  assert.match(tauriLogs[1], /phase=build, elapsed=1m 1s/);
  fakeTauriChild.emit("exit", 0, null);
  assert.equal(
    heartbeatCleared,
    true,
    "the heartbeat must stop once the Tauri CLI exits",
  );
  assert.equal(
    heartbeatUnrefed,
    true,
    "the heartbeat timer must be unrefed so it cannot keep the build process alive",
  );
  assert.match(tauriLogs[2], /phase=build, elapsed=1m 1s, exit=0/);
  assert.equal(await tauriResult, 0);
});

runTauriTest("runTauri reports the dev phase and resolves 0 on dev exit 0", async () => {
  const devLogs = [];
  const devChild = new EventEmitter();
  devChild.pid = 4243;
  const devResult = runTauri(["dev"], {
    environment: {},
    spawnChild: () => devChild,
    heartbeatIntervalMs: 0,
    log: (message) => devLogs.push(message),
  });
  assert.match(devLogs[0], /pid=4243, phase=dev/);
  devChild.emit("exit", 0, null);
  assert.match(devLogs[1], /phase=dev, elapsed=0s, exit=0/);
  assert.equal(await devResult, 0);
});

// 非零退出码必须原样穿透 runTauri 的 Promise（round-7 补钉）：此前两个
// fake child 都只发 exit(0, null)，把解析恒定成 0 的变异整个套件照绿——
// 而 main() 恰好用这个解析值写 process.exitCode，丢掉子进程退出码会把
// 失败的构建当成绿色 CI 交付。main() 的接线已在
// windows_rust_toolchain_contract 里钉过语句；这里钉的是值本身。
// Awaited inside node:test (like the signal/error cases below) so a mutant
// fails an attributed assertion with exit 1, never a post-test rejection.
runTauriTest("runTauri passes a non-zero child exit code 3 through unchanged", async () => {
  const failingLogs = [];
  const failingChild = new EventEmitter();
  failingChild.pid = 4244;
  const failingResult = runTauri(["build"], {
    environment: {},
    spawnChild: () => failingChild,
    heartbeatIntervalMs: 0,
    log: (message) => failingLogs.push(message),
  });
  failingChild.emit("exit", 3, null);
  assert.match(failingLogs[1], /phase=build, elapsed=0s, exit=3/);
  assert.equal(
    await failingResult,
    3,
    "a non-zero child exit must resolve through runTauri unchanged",
  );
});

// Signal and spawn-error exit paths: main() writes runTauri's resolved value to
// process.exitCode, so `signal` resolving 0 or `error` resolving 0 turns a
// SIGKILL'd / unspawnable CLI into a green build. Pinned with async node:test
// cases (awaited by the runner under both `node --test` and direct `node`).
runTauriTest("runTauri resolves 1 (never 0) when the child exits via signal", async () => {
  for (const signal of ["SIGTERM", "SIGKILL"]) {
    const child = new EventEmitter();
    child.pid = 4245;
    const promise = runTauri(["build"], {
      environment: {},
      spawnChild: () => child,
      heartbeatIntervalMs: 0,
      log: () => {},
    });
    child.emit("exit", null, signal);
    assert.equal(await promise, 1, `signal ${signal} must resolve non-zero exit code 1`);
  }
});
runTauriTest("runTauri rejects (never resolves 0) when the child emits error", async () => {
  const child = new EventEmitter();
  child.pid = 4246;
  const promise = runTauri(["build"], {
    environment: {},
    spawnChild: () => child,
    heartbeatIntervalMs: 0,
    log: () => {},
  });
  const spawnError = new Error("spawn ENOENT (effective-config probe)");
  const assertion = assert.rejects(promise, (error) => error === spawnError);
  child.emit("error", spawnError);
  await assertion;
});
runTauriTest("runTauri resolves 1 for null exit code without signal", async () => {
  const child = new EventEmitter();
  child.pid = 4247;
  const promise = runTauri(["build"], {
    environment: {},
    spawnChild: () => child,
    heartbeatIntervalMs: 0,
    log: () => {},
  });
  child.emit("exit", null, null);
  assert.equal(await promise, 1, "non-integer exit code must fail closed to 1");
});

const linux = composeEffectiveConfig([
  platformConfigPath("linux"),
  linuxStartupOverlay,
]).effectiveConfig;
assert.deepEqual(linux.bundle.targets, ["deb"]);
assert.equal(linux.app.windows[0].visible, false);
assert.match(linux.app.windows[0].url, /[?&]startupWindow=hidden(?:&|$)/);
assert.match(linux.build.beforeBuildCommand, /require-wrapper\.js build/);
assert.match(
  linux.build.beforeBuildCommand,
  /npm run build:ui/,
  "release build must resolve Vite from repository dependencies",
);
assert.doesNotMatch(
  linux.build.beforeBuildCommand,
  /&&\s+vite build/,
  "release build must not rely on a globally installed Vite binary",
);
assert.match(linux.build.beforeBundleCommand, /require-wrapper\.js bundle/);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/asr/pinvou3-asr-shim.py"],
  "runtime/asr/pinvou3-asr-shim.py",
);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/asr/LICENSE-SenseVoice.cpp"],
  "runtime/asr/LICENSE-SenseVoice.cpp",
);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/asr/"],
  undefined,
  "the shared Linux overlay must not package the whole asr/ directory",
);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/knowledge-host/"],
  "runtime/knowledge-host",
);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/codex-bridge/"],
  "runtime/codex-bridge",
);
assert.equal(
  linux.bundle.resources["resources/platforms/linux/chrome-devtools-mcp/"],
  undefined,
  "Linux BrowserCore must not package the Windows-only chrome-devtools-mcp backend",
);
assert.ok(
  linux.bundle.linux.deb.depends.includes("webkit2gtk-driver"),
  "Linux BrowserCore packages must install the WebKitGTK WebDriver backend",
);
// Computer Use links all three of these unconditionally on Linux, as
// DT_NEEDED entries resolved at process start — not dlopen — but they arrive
// by different routes, which matters if anyone ever tries to drop one:
//   - libpipewire-0.3: `pipewire-sys` declares `links = "pipewire-0.3"` and
//     resolves through pkg-config. Its .pc emits only `-lpipewire-0.3`.
//   - libEGL: `xcap` → `libwayshot-xcap` → `khronos-egl`, whose build script
//     pkg-config-probes `egl` and emits `-lEGL`.
//   - libgbm: `gbm-sys` declares no `links` and its build script emits no
//     link flag, but `gbm-sys-0.4.0/src/lib.rs` carries
//     `#[link(name = "gbm")]`, which rustc honors unconditionally — so the
//     edge is provable from crate source, just not from manifest metadata;
//     `libgbm1` is additionally a hard dependency of libwebkit2gtk-4.1-0,
//     making the entry belt-and-braces. Re-check with `readelf -d` on the
//     shipped binary before ever removing it.
// Tauri's deb bundler writes `Depends:` verbatim and never runs
// dpkg-shlibdeps, so a missing entry installs cleanly and then fails to start
// with a dynamic-linker error on any system that lacks the library.
for (const library of ["libpipewire-0.3-0", "libgbm1", "libegl1"]) {
  assert.ok(
    linux.bundle.linux.deb.depends.includes(library),
    `Linux packages must depend on ${library}: the binary links it at load time`,
  );
}
// The list is pinned exactly, not just by membership: the bundler writes
// `Depends:` verbatim, so an EXTRA entry is as much a shipped fact as a
// missing one, and a silent addition deserves the same friction as a
// removal. Update this list deliberately when the linkage genuinely changes.
assert.deepEqual(linux.bundle.linux.deb.depends, [
  "libwebkit2gtk-4.1-0 (>= 2.40)",
  "webkit2gtk-driver",
  "libpipewire-0.3-0",
  "libgbm1",
  "libegl1",
]);
const linuxManifest = buildResourceManifest(linux, { platform: "linux" });
assert.ok(linuxManifest.resourceFileCount > 0);
assert.ok(linuxManifest.files.some((file) => file.destination.startsWith("runtime/asr/")));
assert.ok(
  linuxManifest.files.some((file) => file.destination.startsWith("runtime/codex-bridge/")),
);
assert.ok(
  !linuxManifest.files.some((file) => file.destination.startsWith("runtime/chrome-devtools-mcp/")),
  "Linux resource manifest must exclude chrome-devtools-mcp",
);

assert.match(
  platformArchitectureConfigPath("linux", "x64").replaceAll("\\", "/"),
  /platforms\/linux\/x86_64\/tauri\.conf\.json$/u,
);
assert.match(
  platformArchitectureConfigPath("linux", "arm64").replaceAll("\\", "/"),
  /platforms\/linux\/aarch64\/tauri\.conf\.json$/u,
);
assert.match(
  platformArchitectureConfigPath("linux", "loong64").replaceAll("\\", "/"),
  /platforms\/linux\/loongarch64\/tauri\.conf\.json$/u,
);

const linuxDev = composeEffectiveConfig([linuxStartupOverlay]).effectiveConfig;
assert.equal(linuxDev.app.windows[0].visible, false);
assert.match(linuxDev.app.windows[0].url, /[?&]startupWindow=hidden(?:&|$)/);
const baseMainWindow = composeEffectiveConfig([]).effectiveConfig.app.windows[0];
for (const [label, config] of [["packaging", linux], ["dev", linuxDev]]) {
  const mainWindow = { ...config.app.windows[0], visible: undefined };
  mainWindow.url = mainWindow.url.replace("&startupWindow=hidden", "");
  assert.deepEqual(
    mainWindow,
    { ...baseMainWindow, visible: undefined },
    `Linux ${label} must only override the main-window cold-start controls`,
  );
}

const generatedFromChangedBase = linuxStartupWindowConfig({
  readFile: () => JSON.stringify({
    app: { windows: [{ label: "main", url: "index.html", width: 1234 }] },
  }),
});
assert.equal(generatedFromChangedBase.app.windows[0].width, 1234);
assert.equal(generatedFromChangedBase.app.windows[0].visible, false);
assert.equal(
  generatedFromChangedBase.app.windows[0].url,
  "index.html?startupWindow=hidden",
  "Linux startup overlay must derive window properties from the base config",
);

const macos = composeEffectiveConfig([platformConfigPath("darwin")]).effectiveConfig;
assert.deepEqual(macos.bundle.targets, ["app", "dmg"]);
assert.equal(
  macos.bundle.resources["resources/platforms/macos/codex-bridge/"],
  "runtime/codex-bridge",
);
assert.equal(
  macos.bundle.resources["resources/platforms/macos/infoplist/"],
  "./",
  "macOS must bundle localized privacy purpose strings",
);
assert.equal(
  macos.bundle.resources["resources/platforms/macos/aarch64/asr/"],
  undefined,
  "macOS system Speech must not bundle the legacy SenseVoice runtime",
);
assert.equal(
  macos.bundle.resources["resources/platforms/macos/chrome-devtools-mcp/"],
  undefined,
  "macOS BrowserCore packages must not carry chrome-devtools-mcp",
);
const macosManifest = buildResourceManifest(macos, { platform: "darwin" });
assert.ok(
  macosManifest.files.some((file) => file.destination.startsWith("runtime/codex-bridge/")),
  "macOS resource manifest must contain the Codex ACP Bridge runtime",
);
for (const locale of ["en", "zh-Hans", "ja"]) {
  assert.ok(
    macosManifest.files.some(
      (file) => file.destination === `${locale}.lproj/InfoPlist.strings`,
    ),
    `macOS resource manifest must contain ${locale} privacy purpose strings`,
  );
}
assert.ok(
  !macosManifest.files.some((file) => file.destination.startsWith("runtime/asr/")),
  "macOS resource manifest must not contain a legacy ASR runtime",
);
assert.ok(
  !macosManifest.files.some((file) => file.destination.startsWith("runtime/chrome-devtools-mcp/")),
  "macOS resource manifest must exclude chrome-devtools-mcp",
);

const windows = composeEffectiveConfig([platformConfigPath("win32")]).effectiveConfig;
assert.equal(
  windows.bundle.resources["resources/platforms/windows/chrome-devtools-mcp/"],
  "runtime/chrome-devtools-mcp",
  "Windows must package the adapter used by the app-owned WebView2 CDP endpoint",
);
const windowsManifest = buildResourceManifest(windows, { platform: "win32" });
assert.ok(
  windowsManifest.files.some((file) => file.destination.startsWith("runtime/chrome-devtools-mcp/")),
  "Windows resource manifest must contain chrome-devtools-mcp",
);

const runtimeBundleExtraction = fs.readFileSync(
  path.join(
    __dirname,
    "..",
    "src-tauri",
    "src",
    "features",
    "runtime_bundle",
    "platform",
    "extraction.rs",
  ),
  "utf8",
);
assert.match(
  runtimeBundleExtraction,
  /#\[cfg\(any\(target_os = "linux", target_os = "macos"\)\)\][\s\S]*?fn browser_mcp_entry_for_session[\s\S]*?@pinvou\/browser-core/,
  "Linux and macOS must register the unified Pinvou BrowserCore wrapper",
);
assert.match(
  runtimeBundleExtraction,
  /#\[cfg\(target_os = "linux"\)\]\s*find_webkit_webdriver\(\)\?;/,
  "Linux BrowserCore must keep its WebKitWebDriver runtime gate",
);
assert.match(
  runtimeBundleExtraction,
  /#\[cfg\(target_os = "windows"\)\]\s*fn browser_mcp_entry_for_session[\s\S]*?PINVOU3_CDMCP_BIN/,
  "the chrome-devtools-mcp environment override must remain inside the Windows-only path",
);

// macOS 主窗口走系统原生红绿灯顶栏(titleBarStyle=Overlay),前端据此隐藏自绘三键。
// --config overlay 按 JSON Merge Patch 合并,windows 数组整体替换,因此 overlay 必须
// 携带完整窗口定义。按基础数组动态生成期望值,确保新增窗口或新增字段也会触发
// 防漂移失败,而不是依赖容易漏项的固定字段清单。
const baseWindows = JSON.parse(fs.readFileSync(BASE_CONFIG_PATH, "utf8")).app.windows;
const expectedMacosWindows = baseWindows.map((window) => (
  window.label === "main"
    ? {
        ...window,
        decorations: true,
        titleBarStyle: "Overlay",
        hiddenTitle: true,
        trafficLightPosition: { x: 12, y: 20 },
      }
    : window
));
assert.deepEqual(
  macos.app.windows,
  expectedMacosWindows,
  "macOS overlay 必须完整同步基础窗口数组,且只覆盖主窗口的原生顶栏字段",
);

const nullRemoval = mergeConfig(
  { bundle: { resources: { common: "common-target", runtime: "runtime-target" } } },
  { bundle: { resources: { runtime: null, staged: "" } } },
);
assert.deepEqual(nullRemoval.bundle.resources, { common: "common-target", staged: "" });

// The private runtime stays optional in Linux/default CI. When it has been
// staged by a Windows build, validate the exact generated overlay as well.
// Without a staged runtime (Linux/macOS CI, local dev), run the SAME manifest
// assertions against a synthetic staged-style overlay plus temporary source
// directories under gitignored `src-tauri/target/windows-runtime/` so the
// prefix/manifest leg executes cross-platform instead of self-skipping.
// `--require-staged-runtime` (direct node invocation, matching
// windows_runtime_installer_integration.test.js) fails loudly instead of
// falling back when a CI leg expected real staged runtime output.
const WINDOWS_RUNTIME_MANIFEST_PREFIXES = [
  "runtime/7zip/",
  "runtime/asr/",
  "runtime/node/",
  "runtime/onnxruntime/",
  "runtime/pandoc/",
  "runtime/poppler/",
  "runtime/python/",
  "runtime/tesseract/",
];
const assertWindowsRuntimeManifestPrefixes = (windowsConfig) => {
  const windowsManifest = buildResourceManifest(windowsConfig, { platform: "win32" });
  const destinations = windowsManifest.files.map((file) => file.destination);
  for (const requiredPrefix of WINDOWS_RUNTIME_MANIFEST_PREFIXES) {
    assert.ok(
      destinations.some((destination) => destination.startsWith(requiredPrefix)),
      `staged Windows resource manifest must contain ${requiredPrefix}`,
    );
  }
};
const generatedRuntimeConfig = path.join(
  APP_ROOT,
  "src-tauri",
  "target",
  "windows-runtime",
  "tauri.generated.conf.json",
);
const requireStagedRuntime = process.argv.includes("--require-staged-runtime");
if (fs.existsSync(generatedRuntimeConfig)) {
  const windows = composeEffectiveConfig([
    platformConfigPath("win32"),
    generatedRuntimeConfig,
  ]).effectiveConfig;
  assertWindowsRuntimeManifestPrefixes(windows);
} else if (requireStagedRuntime) {
  throw new Error(
    `--require-staged-runtime was passed but no staged Windows runtime config exists at `
      + `${generatedRuntimeConfig}; run \`npm run runtime:windows:stage\` before this test`,
  );
} else {
  const probeStageRoot = path.join(
    APP_ROOT,
    "src-tauri",
    "target",
    "windows-runtime",
    `contract-probe-${process.pid}`,
  );
  const syntheticConfigDir = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-win-rt-overlay-"));
  try {
    const syntheticResources = {};
    for (const prefix of WINDOWS_RUNTIME_MANIFEST_PREFIXES) {
      const stageName = prefix.replace(/^runtime\//u, "").replace(/\/$/u, "");
      const sourceRel = `target/windows-runtime/contract-probe-${process.pid}/${stageName}/`;
      const sourceAbs = path.join(APP_ROOT, "src-tauri", sourceRel);
      fs.mkdirSync(sourceAbs, { recursive: true });
      fs.writeFileSync(path.join(sourceAbs, "probe.bin"), `probe ${stageName}`);
      syntheticResources[sourceRel] = prefix;
    }
    const syntheticConfigPath = path.join(syntheticConfigDir, "tauri.generated.conf.json");
    fs.writeFileSync(
      syntheticConfigPath,
      JSON.stringify({ bundle: { resources: syntheticResources } }),
    );
    const windows = composeEffectiveConfig([
      platformConfigPath("win32"),
      syntheticConfigPath,
    ]).effectiveConfig;
    assertWindowsRuntimeManifestPrefixes(windows);
  } finally {
    fs.rmSync(probeStageRoot, { recursive: true, force: true });
    fs.rmSync(syntheticConfigDir, { recursive: true, force: true });
    // Remove the probe's parent directories only if empty (rmdirSync never
    // touches real staged runtime files that may live alongside it).
    for (const dir of [path.dirname(probeStageRoot), path.dirname(path.dirname(probeStageRoot))]) {
      try {
        fs.rmdirSync(dir);
      } catch {
        // Non-empty or already removed: leave existing target/ contents alone.
      }
    }
  }
}

// ---- NSIS validated-staging gate: the skip path must be verified, not trusted ----
//
// The gate skips stage-runtime.ps1 and drops the runtime resource overlay, so
// its precondition is "the staging on disk is valid". npm script ordering
// cannot prove that to build.js, so the detector re-checks the staging and
// refuses instead of falling back to the legacy double-staging path.

const NSIS_STAGING_ROOT = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-nsis-stage-"));
try {
  const NSIS_TAURI_ROOT = path.join(NSIS_STAGING_ROOT, "src-tauri");
  const NSIS_STAGING_SPEC =
    "src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json";
  const NSIS_HOOKS_REFERENCE = "target/release/nsis-stage/installer-hooks.nsh";

  /**
   * Materialize a complete NSIS staging tree under `NSIS_TAURI_ROOT`.
   * @param {object} [overrides] Fields to change from the valid baseline.
   * @returns {void}
   */
  function writeNsisStaging(overrides = {}) {
    const stagingRoot = path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage");
    const resourcesRoot = path.join(stagingRoot, "resources");
    fs.rmSync(path.join(NSIS_TAURI_ROOT, "target"), { recursive: true, force: true });
    const files = overrides.files ?? ["runtime/node/node.exe", "runtime/node/npm-cli.js"];
    fs.mkdirSync(path.join(resourcesRoot, "runtime", "node"), { recursive: true });
    for (const file of files) {
      const target = path.join(resourcesRoot, ...file.split("/"));
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, "staged");
    }
    fs.mkdirSync(path.join(NSIS_TAURI_ROOT, "target", "release"), { recursive: true });
    fs.writeFileSync(path.join(NSIS_TAURI_ROOT, "target", "release", "pinvou3-tauri.exe"), "exe");
    const baseHooksPath = path.join(
      NSIS_TAURI_ROOT, "packaging", "windows", "nsis", "installer-hooks.nsh",
    );
    fs.mkdirSync(path.dirname(baseHooksPath), { recursive: true });
    fs.copyFileSync(
      path.join(APP_ROOT, "src-tauri", "packaging", "windows", "nsis", "installer-hooks.nsh"),
      baseHooksPath,
    );
    fs.mkdirSync(path.join(stagingRoot), { recursive: true });

    const stagedFiles = [];
    const stagedDirectories = [];
    let stagedBytes = 0;
    const walkStaged = (dir, prefix) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
        if (entry.isDirectory()) {
          stagedDirectories.push(relative);
          walkStaged(path.join(dir, entry.name), relative);
        } else {
          stagedFiles.push(relative);
          stagedBytes += fs.statSync(path.join(dir, entry.name)).size;
        }
      }
    };
    walkStaged(resourcesRoot, "");

    const psSort = (left, right) => (left < right ? -1 : left > right ? 1 : 0);
    const quoteNsisLiteral = (value) => value.replaceAll("$", () => "$$").replaceAll('"', () => '$\\"');
    const hookLines = [
      "; Generated by stage-resources.ps1. Do not edit.",
      `!define PINVOU_STAGED_RESOURCES_SIZE_KIB ${Math.ceil(stagedBytes / 1024)}`,
      "",
      "!macro PINVOU_INSTALL_STAGED_RESOURCES",
      '  SetOutPath "$INSTDIR"',
      `  File /a /r "${quoteNsisLiteral(path.join(path.resolve(resourcesRoot), "*.*"))}"`,
      "!macroend",
      "",
      "!macro PINVOU_UNINSTALL_STAGED_RESOURCES",
    ];
    for (const file of [...stagedFiles].sort(psSort)) {
      hookLines.push(`  Delete /REBOOTOK "$INSTDIR\\${quoteNsisLiteral(file.split("/").join("\\"))}"`);
    }
    const dirsByStageOrder = [...stagedDirectories].sort(
      (left, right) => (right.split("/").length - left.split("/").length) || psSort(left, right),
    );
    for (const directory of dirsByStageOrder) {
      hookLines.push(`  RMDir /REBOOTOK "$INSTDIR\\${quoteNsisLiteral(directory.split("/").join("\\"))}"`);
    }
    hookLines.push("!macroend", "");
    const baseHooks = fs.readFileSync(baseHooksPath, "utf8").replace(/^\uFEFF+/u, "").trimEnd();
    fs.writeFileSync(
      path.join(stagingRoot, "installer-hooks.nsh"),
      Buffer.from(`${hookLines.join("\r\n")}\r\n${baseHooks}\r\n`, "utf8"),
    );

    const vcRedist = path.join(
      NSIS_TAURI_ROOT,
      "target",
      "windows-runtime",
      "nsis",
      "vc_redist",
      "VC_redist.x64.exe",
    );
    fs.mkdirSync(path.dirname(vcRedist), { recursive: true });
    fs.writeFileSync(vcRedist, "vc");
    const source = overrides.source ?? "target/windows-runtime/node/";
    fs.writeFileSync(
      path.join(NSIS_TAURI_ROOT, "tauri.conf.json"),
      JSON.stringify({ bundle: { resources: {} } }),
    );
    fs.writeFileSync(
      path.join(NSIS_TAURI_ROOT, "target", "windows-runtime", "tauri.generated.conf.json"),
      JSON.stringify({ bundle: { resources: { [source]: "runtime/node" } } }),
    );
    fs.writeFileSync(
      path.join(stagingRoot, "manifest.json"),
      JSON.stringify({
        schemaVersion: overrides.schemaVersion ?? 3,
        mainBinary: "target/release/pinvou3-tauri.exe",
        installerHooks: overrides.manifestHooks ?? NSIS_HOOKS_REFERENCE,
        resourceFileCount: stagedFiles.length,
        resourceBytes: stagedBytes,
        files,
        mappings: [{ source, destination: "runtime/node", files: overrides.mappingFiles ?? files }],
      }),
    );
    fs.writeFileSync(
      path.join(stagingRoot, "tauri.nsis-stage.conf.json"),
      JSON.stringify({
        bundle: {
          resources: overrides.resources ?? { [source]: null },
          windows: { nsis: { installerHooks: overrides.configHooks ?? NSIS_HOOKS_REFERENCE } },
        },
      }),
    );
  }

  const stagingArgv = ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC];

  writeNsisStaging();
  assert.equal(
    usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
    true,
    "a complete, consistent staging must take the validated-staging skip path",
  );
  assert.doesNotThrow(() => assertValidatedNsisStaging({ tauriRoot: NSIS_TAURI_ROOT }));

  const stagingMutations = [
    ["the staging manifest is missing", () => fs.rmSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "manifest.json"),
    )],
    // Round 10: the required-path checklist has one row per file — deleting
    // the release executable or the installer hooks file used to escape the
    // mutation matrix (nothing else stats those two), so a refactor that
    // dropped a required-path entry shipped the skip path with the file gone.
    ["the release executable is missing", () => fs.rmSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "pinvou3-tauri.exe"),
    )],
    ["the installer hooks file is missing", () => fs.rmSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "installer-hooks.nsh"),
    )],
    // Round 10: the parse-refusal branches were never executed (the deletion
    // rows above hit the presence check first) — a refactor of the JSON catch
    // legs to a silent fallback would have stayed green.
    ["the staging manifest is corrupt JSON", () => fs.writeFileSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "manifest.json"),
      "{not json",
    )],
    ["the staging config is corrupt JSON", () => fs.writeFileSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "tauri.nsis-stage.conf.json"),
      "{not json",
    )],
    // Round 10: the config's resource-key set must exactly match the manifest's
    // mapping sources — the overrides knob existed but no row ever varied it,
    // so the declaredSources≠mappedSources refusal leg never executed.
    ["the staging config nulls a source the manifest never mapped", () => writeNsisStaging({
      resources: { "other/": null },
    })],
    ["the staged file set no longer matches the manifest", () => fs.writeFileSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "extra.dll"),
      "staged",
    )],
    ["the VC++ redistributable is missing", () => fs.rmSync(
      path.join(NSIS_TAURI_ROOT, "target", "windows-runtime", "nsis", "vc_redist", "VC_redist.x64.exe"),
    )],
    ["the staging config re-adds a resource mapping", () => writeNsisStaging({
      resources: { "target/windows-runtime/node/": "runtime/node" },
    })],
    ["the staging manifest schema is outdated", () => writeNsisStaging({ schemaVersion: 2 })],
    ["the installer hooks reference drifted", () => writeNsisStaging({ configHooks: "target/release/other.nsh" })],
    // Round 9: the manifest-side hooks reference is a separate leg from the
    // config-side one above — removing only the manifest check (a `false`
    // mutant at the `manifest.installerHooks` comparison) used to pass the
    // whole suite silently.
    ["the staging manifest's installer hooks reference drifted", () => writeNsisStaging({
      manifestHooks: "target/release/other.nsh",
    })],
    // Round 9: the manifest's mapping inventory must exactly cover its file
    // list — removing only that internal-consistency comparison (a mutant at
    // the sameStringList(expectedFiles, mappedFiles) call) used to pass, and
    // no other leg reads the mappings.
    ["the staging manifest's mappings do not cover the staged file set", () => writeNsisStaging({
      mappingFiles: ["runtime/node/node.exe"],
    })],
    ["the staging config carries keys outside the ps1 shape", () => {
      const configPath = path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "tauri.nsis-stage.conf.json");
      const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
      config.bundle.targets = ["nsis", "msi"];
      fs.writeFileSync(configPath, JSON.stringify(config));
    }],
    // The symlink mutation needs filesystem privilege; a host without it
    // cannot stage the fixture, so the leg skips loudly below (the probe runs
    // before the loop) instead of running its refusal assertion against the
    // (valid) unmutated tree and false-failing — the same posture as the
    // alias fixtures further down.
    ["the staged tree carries a symlink", () => fs.symlinkSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "node.exe"),
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "link.dll"),
    ), { needsSymlinkPrivilege: true }],
    // Round 10: the six required-path presence checks must follow no symlinks
    // — a symlinked hooks file passed the presence probe (stat follows) while
    // the reads below it went outside the staging tree. lstat fails both the
    // isFile/isDirectory probes for a link, so the refusal fires.
    ["a required staging path is a symlink", () => {
      const hooksPath = path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "installer-hooks.nsh");
      fs.rmSync(hooksPath);
      fs.symlinkSync(path.join(NSIS_TAURI_ROOT, "outside-hooks.nsh"), hooksPath, "file");
      fs.writeFileSync(path.join(NSIS_TAURI_ROOT, "outside-hooks.nsh"), "; outside");
    }, { needsSymlinkPrivilege: true }],
  ];
  // Privilege probe for the symlink mutation leg.
  let symlinkPrivilege = true;
  try {
    const probePath = path.join(NSIS_STAGING_ROOT, "symlink-privilege-probe");
    fs.symlinkSync("probe-target", probePath, "file");
    fs.rmSync(probePath);
  } catch {
    symlinkPrivilege = false;
    console.log("    # skipped: symlink privilege unavailable; the staged-symlink mutation leg cannot run");
  }
  for (const [label, mutate, { needsSymlinkPrivilege = false } = {}] of stagingMutations) {
    if (needsSymlinkPrivilege && !symlinkPrivilege) continue;
    writeNsisStaging();
    mutate();
    assert.throws(
      () => usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
      /Refusing to skip Windows runtime staging/u,
      `the gate must refuse when ${label}`,
    );
  }

  // Round 9: the suffix match is case-insensitive by contract (the JSDoc
  // states it; win32 filenames are case-preserving), so an UPPER-case decoy
  // spelling must still ENGAGE the gate — and then be refused by the identity
  // loop, because the CLI would open that different file. Dropping the
  // toLowerCase used to pass the whole suite silently, letting an upper-case
  // decoy ride the legacy path.
  // A case-variant sibling coexists on case-sensitive volumes and clobbers the
  // first file on case-insensitive ones (APFS default). When the decoy IS the
  // staged file there is no separate identity to compare, so the gate refuses
  // on the (empty) bundle content instead — the pin still proves the
  // case-insensitive suffix spelling ENGAGES the gate on every filesystem.
  const caseProbeDir = fs.mkdtempSync(path.join(os.tmpdir(), "nsis-stage-case-probe-"));
  fs.writeFileSync(path.join(caseProbeDir, "probe"), "lower");
  fs.writeFileSync(path.join(caseProbeDir, "PROBE"), "upper");
  const caseInsensitive = fs.readFileSync(path.join(caseProbeDir, "probe"), "utf8") === "upper";
  fs.rmSync(caseProbeDir, { recursive: true, force: true });

  writeNsisStaging();
  const upperDecoyPath = path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "TAURI.NSIS-STAGE.CONF.JSON");
  fs.writeFileSync(upperDecoyPath, JSON.stringify({ bundle: {} }));
  assert.throws(
    () => usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", upperDecoyPath],
      { tauriRoot: NSIS_TAURI_ROOT },
    ),
    caseInsensitive ? /Refusing to skip Windows runtime staging/u : /is not the\s+NSIS staging config/u,
    "an upper-case suffix decoy must engage the gate and be refused",
  );
  // On case-insensitive volumes the decoy overwrote the staged config's
  // content, so restage before the canonical leg (a no-op rewrite elsewhere).
  writeNsisStaging();
  assert.equal(
    usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
    true,
    "the canonical staging must still pass after the decoy probes",
  );

  // The walk's own refusal messages are part of the pipeline's contract: the
  // symlink refusal is the only symlink refusal in the staging pipeline, and
  // round 8 added the non-regular refusal (a name-consistent FIFO used to
  // pass the any-non-directory-is-a-file push; makensis ships the tree with
  // `File /a /r` and would block forever reading a writer-less FIFO). Pin
  // both by message, not just by the generic refusal prefix. The FIFO leg
  // needs an EFFECTIVE mkfifo — Git-for-Windows ships one whose FIFO is not
  // Node-visible, so the probe requires `lstat().isFIFO()` (the pet suite's
  // effectivity precedent) and skips loudly without one.
  let fifoEffective;
  {
    const { spawnSync } = require("node:child_process");
    const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-fifo-probe-"));
    const probePath = path.join(probeDir, "probe");
    const probe = spawnSync("mkfifo", [probePath], { timeout: 10_000 });
    try {
      fifoEffective = probe.status === 0 && fs.lstatSync(probePath).isFIFO();
    } catch {
      fifoEffective = false;
    }
    fs.rmSync(probeDir, { recursive: true, force: true });
    if (!fifoEffective) {
      console.log("    # skipped: no effective mkfifo; the staged-FIFO message leg cannot run");
    }
  }
  if (symlinkPrivilege) {
    writeNsisStaging();
    fs.symlinkSync(
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "node.exe"),
      path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "link.dll"),
    );
    assert.throws(
      () => usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
      /unexpected symlink in the staged tree/u,
      "the walk's symlink refusal must carry its own message",
    );
  }
  if (fifoEffective) {
    writeNsisStaging();
    const { spawnSync } = require("node:child_process");
    const fifoPath = path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "resources", "runtime", "node", "pipe.fifo");
    const made = spawnSync("mkfifo", [fifoPath], { timeout: 10_000 });
    if (made.status === 0 && fs.lstatSync(fifoPath).isFIFO()) {
      assert.throws(
        () => usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
        /unexpected non-regular staged entry/u,
        "the walk must refuse a name-consistent FIFO with its own message",
      );
    } else {
      console.log("    # skipped: mkfifo ineffective in the staging tree; the FIFO message leg cannot run");
    }
  }

  // An empty staged inventory can never be a real runtime staging, and the
  // set-equality checks alone would accept one: the manifest floor must fire
  // before the skip path is granted.
  writeNsisStaging({ files: [], mappingFiles: [] });
  assert.throws(
    () => usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
    /lists no staged files/u,
    "the gate must refuse an empty staging manifest inventory",
  );

  // A staging config that is not the canonical one must never reach the skip
  // path, even though its name ends with the same suffix.
  writeNsisStaging();
  const decoyRoot = path.join(NSIS_STAGING_ROOT, "decoy", "src-tauri");
  fs.mkdirSync(path.join(decoyRoot, "target", "release", "nsis-stage"), { recursive: true });
  fs.writeFileSync(
    path.join(decoyRoot, "target", "release", "nsis-stage", "tauri.nsis-stage.conf.json"),
    "{}",
  );
  assert.throws(
    () => usesValidatedNsisStaging(
      ["bundle", "--config", `${path.relative(path.dirname(NSIS_TAURI_ROOT), decoyRoot)}/target/release/nsis-stage/tauri.nsis-stage.conf.json`],
      { tauriRoot: NSIS_TAURI_ROOT },
    ),
    /is not the NSIS staging config/u,
    "only the canonical staging config may take the skip path",
  );

  // Round-8 P2 (probed end to end): the gate identity-checks only the
  // staging-matching specs, but the CLI merges EVERY --config in argv order
  // (last wins). A second, non-matching config next to the staging config —
  // e.g. an inline JSON nulling installerHooks, which is schema-valid after
  // the merge — used to engage the skip path while the merge deleted the
  // hooks key: makensis ran hookless and the staged resources were never
  // embedded, at exit 0. All three rows are RED against the pre-round-8
  // gate, which returned true for the first shape. Duplicate spellings OF
  // the staging config itself are idempotent under the null-deletes merge
  // and stay allowed (the fourth row pins that boundary).
  writeNsisStaging();
  assert.throws(
    () => usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC,
       "--config", '{"bundle":{"windows":{"nsis":{"installerHooks":null}}}}'],
      { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
    ),
    /merge AFTER the NSIS staging config/u,
    "a second inline config next to the staging config must refuse (merge neutralization)",
  );
  assert.throws(
    () => usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC, "--config", "other.conf.json"],
      { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
    ),
    /merge AFTER the NSIS staging config/u,
    "a second file config next to the staging config must refuse too",
  );
  // Position boundary: a non-matching spec merging BEFORE the staging config
  // cannot neutralize it (every key the staging config sets wins the
  // last-wins merge), and the wrapper's own platform config legitimately
  // merges before it on the real `bundle:nsis` flow — the refusal is
  // position-aware by design and this row pins that boundary.
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", "other.conf.json", "--config", NSIS_STAGING_SPEC],
      { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
    ),
    true,
    "a foreign config merging BEFORE the staging config cannot neutralize it and stays allowed",
  );
  assert.equal(
    usesValidatedNsisStaging(
      ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC, "--config", NSIS_STAGING_SPEC],
      { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
    ),
    true,
    "duplicate spellings of the staging config itself stay allowed (idempotent merge)",
  );

  // Round-8: a hard link to the canonical config is path-invisible to
  // realpath (the alias resolves to itself, not to the canonical path), so it
  // used to ride the legacy path while the CLI opened the SAME inode — the
  // legacy verdict re-injects the runtime overlay ahead of the staging
  // nulls, the silent runtime-less direction. The inode comparison
  // (nonzero inodes, equal device ids) closes it; rows are RED against the
  // realpath-only identity. Hard links need no privilege on the CI
  // filesystems; a host without link support skips the block loudly.
  {
    writeNsisStaging();
    let hardLinked = true;
    try {
      fs.linkSync(
        path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "tauri.nsis-stage.conf.json"),
        path.join(NSIS_STAGING_ROOT, "hardlink-conf.json"),
      );
    } catch {
      hardLinked = false;
      console.log("    # skipped: hard links unavailable for the hardlink fixture");
    }
    if (hardLinked) {
      assert.equal(
        usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "-c", "hardlink-conf.json"],
          { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
        ),
        true,
        "a hard link to the canonical staging config must engage the gate (inode identity)",
      );
      assert.throws(
        () => usesValidatedNsisStaging(["build", "-c", "hardlink-conf.json"], { tauriRoot: NSIS_TAURI_ROOT }),
        /serves only the `tauri bundle` flow/u,
        "the hard-link alias must refuse on the build door like every identity match",
      );
    }
  }

  // Alias spellings the lexical resolver cannot normalize: `path.resolve` is
  // purely lexical, so a symlinked parent segment (`alias → src-tauri`,
  // spelled `-c alias/target/release/nsis-stage/…`) leaves the text
  // non-end-anchored while the CLI's file reads still open the REAL staging
  // config — probed end-to-end round-5, where the gate silently returned
  // false and the legacy path degraded the staging. The matcher must compare
  // realpaths for EVERY existing spec — identity, not name: round-6 found
  // the realpath pass pre-gated on exact basename resemblance, which let a
  // differently-named symlink (and a Win32 8.3 filename alias) silently ride
  // the legacy path. A copy at another path keeps riding the legacy path by
  // design (the gate's contract is the staged file's identity — recorded
  // follow-up), and the realpath seam needs no symlink privilege beyond this
  // fixture, so hosts without it skip the block loudly.
  {
    const aliasSpec = "alias/target/release/nsis-stage/tauri.nsis-stage.conf.json";
    let linked = true;
    try {
      fs.symlinkSync(NSIS_TAURI_ROOT, path.join(NSIS_STAGING_ROOT, "alias"), "dir");
    } catch {
      linked = false;
      console.log("    # skipped: symlink privilege unavailable for the alias fixture");
    }
    if (linked) {
      writeNsisStaging();
      assert.equal(
        usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "-c", aliasSpec],
          { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
        ),
        true,
        "a staging config reached through a symlinked parent segment must engage the gate",
      );
      assert.throws(
        () => usesValidatedNsisStaging(["build", "-c", aliasSpec], { tauriRoot: NSIS_TAURI_ROOT }),
        /serves only the `tauri bundle` flow/u,
        "an alias spelling must refuse on the build door like the canonical spelling",
      );
      assert.equal(
        usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "-dc", aliasSpec],
          { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
        ),
        true,
        "the alias spelling must also engage through a combined-short -dc group",
      );
      // Round-6 MAJOR pin: the identity pass must not be pre-gated on the
      // basename. A DIFFERENTLY-NAMED symlink to the canonical config used to
      // return false before the realpath comparison ran — the CLI opened the
      // real staging config while the legacy path re-staged and shipped the
      // MSI (default targets [msi, nsis]) without the runtime. This row is
      // RED against the pre-gate matcher and green here; the Win32 8.3
      // filename-alias class (`TAURIN~1.JSON`) is the same shape and stays
      // Linux-unobservable.
      const aliasFilePath = path.join(NSIS_STAGING_ROOT, "stage.json");
      let fileLinked = true;
      try {
        fs.symlinkSync(
          path.join(NSIS_TAURI_ROOT, "target", "release", "nsis-stage", "tauri.nsis-stage.conf.json"),
          aliasFilePath,
          "file",
        );
      } catch {
        fileLinked = false;
        console.log("    # skipped: symlink privilege unavailable for the alias-file fixture");
      }
      if (fileLinked) {
        assert.equal(
          usesValidatedNsisStaging(
            ["bundle", "--bundles", "nsis", "-c", "stage.json"],
            { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
          ),
          true,
          "a differently-named symlink to the staging config must engage the gate",
        );
        assert.throws(
          () => usesValidatedNsisStaging(["build", "-c", "stage.json"], { tauriRoot: NSIS_TAURI_ROOT }),
          /serves only the `tauri bundle` flow/u,
          "the differently-named symlink must refuse on the build door too",
        );
      }
      assert.equal(
        usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "-c", "src-tauri/../src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json"],
          { tauriRoot: NSIS_TAURI_ROOT, verify: () => {} },
        ),
        true,
        "the canonical file through a lexical spelling must still engage (control)",
      );
    }
  }

  // Windows-legal case and separator variants of the staging path must still
  // trip the gate: a case-sensitive suffix test would fail open to the legacy
  // double-staging path there.
  {
    const savedPlatform = Object.getOwnPropertyDescriptor(process, "platform");
    try {
      Object.defineProperty(process, "platform", { value: "win32", configurable: true });
      assert.equal(
        usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "--config", "SRC-TAURI\\TARGET\\Release\\NSIS-Stage\\Tauri.NSIS-Stage.Conf.Json"],
          { verify: () => {} },
        ),
        true,
        "a Windows case/separator variant of the staging config must not fail open",
      );
    } finally {
      Object.defineProperty(process, "platform", savedPlatform);
    }
  }

  // Cross-platform (and case-insensitive-volume) pin for `.toLowerCase()` in
  // matchesStaging: a NON-EXISTENT spec under a different prefix directory whose
  // path only ends with the staging suffix when lowercased. Because neither the
  // spec nor the canonical file exists on disk (and the directory prefix differs
  // from canonical so `samePath` is false even on case-insensitive win32), the
  // identity legs cannot match it: only the case-insensitive suffix test engages
  // the gate, which then refuses it at the identity check. Removing `toLowerCase()`
  // makes `usesValidatedNsisStaging` return false instead of throwing, on APFS too.
  {
    const decoyRoot = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-nsis-upper-decoy-"));
    try {
      const decoyTauriRoot = path.join(decoyRoot, "root-a", "src-tauri");
      const nonExistingUpperSpec = path.join(
        decoyRoot,
        "root-b",
        "src-tauri",
        "target",
        "release",
        "nsis-stage",
        "TAURI.NSIS-STAGE.CONF.JSON",
      );
      assert.throws(
        () => usesValidatedNsisStaging(
          ["bundle", "--bundles", "nsis", "--config", nonExistingUpperSpec],
          { tauriRoot: decoyTauriRoot, verify: () => {} },
        ),
        /is not the\s+NSIS staging config/u,
        "a non-existing UPPERCASE staging suffix path must engage the gate via case-insensitive suffix and fail identity",
      );
    } finally {
      fs.rmSync(decoyRoot, { recursive: true, force: true });
    }
  }

  // The gate identity closure must engage on Win32 alias spellings that the CLI
  // itself opens as the canonical staging file (8.3 short names, trailing dots /
  // spaces, and default `::$DATA` stream). Exercised through public
  // `usesValidatedNsisStaging` with a platform seam so the Win32 logic also runs
  // on non-Windows CI, plus natively when running on win32 (libuv realpath alone
  // is NOT required to succeed — Node 26 realpaths through `\\?\` verbatim
  // paths and throws ENOENT on trailing-dot spellings).
  {
    const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-alias-gate-"));
    try {
      const probeTauriRoot = path.join(probeDir, "tauri-app");
      const canonical = path.join(
        probeTauriRoot, "target", "release", "nsis-stage",
        "tauri.nsis-stage.conf.json",
      );
      fs.mkdirSync(path.dirname(canonical), { recursive: true });
      fs.writeFileSync(canonical, "{}");
      const differentFile = path.join(path.dirname(canonical), "tauri.nsis-stage.conf.json.copy");
      fs.writeFileSync(differentFile, "{}");
      const aliasSpellings = [
        ["trailing-dot", `${canonical}.`],
        ["trailing-space", `${canonical} `],
        ["default data stream", `${canonical}:$DATA`],
      ];
      for (const [label, spelling] of aliasSpellings) {
        assert.equal(
          usesValidatedNsisStaging(
            ["bundle", "--bundles", "nsis", "--config", spelling],
            { tauriRoot: probeTauriRoot, verify: () => {}, platform: "win32" },
          ),
          true,
          `Win32 ${label} alias must engage the staging gate identity closure`,
        );
        assert.equal(
          usesValidatedNsisStaging(
            ["bundle", "--bundles", "nsis", "--config", differentFile],
            { tauriRoot: probeTauriRoot, verify: () => {}, platform: "win32" },
          ),
          false,
          "a different non-canonical file must not engage identity",
        );
      }
      if (process.platform === "win32") {
        const nativeSpellings = [...aliasSpellings.map(([, spelling]) => spelling)];
        // Query the real NTFS short path (8.3 ext is 3 letters, stems may be hex)
        // via GetShortPathNameW rather than hardcoding "TAURIN~1.JSON". Skip ONLY
        // when the API returns the long path unchanged (no short name exists for
        // this file, i.e. 8.3 generation is disabled on the volume).
        const shortPathScript = [
          "$sig = @'",
          "using System;",
          "using System.Runtime.InteropServices;",
          "using System.Text;",
          "public static class ShortPathNative {",
          '  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]',
          "  public static extern uint GetShortPathNameW(string lpszLongPath, StringBuilder lpszShortPath, uint cchBuffer);",
          "}",
          "'@",
          "Add-Type -TypeDefinition $sig",
          "$sb = New-Object System.Text.StringBuilder 1024",
          "$n = [ShortPathNative]::GetShortPathNameW($env:PINVOU_8DOT3_PROBE, $sb, $sb.Capacity)",
          "if ($n -eq 0) { Write-Error \"GetShortPathNameW failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())\"; exit 2 }",
          "$sb.ToString()",
        ].join("\n");
        const shortProbe = require("node:child_process").spawnSync(
          "powershell.exe",
          ["-NoProfile", "-NonInteractive", "-Command", shortPathScript],
          {
            encoding: "utf8",
            timeout: 30_000,
            env: { ...process.env, PINVOU_8DOT3_PROBE: canonical },
          },
        );
        assert.equal(
          shortProbe.status,
          0,
          `GetShortPathNameW must succeed for the staging fixture: ${shortProbe.error ?? shortProbe.stderr}`,
        );
        const shortPath = shortProbe.stdout.trim();
        assert.ok(shortPath && fs.existsSync(shortPath), `queried 8.3 short path must exist: ${shortPath}`);
        if (shortPath.toLowerCase() !== canonical.toLowerCase()) {
          nativeSpellings.push(shortPath);
        } else {
          console.log("    # skipped: 8.3 short-name generation disabled on this volume (GetShortPathNameW returned the long path unchanged)");
        }
        for (const spelling of nativeSpellings) {
          assert.equal(
            usesValidatedNsisStaging(
              ["bundle", "--bundles", "nsis", "--config", spelling],
              { tauriRoot: probeTauriRoot, verify: () => {} },
            ),
            true,
            `native win32 gate must engage for alias ${spelling}`,
          );
        }
      } else {
        console.log("    # skipped: native Win32 8.3 short-path probe runs on Windows only");
      }
    } finally {
      fs.rmSync(probeDir, { recursive: true, force: true });
    }
  }

  // The validated staging serves the NSIS bundle only: the staging config's
  // resource mappings are nulled and the runtime overlay is skipped, so any
  // other resolved bundle target would package silently without the runtime.
  // The explicit flag, a combined list (comma and space spellings — `--bundles`
  // is a multi-value option upstream, so `nsis msi` is one request carrying
  // both), and the config-driven default (windowsBundleTargets resolves a
  // missing --bundles to msi+nsis) must all refuse instead of falling back to
  // the legacy double-staging path.
  writeNsisStaging();
  for (const [label, argv] of [
    ["a combined nsis+msi request",
      ["bundle", "--bundles", "nsis,msi", "--config", NSIS_STAGING_SPEC]],
    ["a space-separated nsis msi request",
      ["bundle", "--bundles", "nsis", "msi", "--config", NSIS_STAGING_SPEC]],
    ["an msi-only request",
      ["bundle", "--bundles", "msi", "--config", NSIS_STAGING_SPEC]],
    ["the default config-driven bundle targets",
      ["bundle", "--config", NSIS_STAGING_SPEC]],
  ]) {
    assert.throws(
      () => usesValidatedNsisStaging(argv, { tauriRoot: NSIS_TAURI_ROOT }),
      /serves only the nsis bundle/u,
      `the gate must refuse when the staging config meets ${label}`,
    );
  }
  // The wrapper's remaining nsis spellings (`-b=` and the clap-legal attached
  // short form) must resolve to exactly nsis and keep the skip path open.
  for (const argv of [
    ["bundle", "-b=nsis", "--config", NSIS_STAGING_SPEC],
    ["bundle", "-bnsis", "--config", NSIS_STAGING_SPEC],
  ]) {
    assert.equal(
      usesValidatedNsisStaging(argv, { tauriRoot: NSIS_TAURI_ROOT }),
      true,
      `the nsis-only spelling ${JSON.stringify(argv[1])} must keep the skip path`,
    );
  }
  // Explicit value tokens that filter to nothing (upstream rejects them at
  // arg-parse) must refuse in the parser instead of resolving to an
  // unrepresentable empty target list.
  assert.throws(
    () => windowsBundleTargets(["--bundles", ","]),
    /值不包含任何 bundle 类型/u,
    "a comma-only --bundles value must refuse instead of resolving to []",
  );
  assert.throws(
    () => windowsBundleTargets(["-b="]),
    /值不包含任何 bundle 类型/u,
    "an empty attached -b value must refuse instead of resolving to []",
  );
  // Round-6: an attached-empty GROUP value (`-db=`) must also refuse — and
  // never consume the next token as the bundles value (the CLI fails the
  // empty value and never applies what follows).
  assert.throws(
    () => windowsBundleTargets(["bundle", "-db=", "nsis"]),
    /值不包含任何 bundle 类型/u,
    "an attached-empty group bundles value must refuse without consuming the next token",
  );
  // The attached-short none spelling is wrapper-owned like its siblings: the
  // absorber reads it (it never reaches the CLI), and a real bundle type
  // continued after it is the same conflict the space and `=` forms scan for.
  assert.deepEqual(
    extractBundlesNone(["build", "-bnone"]),
    { args: ["build"], noBundle: true },
    "the attached-short -bnone spelling must be absorbed like --bundles none",
  );
  assert.deepEqual(
    extractBundlesNone(["build", "-bNone"]),
    { args: ["build", "-bNone"], noBundle: false },
    "a case-variant attached value is not the wrapper-owned request and must"
      + " reach the CLI's value validation",
  );
  assert.throws(
    () => bundlesNonePlan(["build", "-bnone", "deb"]),
    /conflicting --bundles requests/u,
    "a real bundle type continued after an absorbed -bnone must refuse",
  );
  // The conflict scan must also see the clap-legal attached-short REAL-type
  // spellings (`-bmsi`, `-bnsis,deb`): left unscanned they would sit next to
  // the injected `--no-bundle`, where the CLI silently lets --no-bundle win
  // and the requested bundles disappear at exit 0. Case variants stay behind:
  // upstream rejects them at arg-parse (loud), so they are not silent wins.
  assert.throws(
    () => bundlesNonePlan(["build", "--bundles", "none", "-bmsi"]),
    /conflicting --bundles requests/u,
    "an attached-short real type next to an absorbed none must refuse",
  );
  assert.throws(
    () => bundlesNonePlan(["build", "--bundles", "none", "-bnsis,deb"]),
    /conflicting --bundles requests/u,
    "an attached-short comma list next to an absorbed none must refuse",
  );
  assert.deepEqual(
    extractBundlesNone(["build", "--bundles", "none", "-bNone"]).args,
    ["build", "-bNone"],
    "a case-variant attached value must still pass through to the CLI's validation",
  );
  assert.equal(
    usesValidatedNsisStaging(stagingArgv, { tauriRoot: NSIS_TAURI_ROOT }),
    true,
    "the exact nsis request must still take the skip path after the target refusals",
  );

  // --validate-only must exit 0 without spawning the Tauri CLI.
  {
    const result = require("node:child_process").spawnSync(
      process.execPath,
      [path.join(__dirname, "..", "scripts", "tauri", "build.js"), "--validate-only"],
      { cwd: path.join(__dirname, ".."), encoding: "utf8" },
    );
    assert.equal(result.status, 0, `--validate-only must exit 0: ${result.stderr}`);
    assert.doesNotMatch(result.stdout, /Tauri CLI started/u);
  }
} finally {
  fs.rmSync(NSIS_STAGING_ROOT, { recursive: true, force: true });
}

console.log("tauri effective config and installer resource manifest: ok");
