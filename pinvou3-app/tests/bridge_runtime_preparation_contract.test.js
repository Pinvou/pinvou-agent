const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const test = require("node:test");

const appRoot = path.resolve(__dirname, "..");
const scriptPath = path.join(appRoot, "scripts", "prepare-codex-bridge-runtime.sh");
const scriptSource = fs.readFileSync(scriptPath, "utf8");
const {
  WINDOWS_NPM_CI_ARGS,
} = require("../scripts/tauri/codex-bridge.js");

function extractBridgeValidationFunctions(source) {
  const start = source.indexOf("manifest_field() {");
  const end = source.indexOf("# ---- Target architecture");
  assert.ok(start !== -1 && end > start, "bridge validation functions exist");
  return source.slice(start, end);
}

function writeFixtureFile(filePath, contents) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, contents);
}

function writeExecutable(filePath, contents) {
  writeFixtureFile(filePath, contents);
  fs.chmodSync(filePath, 0o755);
}

function makeBridgeFixture(t) {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "bridge-prep-test-"));
  t.after(() => fs.rmSync(tempDir, { recursive: true, force: true }));

  const root = path.join(tempDir, "runtime");
  fs.mkdirSync(path.join(root, "node", "lib", "node_modules", "npm", "bin"), {
    recursive: true,
  });
  writeExecutable(path.join(root, "node", "bin", "node"), "#!/bin/sh\nexit 1\n");
  writeFixtureFile(
    path.join(root, "node", "lib", "node_modules", "npm", "bin", "npm-cli.js"),
    "// stub npm cli\n",
  );
  writeFixtureFile(
    path.join(
      root,
      "acp",
      "node_modules",
      "@agentclientprotocol",
      "codex-acp",
      "dist",
      "index.js",
    ),
    "// stub codex entry\n",
  );
  writeFixtureFile(
    path.join(
      root,
      "acp",
      "node_modules",
      "@agentclientprotocol",
      "codex-acp",
      "package.json",
    ),
    JSON.stringify({ version: "2.13.0" }),
  );
  writeFixtureFile(
    path.join(
      root,
      "acp",
      "node_modules",
      "@agentclientprotocol",
      "claude-agent-acp",
      "dist",
      "index.js",
    ),
    "// stub claude entry\n",
  );
  writeFixtureFile(
    path.join(
      root,
      "acp",
      "node_modules",
      "@agentclientprotocol",
      "claude-agent-acp",
      "package.json",
    ),
    JSON.stringify({ version: "0.116.0" }),
  );

  const runnerRoot = path.join(tempDir, "host-node");
  writeExecutable(
    path.join(runnerRoot, "bin", "node"),
    '#!/bin/sh\nif [ "$1" = "-e" ]; then\n  printf "%s" "0.116.0"\nelse\n  printf "%s" "@agentclientprotocol/codex-acp 2.13.0"\nfi\n',
  );

  return { root, runnerRoot };
}

function runBridgeValidation(functions, root, envOverrides, manifestOverrides = {}) {
  const manifest = {
    schema_version: 3,
    node_version: "24.24.0",
    codex_acp_version: "2.13.0",
    claude_acp_version: "0.116.0",
    claude_sdk_version: "0.3.337",
    platform: "linux",
    arch: "x64",
    ...manifestOverrides,
  };
  for (const [key, value] of Object.entries(manifestOverrides)) {
    if (value === undefined) delete manifest[key];
  }
  writeFixtureFile(
    path.join(root, "manifest.json"),
    `${JSON.stringify(manifest, null, 2)}\n`,
  );

  const result = spawnSync(
    "bash",
    ["-c", `${functions}\nbridge_runtime_valid "$1"`, "test", root],
    {
      encoding: "utf8",
      env: {
        ...process.env,
        OS_NAME: "Linux",
        NODE_CPU: "x64",
        NODE_VERSION: "24.24.0",
        CODEX_ACP_VERSION: "2.13.0",
        CODEX_ACP_PACKAGE: "@agentclientprotocol/codex-acp",
        CLAUDE_ACP_VERSION: "0.116.0",
        CLAUDE_ACP_PACKAGE: "@agentclientprotocol/claude-agent-acp",
        CLAUDE_SDK_VERSION: "0.3.337",
        NODE_TARGET: "linux-x64",
        HOST_NODE_TARGET: "linux-x64",
        ...envOverrides,
      },
    },
  );
  assert.equal(result.error, undefined);
  return result.status;
}

test("Windows npm ci omits the optional native packages it prunes anyway", () => {
  assert.equal(WINDOWS_NPM_CI_ARGS[0], "ci");
  assert.ok(WINDOWS_NPM_CI_ARGS.includes("--omit=dev"));
  assert.ok(WINDOWS_NPM_CI_ARGS.includes("--omit=optional"));
  assert.ok(!WINDOWS_NPM_CI_ARGS.includes("--include=optional"));
});

test("POSIX npm_args omits the optional native packages it prunes anyway", () => {
  const match = scriptSource.match(/npm_args=\(\n([\s\S]*?)\n {2}\)/);
  assert.ok(match, "npm_args array exists");
  const lines = match[1].split("\n").map((line) => line.trim());
  assert.ok(lines.includes("--omit=dev"));
  assert.ok(lines.includes("--omit=optional"));
  assert.ok(!lines.includes("--include=optional"));
});

test("bridge lock optional packages are exclusively pruned native binaries", () => {
  const lock = JSON.parse(
    fs.readFileSync(
      path.join(appRoot, "scripts", "codex-bridge-runtime", "package-lock.json"),
      "utf8",
    ),
  );
  const optionalPaths = Object.entries(lock.packages)
    .filter(([, entry]) => entry && entry.optional === true)
    .map(([key]) => key);
  assert.ok(optionalPaths.length > 0, "optional lock entries exist");
  for (const entryPath of optionalPaths) {
    const name = entryPath.split("node_modules/").pop();
    assert.match(
      name,
      /^(?:@openai\/codex-|@anthropic-ai\/claude-agent-sdk-)/,
      `optional package ${name} must stay a pruned native binary; if a needed non-native optional dependency is added, revisit --omit=optional`,
    );
  }
});

test("bridge_runtime_valid checks all manifest pins on native and cross paths", {
  skip: process.platform === "win32",
}, (t) => {
  const functions = extractBridgeValidationFunctions(scriptSource);
  const { root, runnerRoot } = makeBridgeFixture(t);

  const nativeEnv = { NPM_NODE_ROOT: runnerRoot };
  assert.equal(runBridgeValidation(functions, root, nativeEnv), 0);
  assert.notEqual(
    runBridgeValidation(functions, root, nativeEnv, { node_version: "24.0.0" }),
    0,
    "native cache must reject a stale manifest node_version",
  );
  assert.notEqual(
    runBridgeValidation(functions, root, nativeEnv, { claude_sdk_version: "0.0.1" }),
    0,
    "native cache must reject a stale manifest claude_sdk_version",
  );
  assert.notEqual(
    runBridgeValidation(functions, root, nativeEnv, { claude_sdk_version: undefined }),
    0,
    "native cache must reject a manifest missing claude_sdk_version",
  );

  const crossEnv = {
    NPM_NODE_ROOT: "",
    NODE_CPU: "arm64",
    NODE_TARGET: "linux-arm64",
    HOST_NODE_TARGET: "linux-x64",
  };
  assert.equal(
    runBridgeValidation(functions, root, crossEnv, { arch: "arm64" }),
    0,
  );
  assert.notEqual(
    runBridgeValidation(functions, root, crossEnv, {
      arch: "arm64",
      node_version: "24.0.0",
    }),
    0,
  );
  assert.notEqual(
    runBridgeValidation(functions, root, crossEnv, { arch: "x64" }),
    0,
    "cross cache still rejects a mismatched target arch",
  );
});
