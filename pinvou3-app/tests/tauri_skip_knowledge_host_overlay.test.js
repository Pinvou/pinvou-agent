// 跳过共享知识库服务时，平台 overlay 里那条资源声明必须跟着被摘掉。
//
// 与 `tauri_skip_asr_overlay.test.js` 对称的一条：那边钉的是**架构**层的 ASR 声明，
// 这边钉的是**平台**层的 `knowledge-host/` 声明。两条都只有纯函数单测是不够的——
// 纯函数对了、接线错了（开关名写串、Linux 守卫丢了、忘了把摘过的那份换回去），
// 表现同样是**不报错**：
//   - 干净树：目录不存在，资源枚举出零个文件，包里静默缺 server；
//   - 脏树：目录里躺着上次**宿主架构**构建留下的 server，被原样打进另一个架构的包。
// 两种都要等用户在设备上用到共享知识库才暴露。所以这里走真正的 `prepareTauriArgs`，
// 从它吐出来的 `--config` 列表上做断言。
//
// 为什么摘的手法是「顶替整个 overlay」而不是「叠一层把那条键置 null」，论证在
// build.js 的 `configWithoutResources` 头注释里，唯一一份，这里不复述。
const assert = require("node:assert/strict");
const fs = require("node:fs");
const test = require("node:test");

const { configSpecs, prepareTauriArgs } = require("../scripts/tauri/build.js");
const { platformConfigPath } = require("../scripts/tauri/platform-config.js");

const BASE = ["build", "--target", "aarch64-unknown-linux-gnu"];
const LINUX = { platform: "linux", architecture: "x64", stageRuntime: () => null };
const SWITCH = "PINVOU3_SKIP_KNOWLEDGE_HOST";

/** overlay 既可能是文件路径也可能是内联 JSON 串，用开头的 `{` 区分。 */
const isInline = (spec) => spec.trim().startsWith("{");

/** 某个 overlay 声明的全部资源源路径；文件路径版本不在这里展开。 */
function inlineResourceSources(spec) {
  return isInline(spec) ? Object.keys(JSON.parse(spec)?.bundle?.resources || {}) : [];
}

/**
 * 在指定开关下跑一段断言，跑完还原环境。
 *
 * 开关必须存档还原：它作用在同一批 `--config` 上，漏还原一次就会让后面的用例读到
 * 上一个用例的残留，表现是「单跑全过、一起跑就红」。
 * @param {string|undefined} value 开关值，缺省即删除该变量。
 * @param {() => void} body 断言体。
 */
function withSwitch(value, body) {
  const saved = process.env[SWITCH];
  try {
    if (value === undefined) delete process.env[SWITCH];
    else process.env[SWITCH] = value;
    body();
  } finally {
    if (saved === undefined) delete process.env[SWITCH];
    else process.env[SWITCH] = saved;
  }
}

test("默认不跳过：平台 overlay 原样走文件路径，knowledge-host 照常声明", () => {
  withSwitch(undefined, () => {
    const specs = configSpecs(prepareTauriArgs(BASE, LINUX));
    assert.equal(
      specs[0],
      platformConfigPath("linux"),
      "平台 overlay 必须排在最前、且不跳过时原样用配置文件路径",
    );
    // 内联 overlay 里也不该冒出 knowledge-host（那说明顶替在不该生效时生效了）。
    assert.deepEqual(
      specs.flatMap(inlineResourceSources).filter((source) => source.includes("knowledge-host")),
      [],
    );
  });
});

test("skipKnowledgeHost=true：平台 overlay 被顶替，只摘掉 knowledge-host 那条", () => {
  withSwitch(undefined, () => {
    // 显式传参——这正是 main() 的接线方式：开关只在入口读一次，再传下来。
    const specs = configSpecs(prepareTauriArgs(BASE, { ...LINUX, skipKnowledgeHost: true }));
    const platformOverlay = specs[0];
    assert.ok(isInline(platformOverlay), "跳过时平台 overlay 应该被顶替成内联 JSON");

    // 顶替不是追加：文件路径版不能与内联版并存，否则合并时那条声明又被并回来。
    assert.ok(
      !specs.includes(platformConfigPath("linux")),
      "平台 overlay 的文件路径必须被替换掉，不能与内联版本并存",
    );

    // 顶替整份配置最大的风险是**丢键**，所以逐层比对原文件：只能少 knowledge-host
    // 那一条资源，其余任何字段都得原样留下。
    const original = JSON.parse(fs.readFileSync(platformConfigPath("linux"), "utf8"));
    const replaced = JSON.parse(platformOverlay);
    assert.deepEqual(Object.keys(replaced), Object.keys(original), "顶层字段不能丢");
    assert.deepEqual(Object.keys(replaced.bundle), Object.keys(original.bundle), "bundle 字段不能丢");
    assert.deepEqual(
      Object.keys(replaced.bundle.resources),
      Object.keys(original.bundle.resources).filter((source) => !source.includes("knowledge-host")),
      "除 knowledge-host 外的资源声明必须逐条、按原顺序留下",
    );
    assert.ok(
      Object.keys(original.bundle.resources).some((source) => source.includes("knowledge-host")),
      "平台 overlay 里本来就该有 knowledge-host 声明，否则这条测试等于没断言",
    );
  });
});

test("非 Linux 平台：开关打开也不动平台 overlay", () => {
  withSwitch("1", () => {
    // 局限披露：这条用例**区分不了**守卫在不在。今天非 Linux 的 overlay 里根本
    // 没有 knowledge-host 声明，marker 一个都命中不了，所以
    // platformConfigWithoutKnowledgeHost(win32) 原样返回文件路径（下面把它钉成
    // 断言，免得有人再把这条用例读成「Linux 守卫被保护了」）。守卫真丢了，这条
    // 用例照样绿。它钉的只是「打开开关不会扰动非 Linux 的 overlay 链」这一条性质，
    // 真正钉守卫的是下面那条读 build.js 的用例。
    const { platformConfigWithoutKnowledgeHost } = require("../scripts/tauri/build.js");
    assert.equal(
      platformConfigWithoutKnowledgeHost(platformConfigPath("win32")),
      platformConfigPath("win32"),
      "非 Linux overlay 声明不了 knowledge-host，摘除在那里是空操作——这正是上面那条用例无法区分守卫的原因",
    );
    const specs = configSpecs(
      prepareTauriArgs(["build"], { ...LINUX, platform: "win32" }),
    );
    assert.equal(specs[0], platformConfigPath("win32"));
  });
});

test("Linux 守卫本身被钉住：非 Linux 平台不会走摘除分支", () => {
  // 上一条用例钉不住守卫（marker 在非 Linux overlay 里命中不了，摘除是空操作），
  // 所以守卫单独在这里钉：读 build.js 里 platform overlay 的组装点，要求摘除分支
  // 必须同时满足 skipKnowledgeHost 与 platform === "linux"。切片两端都做存在性
  // 守卫，锚点改名时必须变红而不是空断言。
  const path = require("node:path");
  const buildSource = fs.readFileSync(
    path.join(__dirname, "..", "scripts", "tauri", "build.js"),
    "utf8",
  );
  const start = buildSource.indexOf("const automaticConfigs = [");
  assert.ok(start > 0, "platform overlay 的组装点必须存在");
  const end = buildSource.indexOf("];", start);
  assert.ok(end > start, "platform overlay 的组装点必须闭合");
  const slice = buildSource.slice(start, end);
  assert.ok(slice.length < 2000, "组装点切片必须保持有界");
  assert.match(
    slice,
    /skipKnowledgeHost && platform === "linux"\s*\?\s*platformConfigWithoutKnowledgeHost\(platformConfig\)/u,
    "摘除分支必须同时要求 skipKnowledgeHost 与 platform === \"linux\"",
  );
});

test("不经 main() 的调用方：环境变量兜底仍然生效", () => {
  withSwitch("1", () => {
    const specs = configSpecs(prepareTauriArgs(BASE, LINUX));
    assert.ok(isInline(specs[0]), "没显式传参时应回落到 PINVOU3_SKIP_KNOWLEDGE_HOST");
    assert.deepEqual(
      inlineResourceSources(specs[0]).filter((source) => source.includes("knowledge-host")),
      [],
    );
  });
  withSwitch("0", () => {
    // 只认 "1"：别的值一律当没开，免得 `PINVOU3_SKIP_KNOWLEDGE_HOST=0` 反而跳过。
    assert.equal(configSpecs(prepareTauriArgs(BASE, LINUX))[0], platformConfigPath("linux"));
  });
});

test("knowledge-host 的 marker 只摘 knowledge-host 那条，不能摘得更宽", () => {
  // marker 是**子串**匹配。把它放宽（比如 `knowledge-host` 放宽成 `knowledge`）
  // 会把平台 overlay 里名字沾边的声明一起误摘，而上面那条逐层比对的用例看不见
  // 这种事：纳入版本控制的 overlay 里恰好没有近似的键。这份合成的 overlay 就是
  // 来当这个「擦边证人」的。用例走生产包装函数，保证这里钉住的 marker 就是
  // 构建真正用的那一个。
  const { platformConfigWithoutKnowledgeHost } = require("../scripts/tauri/build.js");
  const os = require("node:os");
  const path = require("node:path");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou3-kb-marker-"));
  try {
    const overlay = path.join(dir, "tauri.conf.json");
    const resources = {
      "resources/platforms/linux/asr/": "runtime/asr",
      "resources/platforms/linux/knowledge-host/": "runtime/knowledge-host",
      "resources/platforms/linux/knowledge-assets/": "runtime/knowledge-assets",
    };
    fs.writeFileSync(overlay, JSON.stringify({ bundle: { resources } }));
    const result = JSON.parse(platformConfigWithoutKnowledgeHost(overlay));
    assert.deepEqual(
      Object.keys(result.bundle.resources),
      ["resources/platforms/linux/asr/", "resources/platforms/linux/knowledge-assets/"],
      "只许摘掉 knowledge-host 那条声明",
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
