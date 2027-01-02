// 交叉构建的一致性闸门，以及两个「摘资源声明」的手法。
//
// 评审指出的根因是同一个：有几步只会按**宿主**架构备料，交叉构建时它们要么产出
// 错架构的东西、要么什么都不产出，而**两种都不报错**——包静默地错，用户要到设备
// 上用到那个功能才发现。所以这里钉四件事：闸门拦得住、`main()` 真的用上了闸门和
// 跳过开关、摘得掉、别误伤。
//
//（为什么「摘」用顶替整份 overlay 而不是叠一层 null，论证在 build.js 的
// `configWithoutResources` 头注释里，唯一一份，这里不复述。）
const assert = require("node:assert/strict");
const test = require("node:test");

// ---- Windows-host seams for the main() gate pins at the bottom of this file ----
//
// main() only reaches the validated-staging gate after ensureWindowsRustToolchain(),
// which spawns powershell.exe, and the branch it selects calls into
// windows-runtime.js. Both seams are replaced before build.js is required, so
// the branch choice is observable in-process without spawning PowerShell and
// without re-staging a real Windows runtime. Every stub records its call and
// throws a sentinel: nothing after the branch may run.
const { EventEmitter } = require("node:events");
const childProcess = require("node:child_process");
const realSpawn = childProcess.spawn;
childProcess.spawn = function spawnStub(command, args, options) {
  if (String(command).toLowerCase().includes("powershell")) {
    const child = new EventEmitter();
    child.pid = 0;
    process.nextTick(() => child.emit("exit", 0, null));
    return child;
  }
  return realSpawn.call(childProcess, command, args, options);
};
const WINDOWS_RUNTIME_MODULE = require.resolve("../scripts/tauri/windows-runtime.js");
const windowsRuntimeCalls = [];
const windowsRuntimeStub = new (require("node:module").Module)(WINDOWS_RUNTIME_MODULE);
windowsRuntimeStub.filename = WINDOWS_RUNTIME_MODULE;
windowsRuntimeStub.loaded = true;
windowsRuntimeStub.exports = {
  LEGACY_WINDOWS_NODE_ROOTS: [],
  WINDOWS_RUNTIME_CONFIG_PATH: "stub",
  WINDOWS_RUNTIME_DESCRIPTOR_PATH: "stub",
  WINDOWS_ONNX_DEV_DESCRIPTOR_PATH: "stub",
  cleanupLegacyWindowsNodeStaging: () => {},
  describeWindowsRuntime: () => {
    windowsRuntimeCalls.push("describe");
    throw new Error("STUB: describeWindowsRuntime");
  },
  stageWindowsRuntime: () => {
    windowsRuntimeCalls.push("stage");
    throw new Error("STUB: stageWindowsRuntime");
  },
  stageWindowsOnnxRuntime: () => {
    windowsRuntimeCalls.push("onnx");
    throw new Error("STUB: stageWindowsOnnxRuntime");
  },
};
require.cache[WINDOWS_RUNTIME_MODULE] = windowsRuntimeStub;

const {
  architectureConfigWithoutAsr,
  assertNoPostDoubleDashCargoTarget,
  configWithoutResources,
  crossBuildViolations,
  main,
  platformConfigWithoutKnowledgeHost,
  prepareKnowledgeHost,
  prepareLinuxAsrRuntime,
  prepareTauriArgs,
  runTauri,
  targetArchitecture,
  targetTriple,
} = require("../scripts/tauri/build.js");
const { linuxAsrRuntimeOutput } = require("../scripts/tauri/linux-asr-runtime.js");

const cross = (over = {}) => ({
  platform: "linux",
  targetArch: "arm64",
  hostArch: "x64",
  skipLinuxAsr: false,
  skipKnowledgeHost: false,
  ...over,
});

test("交叉构建：两个开关都没开，两条都要报", () => {
  assert.equal(crossBuildViolations(cross()).length, 2);
});

test("交叉构建：只开 ASR 忘开 knowledge —— 正是评审指出的那个漏洞", () => {
  const v = crossBuildViolations(cross({ skipLinuxAsr: true }));
  assert.equal(v.length, 1);
  assert.ok(v[0].includes("PINVOU3_SKIP_KNOWLEDGE_HOST"), `文案要指出该设哪个开关：${v[0]}`);
});

test("交叉构建：两个都开才放行", () => {
  assert.deepEqual(crossBuildViolations(cross({ skipLinuxAsr: true, skipKnowledgeHost: true })), []);
});

// The pre-built switches are the alternative resolution of the same two
// decisions: the release pipeline pre-builds the target artifacts, the
// preparation steps accept them, and the overlay declarations stay so the
// artifacts are actually packaged.
test("a cross build with both target artifacts pre-built needs no skip switches", () => {
  assert.deepEqual(
    crossBuildViolations(cross({ prebuiltLinuxAsr: true, prebuiltKnowledgeHost: true })),
    [],
  );
});

test("each pre-built switch replaces exactly its own skip switch", () => {
  const knowledgeOnly = crossBuildViolations(cross({ prebuiltLinuxAsr: true }));
  assert.equal(knowledgeOnly.length, 1);
  assert.match(knowledgeOnly[0], /PINVOU3_SKIP_KNOWLEDGE_HOST/u);
  const asrOnly = crossBuildViolations(cross({ prebuiltKnowledgeHost: true }));
  assert.equal(asrOnly.length, 1);
  assert.match(asrOnly[0], /PINVOU3_SKIP_LINUX_ASR/u);
});

test("不是交叉构建就不该拦", () => {
  // 同架构：原生构建这两步都是对的，拦了等于把默认路径堵死。
  assert.deepEqual(crossBuildViolations(cross({ targetArch: "x64" })), []);
  // 没传 --target：调用方回落到 process.arch，也是原生构建。
  assert.deepEqual(crossBuildViolations(cross({ targetArch: null })), []);
  // 非 Linux：这两步本来就不在那条路径上。
  assert.deepEqual(crossBuildViolations(cross({ platform: "win32" })), []);
  assert.deepEqual(crossBuildViolations(cross({ platform: "darwin" })), []);
});

test("targetArchitecture 认得 CLI 应用到的全部写法", () => {
  assert.equal(targetArchitecture(["build", "--target", "aarch64-unknown-linux-gnu"]), "arm64");
  assert.equal(targetArchitecture(["build", "--target=x86_64-unknown-linux-gnu"]), "x64");
  // 短式三种（round-6）：`-t X`、`-t=X`、`-tX` 都是 clap 合法拼写且被 CLI
  // 应用（探测过）。提取层此前只读长式，`-t <三元组>` 的交叉构建会静默拿
  // 到宿主架构的 overlay 和 sidecar——正是本闸门要防的静默错包方向。
  assert.equal(targetArchitecture(["build", "-t", "aarch64-unknown-linux-gnu"]), "arm64");
  assert.equal(targetArchitecture(["build", "-t=x86_64-unknown-linux-gnu"]), "x64");
  assert.equal(targetArchitecture(["build", "-taarch64-unknown-linux-gnu"]), "arm64");
  // 组合短式三种（round-7）：`-dt X`、`-dtX`、`-dt=X` 与 `-dc`/`-db` 同族，
  // 都是 clap 合法拼写且被 CLI 应用（探测过：`build -dt <三元组> -b bogusv`
  // 死在 -b 的值校验上，说明三元组已被消费）。round-6 只补到裸短式为止，
  // `-dt <三元组>` 的提取仍然返回 null——和 `-t` 当年一模一样的静默错包。
  // 前置布尔短位 d；「另一个取值短位在前面时压制成员」的规则由
  // shortGroupValue 统一承担（下面的 `-bt` 反例）。
  assert.equal(targetArchitecture(["build", "-dt", "aarch64-unknown-linux-gnu"]), "arm64");
  assert.equal(targetArchitecture(["build", "-dtx86_64-unknown-linux-gnu"]), "x64");
  assert.equal(targetArchitecture(["build", "-dt=aarch64-unknown-linux-gnu"]), "arm64");
  // 组合短式与长式的重复同样拒绝（round-8，见下方拒绝矩阵的说明）。
  assert.throws(
    () => targetArchitecture([
      "build",
      "-dt",
      "x86_64-unknown-linux-gnu",
      "--target=aarch64-unknown-linux-gnu",
    ]),
    /--target/u,
    "重复的 --target 必须拒绝（与 CLI 判决一致）",
  );
  // `-bt`：b 是取值短位且在首位，整个 token 归 b（bundles 拿到 "t"），
  // t 的成员被压制——不能把 "t" 当三元组提取出来。
  assert.equal(targetArchitecture(["build", "-bt"]), null);
  // Post-`--` `--target` is not stored in wrapper target state: Tauri's own target stays
  // unset and still looks in `target/release/`, while storing it here would misalign
  // overlay/sidecar targets with Tauri's lookup dir. Cargo still receives post-`--`
  // `--target` (P2-2), so `prepareTauriArgs`/`main()` reject it directly (see tests below).
  assert.equal(targetArchitecture(["build", "--", "--target", "aarch64-unknown-linux-gnu"]), null);
  assert.equal(targetTriple(["build", "--", "--target", "aarch64-unknown-linux-gnu"]), null);
  // `-t` is not cargo's short target flag (`cargo build --help` lists only `--target`).
  assert.equal(targetArchitecture(["build", "--", "-t", "aarch64-unknown-linux-gnu"]), null);
  // round-8（探测修正）：`--target` 不是多值选项——pinned CLI 在 arg-parse 处
  // 直接拒绝第二次出现（"the argument '--target <TARGET>' cannot be used
  // multiple times"，与 cargo 自己的可重复 --target 不同）。原先提取层的
  // 「谁在后面谁赢」是对 CLI 判决的静默改写，这里改为拒绝，拼写组合全查。
  for (const args of [
    ["build", "--target", "x86_64-unknown-linux-gnu", "--target=aarch64-unknown-linux-gnu"],
    ["build", "--target=aarch64-unknown-linux-gnu", "--target", "x86_64-unknown-linux-gnu"],
    ["build", "-t", "x86_64-unknown-linux-gnu", "--target=aarch64-unknown-linux-gnu"],
    ["build", "--target=x86_64-unknown-linux-gnu", "-taarch64-unknown-linux-gnu"],
    ["build", "-dt", "x86_64-unknown-linux-gnu", "-t=aarch64-unknown-linux-gnu"],
  ]) {
    assert.throws(
      () => targetArchitecture(args),
      /--target/u,
      `重复的 --target 必须拒绝（与 CLI 判决一致）：${args.join(" ")}`,
    );
  }
  // 没传 --target 就是原生构建，回 null 让调用方用 process.arch，原行为不变。
  assert.equal(targetArchitecture(["build"]), null);
});

test("--target 没跟值：报「少了值」，不要把下一个 flag 当三元组", () => {
  // 原先 `--target --bundles deb` 会把 "--bundles" 当三元组，机器段解析成
  // "--bundles"，报出来的是「机器段「--bundles」不在架构映射表里」——指着一个根本
  // 不存在的架构问题，查半天才发现只是少打了个值。
  for (const args of [
    ["build", "--target"],
    ["build", "--target", "--bundles", "deb"],
    ["build", "--target="],
    // 短式的同款空值（round-6）：报错文案要点名 --target（长式名）。
    ["build", "-t"],
    ["build", "-t="],
    // 组合短式的同款空值（round-7）：`-dt=` 是显式空值，CLI 在值校验处
    // 拒绝且绝不应用下一个 token；`-dt` 没有下一个参数同理。
    ["build", "-dt"],
    ["build", "-dt="],
    // round-8：`-` 开头的 token 绝不是值（长式已探测：`build --target -d` →
    // "a value is required"），单短式与组合短式同理。
    ["build", "--target", "-d"],
    ["build", "-t", "-d"],
    ["build", "-dt", "-d"],
  ]) {
    assert.throws(
      // 解析阶段就该拒，跟宿主是什么平台/架构无关，所以这里不传 options。
      () => targetArchitecture(args),
      (error) => {
        assert.match(error.message, /--target/u, `要点名是哪个参数：${error.message}`);
        // 生产文案是英文（build.js 的 "architecture table"）：锚必须锚生产原文，
        // 译文会让这条反向断言永远为真。
        assert.ok(
          !error.message.includes("architecture table"),
          `不能把它伪装成架构不支持：${error.message}`,
        );
        return true;
      },
    );
  }
});

// 不认识的机器段原先也回 null。但闸门对 `!targetArch` 是**直接放行**的，于是
// overlay、ASR、共享知识库服务会全部回落宿主架构，产出的正是闸门要防的那种
// 「主程序是目标架构、侧车全是宿主架构」的静默错包——只是绕开了闸门这个入口。
// 所以这里改成硬失败，并把「什么时候才算确实在交叉构建」钉住，免得误伤。
const LINUX_X64 = { platform: "linux", hostArch: "x64" };

test("Linux 宿主交叉构建到不认识的机器段：硬失败，不静默回落宿主架构", () => {
  // 反例选几乎不会进词表的机器段：riscv64 是相对主流的目标，哪天真被支持，
  // 这组「不认识」反例会自己撞红，还得回头改测试。
  // loongarch64 曾是这里的典型反例，现在已是映射表里的正式架构——见下面的测试。
  for (const triple of ["armv7-unknown-linux-gnueabihf"]) {
    assert.throws(
      () => targetArchitecture(["build", `--target=${triple}`], LINUX_X64),
      (error) => {
        // 文案三件事：拒的是哪个三元组、为什么拒、怎么绕过去。
        assert.ok(error.message.includes(triple), `要点名三元组：${error.message}`);
        assert.ok(
          error.message.includes(triple.split("-")[0]),
          `要点名不认识的机器段：${error.message}`,
        );
        assert.ok(
          error.message.includes("TARGET_MACHINE_ARCHITECTURES"),
          `要给出补进映射表这条出路：${error.message}`,
        );
        return true;
      },
    );
  }
});

test("loongarch64 是映射表里的正式 Linux 目标架构", () => {
  // deepin/UOS V25 发行 loong64；LoongArch64 构建的 Node process.arch 用词与
  // dpkg 架构一致，而 Rust 三元组的机器段写作 loongarch64。Linux x64 宿主交叉
  // 构建它会被识别（上面的闸门仍要求为侧车给出解决方案），原生 loongarch64
  // 宿主也不会再落进「无从判断是否交叉」的回落分支。
  assert.equal(
    targetArchitecture(["build", "--target=loongarch64-unknown-linux-gnu"], LINUX_X64),
    "loong64",
  );
  // 短式同款（round-6）：映射表对五种写法一视同仁。
  assert.equal(
    targetArchitecture(["build", "-t", "loongarch64-unknown-linux-gnu"], LINUX_X64),
    "loong64",
  );
  // 组合短式同款（round-7）。
  assert.equal(
    targetArchitecture(["build", "-dtloongarch64-unknown-linux-gnu"], LINUX_X64),
    "loong64",
  );
  assert.equal(
    targetArchitecture(
      ["build", "--target=loongarch64-unknown-linux-gnu"],
      { platform: "linux", hostArch: "loong64" },
    ),
    "loong64",
  );
});

test("universal-apple-darwin 必须继续回落宿主架构", () => {
  // 通用二进制一次编出两种架构，本来就没有单一「目标架构」可言；把它当成不认识
  // 而拒绝，等于把 macOS 打包整条路堵死。
  assert.equal(
    targetArchitecture(
      ["build", "--target=universal-apple-darwin"],
      { platform: "darwin", hostArch: "arm64" },
    ),
    null,
  );
  // 白名单只对 darwin 宿主生效：Linux 上传这个三元组 cargo 编不出 macOS 产物，
  // 这条构建路径本来就不存在，不能给它开一条绕过未知架构硬失败的口子。
  assert.throws(
    () => targetArchitecture(
      ["build", "--target=universal-apple-darwin"],
      LINUX_X64,
    ),
    /universal/,
  );
});

test("硬失败的范围只到「确实在交叉构建」为止", () => {
  // loongarch64 已进入架构表，典型反例换成 riscv64（哪天 riscv64 也被支持，
  // 就再挑别的）。
  const unknown = ["build", "--target=riscv64-unknown-linux-gnu"];
  // 非 Linux 宿主：那几步「只按宿主架构备料」的侧车不在这条打包路径上，没有要防的错包。
  assert.equal(targetArchitecture(unknown, { platform: "win32", hostArch: "x64" }), null);
  assert.equal(targetArchitecture(unknown, { platform: "darwin", hostArch: "arm64" }), null);
  // 宿主自己的 arch 就不在表里：在 riscv64 机器上编 riscv64 是**原生**构建，
  // 我们无从判断这是不是交叉，不该越权拦。
  assert.equal(
    targetArchitecture(unknown, { platform: "linux", hostArch: "riscv64" }),
    null,
  );
  // 没传 --target 时根本不必判断机器段。
  assert.equal(targetArchitecture(["build"], LINUX_X64), null);
});

// ---- 开关的读取点 ----

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

// 读进来就把行尾归一成 LF。
//
// 这个文件的断言全靠换行符锚定结构（形如 "\n" + "async function main() {" + "\n"），
// 而 Windows 上 core.autocrlf=true 检出的是 CRLF，左花括号后面跟的是 CR+LF——正则
// 一条都匹配不上，报出来的却是「build.js 必须有 main() 编排入口」，而 main() 明明
// 就在那儿。Windows 开发者本地跑这个文件会被引去查一个不存在的问题，而 CI 在
// Linux 上全绿，所以这个坑只在本地显形、没人会在流水线上发现它。
//
// 归一放在读取这一步、而不是逐个去改正则：以后新加的断言自动受益，不用每次都记得。
const BUILD_SCRIPT_SOURCE = fs
  .readFileSync(path.join(__dirname, "..", "scripts", "tauri", "build.js"), "utf8")
  .replace(/\r\n/gu, "\n");

test("两个跳过开关由 main() 算一次再显式传下去", () => {
  // 闸门和 overlay 摘除必须用同一份结论。原先 main() 和 prepareTauriArgs 各读一次
  // env，中间还隔着若干 await——两处一旦读出两种结论，表现是「声明摘了但东西照样
  // 构建」或者反过来「东西没构建但声明还在」，后者让 bundle 报「安装包资源不存在」。
  const call = BUILD_SCRIPT_SOURCE.match(
    /const preparedArgs = prepareTauriArgs\(args, \{[\s\S]*?\n {2}\}\);/u,
  );
  assert.ok(call, "main() 必须经 prepareTauriArgs 组装 Tauri 参数");
  assert.match(call[0], /\bskipLinuxAsr,/u, "main() 必须把算好的 skipLinuxAsr 传下去");
  assert.match(call[0], /\bskipKnowledgeHost,/u, "main() 必须把算好的 skipKnowledgeHost 传下去");
  for (const name of ["PINVOU3_SKIP_LINUX_ASR", "PINVOU3_SKIP_KNOWLEDGE_HOST"]) {
    assert.equal(
      BUILD_SCRIPT_SOURCE.split(`process.env.${name}`).length - 1,
      2,
      `${name} 全文件只该有两处读取：main() 入口算一次，外加 prepareTauriArgs 给`
        + "不经 main() 的调用方兜底的默认值。多出来的读取点都是分裂的来源。",
    );
  }
});

// ---- main() 的编排 ----
//
// 上面所有用例测的都是纯函数。纯函数全对、`main()` 里没接上，包照样静默地错：
// 评审实测把 `if (violations.length > 0) throw` 整段删掉、把
// `if (!skipKnowledgeHost) prepareKnowledgeHost()` 退化成无条件调用，全部测试照绿。
// 下面这几条就钉这两处：闸门走真 `main()` 的行为断言，备料守卫走源码结构断言。

/**
 * 用指定的宿主平台/架构跑真正的 `main()`，跑完还原全局状态。
 *
 * 为什么敢在进程内直接调 `main()`：闸门前面只有几步纯计算（平台判断、Windows 专属
 * 分支、`targetArchitecture`），Linux + 非 dev 这条路上不 spawn、不写盘，闸门抛出时
 * 什么副作用都还没发生。闸门**后面**的场景不能这么测——那边会真的下 Node tarball、
 * 跑 cargo，一跑就是几十分钟。
 *
 * `process.platform` / `process.arch` 只能改全局，`main()` 直接读它们、没有注入口。
 * node --test 每个测试文件跑在独立子进程里，本文件内部用 finally 还原即可。
 * @param {string[]} argv 命令行参数（不含 node 与脚本名）。
 * @param {{platform: string, arch: string, env?: Record<string, string|undefined>}} host 宿主环境。
 * @returns {Promise<number>} `main()` 的返回值。
 */
async function runMainAs(argv, { platform, arch, env = {} }) {
  const savedArgv = process.argv;
  const savedPlatform = Object.getOwnPropertyDescriptor(process, "platform");
  const savedArch = Object.getOwnPropertyDescriptor(process, "arch");
  const savedEnv = Object.fromEntries(
    Object.keys(env).map((name) => [name, process.env[name]]),
  );
  try {
    process.argv = [process.execPath, "build.js", ...argv];
    Object.defineProperty(process, "platform", { value: platform, configurable: true });
    Object.defineProperty(process, "arch", { value: arch, configurable: true });
    for (const [name, value] of Object.entries(env)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
    return await main();
  } finally {
    process.argv = savedArgv;
    Object.defineProperty(process, "platform", savedPlatform);
    Object.defineProperty(process, "arch", savedArch);
    for (const [name, value] of Object.entries(savedEnv)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  }
}

// 伪装的宿主架构**故意跟真机相反**，目标三元组则指向真机那个架构。
//
// 这么挑有两层用意：
//   1. 目标 ≠ 宿主，构成交叉构建，闸门该拦；
//   2. 万一闸门被删掉、流程漏到 `prepareLinuxAsrRuntime()`，它会按伪装的架构去跑
//      `scripts/asr/build-sensevoice-runtime.sh`，而那个脚本开头第一件事就是
//      `requested_arch == host_arch` 的硬断言（在任何下载和编译之前），于是几毫秒内
//      非零退出、抛出另一条完全不同的错——本用例照样红，而且**不会**把 CI 挂住。
//      直接写死 x64 的话，在 x86_64 机器上删掉闸门会真的去编 SenseVoice，一挂几十分钟。
const REAL_MACHINE_IS_ARM = process.arch === "arm64";
const FAKE_HOST_ARCH = REAL_MACHINE_IS_ARM ? "x64" : "arm64";
const CROSS_ARGV = [
  "build",
  "--target",
  REAL_MACHINE_IS_ARM ? "aarch64-unknown-linux-gnu" : "x86_64-unknown-linux-gnu",
];
const CROSS_TARGET_ARCH = REAL_MACHINE_IS_ARM ? "arm64" : "x64";

test("main() 真的会因为闸门终止，不只是算出了 violations 就扔掉", async () => {
  // 把 `if (violations.length > 0) throw` 整段删掉，这条就会跑过闸门、一路走到
  // prepareLinuxAsrRuntime()（那一步按上面的设计会立刻以另一条错误失败），拿不到下面
  // 这几条文案——所以它钉得住那段删除。
  await assert.rejects(
    () => runMainAs(CROSS_ARGV, {
      platform: "linux",
      arch: FAKE_HOST_ARCH,
      env: {
        PINVOU3_SKIP_LINUX_ASR: undefined,
        PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
        PINVOU3_LINUX_ASR_PREBUILT: undefined,
        PINVOU3_KNOWLEDGE_HOST_PREBUILT: undefined,
      },
    }),
    (error) => {
      assert.match(error.message, /Cross build/u, `要说明是交叉构建配置不完整：${error.message}`);
      assert.match(error.message, /PINVOU3_SKIP_LINUX_ASR/u, error.message);
      assert.match(error.message, /PINVOU3_SKIP_KNOWLEDGE_HOST/u, error.message);
      // 宿主和目标都要点出来，否则光看报错不知道是哪次构建触发的。
      assert.ok(error.message.includes(FAKE_HOST_ARCH), error.message);
      assert.ok(error.message.includes(CROSS_TARGET_ARCH), error.message);
      return true;
    },
  );
});

test("main() 的闸门认开关：只开一个仍然拦，且只报还缺的那个", async () => {
  // 证明 main() 里那两个 `process.env.PINVOU3_SKIP_*` 真的喂进了闸门，而不是算完就丢。
  //
  // 这里开的是 knowledge 那个、留 ASR 没开，方向是有讲究的：反过来（开 ASR）在闸门
  // 被删掉时会跳过 ASR 直奔 `prepareCodexBridge()`，那一步要下 Node 官方 tarball，
  // 挂住不动；留着 ASR 不开，漏过闸门就会撞上 SenseVoice 的架构硬断言，秒退。
  await assert.rejects(
    () => runMainAs(CROSS_ARGV, {
      platform: "linux",
      arch: FAKE_HOST_ARCH,
      env: {
        PINVOU3_SKIP_LINUX_ASR: undefined,
        PINVOU3_SKIP_KNOWLEDGE_HOST: "1",
        PINVOU3_LINUX_ASR_PREBUILT: undefined,
        PINVOU3_KNOWLEDGE_HOST_PREBUILT: undefined,
      },
    }),
    (error) => {
      assert.match(error.message, /PINVOU3_SKIP_LINUX_ASR/u, error.message);
      assert.ok(
        !error.message.includes("PINVOU3_SKIP_KNOWLEDGE_HOST"),
        `已经开了的开关不该再报：${error.message}`,
      );
      return true;
    },
  );
});

// 闸门「别误伤原生构建」那一面没法这么测：放行之后 main() 会真的去下 Node tarball、
// 跑 cargo，一跑几十分钟。那一面由上面 `crossBuildViolations` 的纯函数用例覆盖。

test("闸门和两步备料的守卫必须留在 main() 里，不能退化成无条件执行", () => {
  // 这三处被删/被退化时的共同表现是**包静默地错**：闸门没了就放任交叉构建继续，
  // `prepareKnowledgeHost()` 无条件调用则让 `cargo build`（不带 --target）编出宿主
  // 架构的 server，被原样打进另一个架构的包，构建全程零警告——用户要到设备上用共享
  // 知识库时才发现。
  //
  // 行为级地测备料那两处要真的跑备料，所以这里退一步做源码结构断言，写法参照上面
  // 那条「开关全文件只读两处」。断的是「守卫跟调用在同一行」，等价重构（改名、调
  // 顺序）不误伤，退化成无条件调用则必红。
  const mainBody = BUILD_SCRIPT_SOURCE.match(/\r?\nasync function main(?:\([^)]*\))? \{\r?\n([\s\S]*?)\r?\n\}\r?\n/u);
  assert.ok(mainBody, "build.js 必须有 main() 编排入口");

  // 闸门本身：上面那两条行为用例已经钉住它，这里再钉一遍结构，是为了让「整段删掉」
  // 这种改法立刻红在一条文案清楚的断言上，而不是绕到别的用例里去。
  assert.match(
    mainBody[1],
    /if \(violations\.length > 0\) \{[\s\S]*?throw new Error\(/u,
    "main() 必须在 violations 非空时抛错终止，光算出 violations 不用等于没有闸门",
  );

  for (const [step, guard, optionsPin] of [
    [
      "prepareLinuxAsrRuntime",
      "!skipLinuxAsr",
      "prepareLinuxAsrRuntime(isCrossBuild ? { architecture: targetArch, prebuilt: prebuiltLinuxAsr } : {});",
    ],
    [
      "prepareKnowledgeHost",
      "!skipKnowledgeHost",
      "prepareKnowledgeHost(isCrossBuild ? { targetTriple: triple, prebuilt: prebuiltKnowledgeHost } : {});",
    ],
  ]) {
    // dev 那次 `prepareKnowledgeHost({ development: true })` 不在闸门管辖范围内，
    // 它不进安装包；只看打包路径上那次不带 development 的调用。
    const packagingCalls = mainBody[1]
      .split("\n")
      .filter((line) => line.includes(`${step}(`) && !line.includes("development"));
    assert.equal(
      packagingCalls.length,
      1,
      `main() 的打包路径上应当只有一处 ${step}() 调用，实际 ${packagingCalls.length} 处`,
    );
    assert.ok(
      packagingCalls[0].includes(`if (${guard})`),
      `${step}() 必须由 ${guard} 守住，否则交叉构建会静默备一份宿主架构的料：`
        + packagingCalls[0].trim(),
    );
    // 结构兜底钉完整 options 实参（上面新增的行为级用例会通过 main 注入口直接
    // 断言实参对象，行为为主、结构为兜底），防 `prepareKnowledgeHost({})` 退化。
    assert.ok(
      packagingCalls[0].includes(optionsPin),
      `${step}() 必须把交叉构建目标/prebuilt 选项完整传下去，不能退化成空对象：`
        + packagingCalls[0].trim(),
    );
  }
});


// ---- main() and the NSIS validated-staging gate ----
//
// The gate skips stage-runtime.ps1 and drops the runtime resource overlay on
// the bundle:nsis path, so main() must not take that branch on argv alone: a
// staging it cannot verify has to stop the build, and a config that is not the
// staging config has to keep the legacy staging path.

const NSIS_STAGING_SPEC =
  "src-tauri/target/release/nsis-stage/tauri.nsis-stage.conf.json";

// Host-state note: this test assumes no valid staging tree exists under
// src-tauri/target/release/nsis-stage on the machine running it. A host that
// had run build:nsis:stage could make main() legitimately take the verified
// path and false-red this test — safe direction only (never false-green);
// Linux CI is deterministic. main() exposes no verify seam by design (the
// real check is the point of the gate), so instead of injecting around it
// the test skips itself on such a host (an explicit skip, never a false
// verdict) and the assumption is checked, not trusted.
test("main() refuses the validated-staging path when the staging cannot be verified", async (t) => {
  const hostStagingRoot = path.join(
    __dirname, "..", "src-tauri", "target", "release", "nsis-stage");
  if (fs.existsSync(path.join(hostStagingRoot, "tauri.nsis-stage.conf.json"))) {
    // `return` so the body stops with the skip: a bare t.skip() keeps
    // running, and a later failure renders as a contradictory
    // "not ok ... # SKIP" line while the summary still counts a skip.
    return t.skip("this host carries a real nsis-stage tree; the refusal outcome is"
      + " covered by the effective-config verification fixtures");
  }
  windowsRuntimeCalls.length = 0;
  await assert.rejects(
    () => runMainAs(
      ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC],
      { platform: "win32", arch: "x64" },
    ),
    /Refusing to skip Windows runtime staging/u,
    "a suffix-matching config without a valid staging must stop the build",
  );
  assert.deepEqual(
    windowsRuntimeCalls,
    [],
    "neither runtime branch may run before the staging is verified",
  );
});

test("main() keeps the legacy staging path when the config is not the staging config", async () => {
  windowsRuntimeCalls.length = 0;
  await assert.rejects(
    () => runMainAs(["bundle", "--bundles", "nsis"], { platform: "win32", arch: "x64" }),
    /STUB: stageWindowsRuntime/u,
  );
  assert.deepEqual(
    windowsRuntimeCalls,
    ["stage"],
    "a non-staging bundle must still stage the full Windows runtime",
  );
});

// ---- 摘资源声明 ----

// 整个文件共用一个临时目录，跑完删掉。原先每个 fixture 各 mkdtemp 一个、谁都不删，
// 跑一次在 tmp 里留 5 个目录。
const TEMP_ROOT = fs.mkdtempSync(path.join(os.tmpdir(), "xbuild-"));
test.after(() => fs.rmSync(TEMP_ROOT, { recursive: true, force: true }));

let tempConfigSeq = 0;

/**
 * 写一份临时 overlay 配置，返回绝对路径。
 * @param {object} content 配置内容。
 * @param {string} [name] 文件名，只影响报错文案里出现的名字。
 * @returns {string} 配置文件的绝对路径。
 */
function writeTempConfig(content, name = "tauri.conf.json") {
  // 每份各自一个子目录：`configWithoutResources` 的报错里带文件名，同名文件放一起
  // 会让「报的是哪一份」变得说不清。
  const dir = path.join(TEMP_ROOT, `c${(tempConfigSeq += 1)}`);
  fs.mkdirSync(dir);
  const file = path.join(dir, name);
  fs.writeFileSync(file, typeof content === "string" ? content : JSON.stringify(content));
  return file;
}

function writeConfig(resources) {
  return writeTempConfig({ bundle: { resources, targets: ["deb"] } });
}

test("摘掉 ASR 的那条，其余原样留下", () => {
  const file = writeConfig({
    "target/linux-asr-runtime/aarch64/sense-voice-main": "runtime/asr/sense-voice-main",
    "resources/platforms/linux/codex-bridge/": "runtime/codex-bridge",
  });
  const out = JSON.parse(architectureConfigWithoutAsr(file));
  assert.deepEqual(Object.keys(out.bundle.resources), ["resources/platforms/linux/codex-bridge/"]);
  assert.deepEqual(out.bundle.targets, ["deb"], "bundle 里其它字段不能丢");
});

test("摘掉 knowledge-host 的那条", () => {
  const file = writeConfig({
    "resources/platforms/linux/knowledge-host/": "runtime/knowledge-host",
    "resources/platforms/linux/codex-bridge/": "runtime/codex-bridge",
  });
  const out = JSON.parse(platformConfigWithoutKnowledgeHost(file));
  assert.deepEqual(Object.keys(out.bundle.resources), ["resources/platforms/linux/codex-bridge/"]);
});

test("没有可摘的就原样返回路径，不白生成一份内联 JSON", () => {
  const file = writeConfig({ "resources/platforms/linux/codex-bridge/": "runtime/codex-bridge" });
  assert.equal(platformConfigWithoutKnowledgeHost(file), file);
  assert.equal(architectureConfigWithoutAsr(file), file);
});

test("配置里根本没有 bundle.resources 时不炸", () => {
  const file = writeTempConfig({ productName: "x" }, "c.json");
  assert.equal(configWithoutResources(file, ["whatever"]), file);
});

test("JSON 坏了要报出是哪个文件", () => {
  const file = writeTempConfig("{ not json", "broken.json");
  // 原来直接抛 SyntaxError，只有一句 "Unexpected token"——而这里读的是按平台/
  // 架构拼出来的路径，出错时最需要知道的恰恰是文件名。
  assert.throws(() => configWithoutResources(file, ["x"]), (e) => e.message.includes("broken.json"));
});

// ---- Pre-built cross artifacts ----
//
// The gate's pre-built switches only make sense if the preparation steps
// really accept the target artifacts: a switch that satisfied the gate while
// the step still built for the host would ship the original wrong package
// through another door. The tests below pin both seams. They must not touch
// real build outputs, so each one backs off when a genuine artifact is
// already present.

test("prepareLinuxAsrRuntime accepts a pre-built target engine instead of building", () => {
  const runtime = linuxAsrRuntimeOutput("loong64");
  assert.equal(runtime.directory, "loongarch64");
  assert.equal(runtime.scriptArch, "loongarch64");
  // Hermetic via the injected output root (same discipline as the
  // knowledge-host fixture roots): the fixture must never live in the real
  // target/linux-asr-runtime tree, where a killed run would leave an engine
  // that PINVOU3_LINUX_ASR_PREBUILT=1 accepts, and a genuine artifact must
  // never be at the mercy of this test's cleanup.
  const outputRoot = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-asr-runtime-"));
  try {
    const fixture = linuxAsrRuntimeOutput("loong64", { outputRoot });
    assert.equal(path.dirname(fixture.binaryPath), path.join(outputRoot, "src-tauri", "target", "linux-asr-runtime", "loongarch64"));
    fs.mkdirSync(path.dirname(fixture.binaryPath), { recursive: true });
    fs.writeFileSync(fixture.binaryPath, "#!engine-fixture\n");
    let spawnCalls = 0;
    const prepared = prepareLinuxAsrRuntime({
      platform: "linux",
      architecture: "loong64",
      prebuilt: true,
      outputRoot,
      spawn: () => {
        spawnCalls += 1;
        return { status: 0 };
      },
    });
    assert.equal(prepared.binaryPath, fixture.binaryPath);
    assert.equal(
      spawnCalls,
      0,
      "a pre-built engine must skip the build script: the pipeline already ran"
        + " it for the target architecture ahead of packaging (cross mode for"
        + " loongarch64, natively for x86_64/aarch64), and the packaging step"
        + " only verifies and accepts the result",
    );
  } finally {
    fs.rmSync(outputRoot, { recursive: true, force: true });
  }
  // Without a pre-built artifact the switch must fail loudly instead of
  // silently packaging nothing (the overlay still declares the engine).
  // The injected root keeps this branch deterministic on every machine —
  // including ones that really built the engine natively.
  assert.throws(
    () => prepareLinuxAsrRuntime({
      platform: "linux",
      architecture: "loong64",
      prebuilt: true,
      outputRoot,
      spawn: () => ({ status: 0 }),
    }),
    /预构建/u,
  );
});

test("prepareKnowledgeHost copies the pre-built target server without running cargo", () => {
  const triple = "loongarch64-unknown-linux-gnu";
  const tempRepo = fs.mkdtempSync(path.join(os.tmpdir(), "prebuilt-kh-"));
  // The packaged resource root is injected too: a killed run must never
  // leave a fixture server in the real src-tauri/resources tree for a
  // later real build to package.
  const packagedResourceRoot = path.join(tempRepo, "resources", "knowledge-host");
  fs.mkdirSync(packagedResourceRoot, { recursive: true });
  fs.writeFileSync(
    path.join(packagedResourceRoot, "pinvou-knowledge-host-helper"),
    "#!helper-fixture\n",
  );
  const serverDestination = path.join(packagedResourceRoot, "pinvou-knowledge-server");
  test.after(() => {
    fs.rmSync(tempRepo, { recursive: true, force: true });
  });
  const serverSource = path.join(
    tempRepo,
    "pinvou-knowledge",
    "target",
    triple,
    "release",
    "pinvou-knowledge-server",
  );
  fs.mkdirSync(path.dirname(serverSource), { recursive: true });
  fs.writeFileSync(serverSource, "#!server-fixture\n");
  const notFoundRepo = fs.mkdtempSync(path.join(os.tmpdir(), "prebuilt-kh-missing-"));
  test.after(() => fs.rmSync(notFoundRepo, { recursive: true, force: true }));

  let spawnCalls = 0;
  const prepared = prepareKnowledgeHost({
    platform: "linux",
    targetTriple: triple,
    prebuilt: true,
    repositoryRoot: tempRepo,
    packagedResourceRoot,
    spawn: () => {
      spawnCalls += 1;
      return { status: 0 };
    },
  });
  assert.equal(spawnCalls, 0, "pre-built mode must not run cargo");
  assert.equal(prepared.configSpec, null, "packaging mode has no dev config spec");
  assert.equal(prepared.serverPath, serverDestination);
  assert.ok(fs.existsSync(serverDestination), "the target server must land in the packaged resources");

  assert.throws(
    () => prepareKnowledgeHost({
      platform: "linux",
      targetTriple: triple,
      prebuilt: true,
      repositoryRoot: notFoundRepo,
      packagedResourceRoot,
      spawn: () => ({ status: 0 }),
    }),
    /预构建/u,
  );

  // prebuilt without the triple would probe a path containing the literal
  // `null` segment; it must fail on the missing parameter, not on a
  // confusing "server does not exist" for target/null.
  assert.throws(
    () => prepareKnowledgeHost({
      platform: "linux",
      prebuilt: true,
      repositoryRoot: tempRepo,
      packagedResourceRoot,
      spawn: () => ({ status: 0 }),
    }),
    /targetTriple/u,
  );
});

// ---- main(overrides) 行为级编排测试：步骤实参、staging 分支与 runTauri 退出语义 ----
//
// main(overrides) 把内部步骤函数从局部绑定解构出来，测试注入记录实参的桩即可
// 完整跑过 main()（不下载 Node、不跑 cargo、不写有效配置、不 spawn Tauri），
// 直接验证交叉/原生/prebuilt 模式转发的 options 对象和 staging 分支选择——
// 结构 pin 抓不住的 `prepareKnowledgeHost({})`、`{ targetArch: undefined }`、
// `describeWindowsRuntime()` → `stageWindowsRuntime()` 都在这里变红。

async function runMainWithOverrides(argv, { platform, arch, env = {}, overrides = {} }) {
  const savedArgv = process.argv;
  const savedPlatform = Object.getOwnPropertyDescriptor(process, "platform");
  const savedArch = Object.getOwnPropertyDescriptor(process, "arch");
  const savedEnv = Object.fromEntries(
    Object.keys(env).map((name) => [name, process.env[name]]),
  );
  try {
    process.argv = [process.execPath, "build.js", ...argv];
    Object.defineProperty(process, "platform", { value: platform, configurable: true });
    Object.defineProperty(process, "arch", { value: arch, configurable: true });
    for (const [name, value] of Object.entries(env)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
    return await main(overrides);
  } finally {
    process.argv = savedArgv;
    Object.defineProperty(process, "platform", savedPlatform);
    Object.defineProperty(process, "arch", savedArch);
    for (const [name, value] of Object.entries(savedEnv)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  }
}

function recordingMainSteps(overrides = {}) {
  const calls = {
    linuxAsr: [],
    knowledgeHost: [],
    codexBridge: [],
    windowsCodexBridge: [],
    describeRuntime: 0,
    stageRuntime: 0,
    runTauri: [],
  };
  const fakeRuntime = { nodeExecutable: "stub-node", npmExecPath: "stub-npm" };
  const steps = {
    ensureWindowsRustToolchain: async () => {},
    usesValidatedNsisStaging: () => false,
    describeWindowsRuntime: () => {
      calls.describeRuntime += 1;
      return fakeRuntime;
    },
    stageWindowsRuntime: () => {
      calls.stageRuntime += 1;
      return fakeRuntime;
    },
    stageWindowsOnnxRuntime: () => fakeRuntime,
    stageWindowsInstaller: () => {},
    prepareLinuxAsrRuntime: (options) => {
      calls.linuxAsr.push(options);
      return null;
    },
    prepareKnowledgeHost: (options) => {
      calls.knowledgeHost.push(options);
      return null;
    },
    prepareCodexBridge: (options) => {
      calls.codexBridge.push(options);
      return {};
    },
    prepareChromeDevtoolsMcpForPlatform: async () => false,
    prepareWindowsCodexBridge: (options) => {
      calls.windowsCodexBridge.push(options);
      return {};
    },
    prepareTauriArgs: (args) => args,
    writeEffectiveArtifacts: () => ({
      effectiveConfigPath: "stub-effective.json",
      resourceManifestPath: "stub-manifest.json",
      resourceManifest: { resourceFileCount: 0 },
    }),
    prepareWindowsRustcStackWrapper: () => {},
    runTauri: async (preparedArgs) => {
      calls.runTauri.push(preparedArgs);
      return 0;
    },
    ...overrides,
  };
  return { calls, steps };
}

test("main() forwards exact targetArch/targetTriple/prebuilt options on cross and native builds", async () => {
  // Linux cross build with prebuilt switches on: gate passes and both prep steps
  // must receive the target values, never `{}` (which builds host-arch cargo).
  const prebuilt = recordingMainSteps();
  const exitCode = await runMainWithOverrides(
    ["build", "--target", "aarch64-unknown-linux-gnu"],
    {
      platform: "linux",
      arch: "x64",
      env: {
        PINVOU3_SKIP_LINUX_ASR: undefined,
        PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
        PINVOU3_LINUX_ASR_PREBUILT: "1",
        PINVOU3_KNOWLEDGE_HOST_PREBUILT: "1",
      },
      overrides: prebuilt.steps,
    },
  );
  assert.equal(exitCode, 0);
  assert.deepEqual(prebuilt.calls.linuxAsr, [{ architecture: "arm64", prebuilt: true }]);
  assert.deepEqual(prebuilt.calls.knowledgeHost, [
    { targetTriple: "aarch64-unknown-linux-gnu", prebuilt: true },
  ]);
  assert.deepEqual(prebuilt.calls.codexBridge, [{ targetArch: "arm64" }]);
  assert.deepEqual(Object.keys(prebuilt.calls.codexBridge[0]), ["targetArch"]);

  // Non-Linux cross build with prebuilt switches off: gate does not fire on
  // darwin, and `prebuilt: false` + target architecture/triple are still sent.
  const noPrebuilt = recordingMainSteps();
  await runMainWithOverrides(
    ["build", "--target", "x86_64-apple-darwin"],
    {
      platform: "darwin",
      arch: "arm64",
      env: {
        PINVOU3_SKIP_LINUX_ASR: undefined,
        PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
        PINVOU3_LINUX_ASR_PREBUILT: undefined,
        PINVOU3_KNOWLEDGE_HOST_PREBUILT: undefined,
      },
      overrides: noPrebuilt.steps,
    },
  );
  assert.deepEqual(noPrebuilt.calls.linuxAsr, [{ architecture: "x64", prebuilt: false }]);
  assert.deepEqual(noPrebuilt.calls.knowledgeHost, [
    { targetTriple: "x86_64-apple-darwin", prebuilt: false },
  ]);
  assert.deepEqual(noPrebuilt.calls.codexBridge, [{ targetArch: "x64" }]);

  // Native build control: `{}` is the native option object for all three.
  const native = recordingMainSteps();
  await runMainWithOverrides(["build"], {
    platform: "linux",
    arch: "x64",
    env: {
      PINVOU3_SKIP_LINUX_ASR: undefined,
      PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
      PINVOU3_LINUX_ASR_PREBUILT: undefined,
      PINVOU3_KNOWLEDGE_HOST_PREBUILT: undefined,
    },
    overrides: native.steps,
  });
  assert.deepEqual(native.calls.linuxAsr, [{}]);
  assert.deepEqual(native.calls.knowledgeHost, [{}]);
  assert.deepEqual(native.calls.codexBridge, [{}]);

  // Skip switches on cross build skip ASR/knowledge host while Bridge still
  // targets the cross architecture.
  const skipped = recordingMainSteps();
  await runMainWithOverrides(
    ["build", "--target", "aarch64-unknown-linux-gnu"],
    {
      platform: "linux",
      arch: "x64",
      env: {
        PINVOU3_SKIP_LINUX_ASR: "1",
        PINVOU3_SKIP_KNOWLEDGE_HOST: "1",
        PINVOU3_LINUX_ASR_PREBUILT: undefined,
        PINVOU3_KNOWLEDGE_HOST_PREBUILT: undefined,
      },
      overrides: skipped.steps,
    },
  );
  assert.deepEqual(skipped.calls.linuxAsr, []);
  assert.deepEqual(skipped.calls.knowledgeHost, []);
  assert.deepEqual(skipped.calls.codexBridge, [{ targetArch: "arm64" }]);
});

test("main() verified NSIS staging branch calls describeWindowsRuntime and never re-stages", async () => {
  const verified = recordingMainSteps({ usesValidatedNsisStaging: () => true });
  const exitCode = await runMainWithOverrides(
    ["bundle", "--bundles", "nsis", "--config", NSIS_STAGING_SPEC],
    {
      platform: "win32",
      arch: "x64",
      env: {
        PINVOU3_SKIP_LINUX_ASR: undefined,
        PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
      },
      overrides: verified.steps,
    },
  );
  assert.equal(exitCode, 0);
  assert.equal(verified.calls.describeRuntime, 1, "verified staging must describe the staged runtime");
  assert.equal(verified.calls.stageRuntime, 0, "verified staging must not re-run stageWindowsRuntime");
  assert.deepEqual(verified.calls.windowsCodexBridge, [
    { nodeExecutable: "stub-node", npmExecPath: "stub-npm" },
  ]);

  const legacy = recordingMainSteps({ usesValidatedNsisStaging: () => false });
  await runMainWithOverrides(["build", "--bundles", "nsis"], {
    platform: "win32",
    arch: "x64",
    env: {
      PINVOU3_SKIP_LINUX_ASR: undefined,
      PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
    },
    overrides: legacy.steps,
  });
  assert.equal(legacy.calls.stageRuntime, 1, "non-verified build must keep legacy staging");
  assert.equal(legacy.calls.describeRuntime, 0, "legacy staging must not call describeWindowsRuntime");
});

function fakeRunTauriChild(pid = 5150) {
  const child = new EventEmitter();
  child.pid = pid;
  return child;
}

test("runTauri resolves 1 when the child is killed by a signal and stops the heartbeat", async () => {
  for (const signal of ["SIGTERM", "SIGKILL"]) {
    const child = fakeRunTauriChild();
    let cleared = false;
    const promise = runTauri(["build"], {
      environment: {},
      spawnChild: () => child,
      heartbeatIntervalMs: 1000,
      setIntervalFn: () => ({ unref() {} }),
      clearIntervalFn: () => {
        cleared = true;
      },
      log: () => {},
    });
    child.emit("exit", null, signal);
    child.emit("exit", 0, null);
    assert.equal(await promise, 1, `${signal} termination must never resolve as exit 0`);
    assert.equal(cleared, true, "heartbeat must be cleaned up on signal exit");
  }
});

test("runTauri rejects when the child emits a spawn error and never resolves 0", async () => {
  const child = fakeRunTauriChild();
  let cleared = false;
  const spawnError = new Error("spawn ENOENT (stub)");
  const promise = runTauri(["build"], {
    environment: {},
    spawnChild: () => child,
    heartbeatIntervalMs: 1000,
    setIntervalFn: () => ({ unref() {} }),
    clearIntervalFn: () => {
      cleared = true;
    },
    log: () => {},
  });
  const assertion = assert.rejects(promise, (error) => error === spawnError);
  child.emit("error", spawnError);
  child.emit("exit", 0, null);
  await assertion;
  assert.equal(cleared, true, "heartbeat must be cleaned up on child error");
});

test("runTauri resolves 1 for a non-integer null exit code without signal", async () => {
  const child = fakeRunTauriChild();
  const promise = runTauri(["build"], {
    environment: {},
    spawnChild: () => child,
    heartbeatIntervalMs: 0,
    log: () => {},
  });
  child.emit("exit", null, null);
  assert.equal(await promise, 1, "null exit code without signal must fail closed to 1");
});

// ---- post-`--` cargo --target refusal (P2-2) ----
//
// Locked CLI 2.13.0 forwards `tauri build --no-bundle -- --target <triple>` to
// cargo as `cargo build --target <triple> ...`, but Tauri's own `opts.target`
// is None so it still looks in `target/release/`, and targetTriple /
// targetArchitecture return null (host overlays/sidecars). Refuse before any
// preparation or CLI spawn; never parse the post-`--` triple into wrapper state.

const { spawnSync } = require("node:child_process");

const POST_DASH_TARGET_CASES = [
  ["build", "--no-bundle", "--", "--target", "aarch64-unknown-linux-gnu"],
  ["build", "--no-bundle", "--", "--target=aarch64-unknown-linux-gnu"],
  ["build", "--", "--target", "foo"],
  ["build", "--", "--target=foo"],
  ["build", "--", "runner-arg", "--target", "x86_64-unknown-linux-gnu"],
  ["--bundles", "none", "build", "--", "--target", "aarch64-unknown-linux-gnu"],
  ["dev", "--", "--target", "foo"],
  ["dev", "--", "--target=foo"],
  ["dev", "--", "runner-arg", "--target", "aarch64-unknown-linux-gnu"],
  ["--config", "dev.json", "dev", "--", "--target=foo"],
];

const REFUSAL_PATTERN = /Refusing cargo target option .* after "--" on (?:build|dev)/u;

function assertRefusalMessage(error, token) {
  assert.ok(error instanceof Error, "refusal must be an Error");
  assert.match(error.message, REFUSAL_PATTERN);
  assert.ok(error.message.includes(token), `message names the offending token: ${error.message}`);
  assert.match(error.message, /BEFORE -- to Tauri/u, `message tells user to put --target BEFORE --: ${error.message}`);
  assert.match(error.message, /target\/release\//u, `message explains Tauri's target/release lookup: ${error.message}`);
  return true;
}

test("post-`--` --target on build or dev is refused by helpers and main() before prep or runTauri", async () => {
  for (const argv of POST_DASH_TARGET_CASES) {
    const dashIndex = argv.indexOf("--");
    const token = argv.slice(dashIndex + 1).find(
      (entry) => entry === "--target" || entry.startsWith("--target="),
    );
    assert.throws(
      () => assertNoPostDoubleDashCargoTarget(argv),
      (error) => assertRefusalMessage(error, token),
    );
    assert.throws(
      () => prepareTauriArgs(argv, { platform: "linux", architecture: "x64", stageRuntime: () => null }),
      (error) => assertRefusalMessage(error, token),
    );
    const recording = recordingMainSteps();
    await assert.rejects(
      () => runMainWithOverrides(argv, {
        platform: "linux",
        arch: "x64",
        env: {
          PINVOU3_SKIP_LINUX_ASR: undefined,
          PINVOU3_SKIP_KNOWLEDGE_HOST: undefined,
        },
        overrides: recording.steps,
      }),
      (error) => assertRefusalMessage(error, token),
    );
    assert.deepEqual(recording.calls.linuxAsr, [], "ASR prep must not run before refusal");
    assert.deepEqual(recording.calls.knowledgeHost, [], "knowledge host prep must not run before refusal");
    assert.deepEqual(recording.calls.codexBridge, [], "bridge prep must not run before refusal");
    assert.deepEqual(recording.calls.runTauri, [], "Tauri CLI must never be invoked for refused argv");
  }
});

test("real build.js CLI entry refuses post-`--` --target before invoking Tauri", () => {
  const script = path.join(__dirname, "..", "scripts", "tauri", "build.js");
  for (const argv of POST_DASH_TARGET_CASES) {
    const result = spawnSync(process.execPath, [script, ...argv], {
      encoding: "utf8",
      timeout: 20_000,
    });
    assert.equal(result.status, 1, `refusal must exit 1 (stdout=${result.stdout}, stderr=${result.stderr})`);
    assert.match(result.stderr, /\[build\] Refusing cargo target option/u);
    assert.match(result.stderr, /BEFORE -- to Tauri/u);
    assert.doesNotMatch(result.stdout, /Tauri CLI started/u, "Tauri child must not be spawned");
  }
});

test("post-`--` --target-dir and non-target trailing args are NOT refused or misread as target", () => {
  const trailingCases = [
    ["build", "--", "--target-dir", "/tmp/elsewhere"],
    ["build", "--", "--target-directory", "foo"],
    ["build", "--", "-t", "aarch64-unknown-linux-gnu"],
    ["build", "--target", "x86_64-unknown-linux-gnu", "--", "--target-dir", "out"],
    ["build", "--", "--config", "runner.json", "-bnsis"],
    ["dev", "--", "--target-dir", "/tmp/elsewhere"],
    ["dev", "--", "--target-directory", "foo"],
    ["dev", "--", "-t", "aarch64-unknown-linux-gnu"],
  ];
  for (const argv of trailingCases) {
    assert.doesNotThrow(() => assertNoPostDoubleDashCargoTarget(argv));
    const prepared = prepareTauriArgs(argv, { platform: "linux", architecture: "x64", stageRuntime: () => null });
    assert.ok(prepared.slice(prepared.indexOf("--") + 1).join(" ") === argv.slice(argv.indexOf("--") + 1).join(" "));
  }
  assert.equal(targetTriple(trailingCases[0]), null);
  assert.equal(targetTriple(trailingCases[1]), null);
  assert.equal(targetTriple(trailingCases[3]), "x86_64-unknown-linux-gnu");
  assert.equal(targetArchitecture(trailingCases[3]), "x64");

  // Pre-`--` --target continues to work normally through prepareTauriArgs.
  const preDash = prepareTauriArgs(
    ["build", "--target", "aarch64-unknown-linux-gnu", "--", "--features", "foo"],
    { platform: "linux", architecture: "x64", stageRuntime: () => null, skipKnowledgeHost: true, skipLinuxAsr: true },
  );
  assert.ok(preDash.indexOf("--target") < preDash.indexOf("--"), "Tauri's --target stays before --");
  assert.deepEqual(preDash.slice(preDash.indexOf("--")), ["--", "--features", "foo"]);

  const devPreDash = prepareTauriArgs(
    ["dev", "--target", "foo", "--", "--runner-arg"],
    { platform: "linux", architecture: "x64", stageRuntime: () => null, skipKnowledgeHost: true, skipLinuxAsr: true },
  );
  assert.doesNotThrow(() => assertNoPostDoubleDashCargoTarget(["dev", "--target", "foo", "--", "--runner-arg"]));
  assert.ok(devPreDash.indexOf("--target") < devPreDash.indexOf("--"), "dev's pre-`--` --target stays before --");
  assert.deepEqual(devPreDash.slice(devPreDash.indexOf("--")), ["--", "--runner-arg"]);
});

test("dev post-`--` --target refusal reaches neither prep nor runTauri, bundle stays allowed", async () => {
  for (const argv of [
    ["dev", "--", "--target", "foo"],
    ["dev", "--", "--target=foo"],
  ]) {
    const token = argv.find((entry) => entry.startsWith("--target"));
    assert.throws(() => assertNoPostDoubleDashCargoTarget(argv), /Refusing cargo target option .* after "--" on dev/u);
    assert.throws(
      () => prepareTauriArgs(argv, { platform: "linux", architecture: "x64", stageRuntime: () => null }),
      (error) => assertRefusalMessage(error, token),
    );
    const recording = recordingMainSteps();
    await assert.rejects(
      () => runMainWithOverrides(argv, {
        platform: "linux",
        arch: "x64",
        env: {
          PINVOU3_SKIP_LINUX_ASR: "1",
          PINVOU3_SKIP_KNOWLEDGE_HOST: "1",
        },
        overrides: recording.steps,
      }),
      (error) => assertRefusalMessage(error, token),
    );
    assert.deepEqual(recording.calls.runTauri, [], "Tauri dev CLI must never be invoked for refused argv");
  }
});

test("non-build/dev commands and allowed trailing args pass main() refusal seam to runTauri", async () => {
  for (const argv of [
    ["bundle", "--", "--target", "foo"],
    ["build", "--", "--target-dir", "/tmp/elsewhere"],
    ["build", "--", "--help"],
    ["dev", "--", "--target-dir", "/tmp/elsewhere"],
  ]) {
    assert.doesNotThrow(() => assertNoPostDoubleDashCargoTarget(argv));
    assert.doesNotThrow(() => prepareTauriArgs(argv, { platform: "linux", architecture: "x64", stageRuntime: () => null }));
  }

  const recording = recordingMainSteps({
    prepareTauriArgs: (args) => prepareTauriArgs(args, {
      platform: "linux", architecture: "x64", stageRuntime: () => null, skipLinuxAsr: true, skipKnowledgeHost: true,
    }),
  });
  const argv = ["build", "--", "--target-dir", "/tmp/elsewhere"];
  const exitCode = await runMainWithOverrides(argv, {
    platform: "linux",
    arch: "x64",
    env: {
      PINVOU3_SKIP_LINUX_ASR: "1",
      PINVOU3_SKIP_KNOWLEDGE_HOST: "1",
    },
    overrides: recording.steps,
  });
  assert.equal(exitCode, 0);
  assert.equal(recording.calls.runTauri.length, 1, "allowed trailing args reach runTauri");
  assert.ok(recording.calls.runTauri[0].slice(-3).join(" ") === "-- --target-dir /tmp/elsewhere");
});
