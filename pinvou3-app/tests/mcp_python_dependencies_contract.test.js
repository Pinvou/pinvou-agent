const assert = require('assert');
const childProcess = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const root = path.resolve(__dirname, '..');
const read = (relative) => fs.readFileSync(path.join(root, relative), 'utf8');
const manifest = (id) => JSON.parse(read(`resources/mcp-servers/${id}/manifest.json`));

const expected = new Map([
  ['gongwen', { imports: ['docx', 'lxml'], wheels: 3 }],
  ['pptx', { imports: ['pptx', 'lxml', 'PIL', 'xlsxwriter'], wheels: 5 }],
]);

const reviewedWheelPins = new Map([
  ['python-docx', {
    version: '1.2.0',
    filename: 'python_docx-1.2.0-py3-none-any.whl',
    url: 'https://files.pythonhosted.org/packages/d0/00/1e03a4989fa5795da308cd774f05b704ace555a70f9bf9d3be057b680bcf/python_docx-1.2.0-py3-none-any.whl',
    sha256: '3fd478f3250fbbbfd3b94fe1e985955737c145627498896a8a6bf81f4baf66c7',
  }],
  ['python-pptx', {
    version: '1.0.2',
    filename: 'python_pptx-1.0.2-py3-none-any.whl',
    url: 'https://files.pythonhosted.org/packages/d9/4f/00be2196329ebbff56ce564aa94efb0fbc828d00de250b1980de1a34ab49/python_pptx-1.0.2-py3-none-any.whl',
    sha256: '160838e0b8565a8b1f67947675886e9fea18aa5e795db7ae531606d68e785cba',
  }],
  ['lxml', {
    version: '6.1.3',
    filename: 'lxml-6.1.3-cp313-cp313-win_amd64.whl',
    url: 'https://files.pythonhosted.org/packages/c0/28/e46a7702bd95e9043291f7c3539b6184cba66f96cea9936f20939b284eeb/lxml-6.1.3-cp313-cp313-win_amd64.whl',
    sha256: 'e477aca0bc0d19f3b4ae9e4f2a1cfd687c31bf772d78734910658186b40b2477',
  }],
  ['typing-extensions', {
    version: '4.16.0',
    filename: 'typing_extensions-4.16.0-py3-none-any.whl',
    url: 'https://files.pythonhosted.org/packages/49/d3/b8441a820a491ddfc024b0b0cf0393375b75ea13866d9c66727e54c2fc80/typing_extensions-4.16.0-py3-none-any.whl',
    sha256: '481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8',
  }],
  ['Pillow', {
    version: '13.0.0',
    filename: 'pillow-13.0.0-cp313-cp313-win_amd64.whl',
    url: 'https://files.pythonhosted.org/packages/d7/ed/1b16fb66a37e1b9e41370b93b2c614c7da761a5b2a41dc333f7af4639962/pillow-13.0.0-cp313-cp313-win_amd64.whl',
    sha256: '9dda0788a9932776a75d8bcc020076edc308ce2508b51f6739a45e3158b3fc42',
  }],
  ['XlsxWriter', {
    version: '3.3.0',
    filename: 'xlsxwriter-3.3.0-py3-none-any.whl',
    url: 'https://files.pythonhosted.org/packages/ce/9d/3d30eaaa7e06bdb6172f938b2661d64f8d899bdca54120384ecf3759488a/xlsxwriter-3.3.0-py3-none-any.whl',
    sha256: '5f04772d43281da5109af66f39b65153359a203e896847c416476e709b024469',
  }],
]);

const wheelByName = new Map();
for (const [id, contract] of expected) {
  const tool = manifest(id);
  const lock = tool.python_dependencies;
  assert.ok(lock, `${id}: python_dependencies is required`);
  assert.strictEqual(lock.schema_version, 1, `${id}: unsupported lock schema`);
  const target = lock.targets.find((item) => item.platform === 'windows-x64');
  assert.ok(target, `${id}: windows-x64 target is required`);
  assert.strictEqual(target.python, '3.13', `${id}: bundled Python ABI must be pinned`);
  assert.deepStrictEqual(target.imports, contract.imports, `${id}: import smoke list drifted`);
  assert.strictEqual(target.wheels.length, contract.wheels, `${id}: transitive wheel lock is incomplete`);

  for (const wheel of target.wheels) {
    assert.ok(wheel.name && wheel.version, `${id}: wheel identity is required`);
    assert.match(wheel.filename, /\.whl$/, `${id}: only wheel artifacts are allowed`);
    const url = new URL(wheel.url);
    assert.strictEqual(url.protocol, 'https:', `${id}: wheel URL must use HTTPS`);
    assert.strictEqual(url.hostname, 'files.pythonhosted.org', `${id}: wheel host is not trusted`);
    assert.strictEqual(path.posix.basename(url.pathname), wheel.filename, `${id}: URL filename mismatch`);
    assert.match(wheel.sha256, /^[0-9a-f]{64}$/, `${id}: SHA-256 must be pinned`);
    assert.deepStrictEqual(
      {
        version: wheel.version,
        filename: wheel.filename,
        url: wheel.url,
        sha256: wheel.sha256,
      },
      reviewedWheelPins.get(wheel.name),
      `${id}/${wheel.name}: reviewed wheel identity drifted`,
    );

    const prior = wheelByName.get(wheel.name);
    if (prior) {
      assert.deepStrictEqual(
        { version: wheel.version, sha256: wheel.sha256 },
        prior,
        `${wheel.name}: shared wheel cache identity drifted`,
      );
    } else {
      wheelByName.set(wheel.name, { version: wheel.version, sha256: wheel.sha256 });
    }
  }
}

const runnerPath = path.join(
  root,
  'src-tauri/resources/common/bundle/mcp-servers/python_dependency_runner.py',
);
assert.ok(fs.statSync(runnerPath).isFile(), 'managed Python MCP runner is missing');

const runnerFixture = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-python-runner-'));
try {
  const sitePackages = path.join(runnerFixture, 'managed site-packages');
  const serverDirectory = path.join(runnerFixture, 'server directory');
  const ambientDirectory = path.join(runnerFixture, 'ambient user site');
  const sentinel = path.join(runnerFixture, 'sitecustomize-ran');
  fs.mkdirSync(sitePackages, { recursive: true });
  fs.mkdirSync(serverDirectory, { recursive: true });
  fs.mkdirSync(ambientDirectory, { recursive: true });
  fs.writeFileSync(path.join(sitePackages, 'managed_dependency.py'), 'VALUE = "managed"\n');
  fs.writeFileSync(
    path.join(serverDirectory, 'managed_dependency.py'),
    'VALUE = "unverified-server-shadow"\n',
  );
  fs.writeFileSync(path.join(serverDirectory, 'sibling.py'), 'VALUE = "sibling"\n');
  fs.writeFileSync(path.join(ambientDirectory, 'ambient_dependency.py'), 'VALUE = "ambient"\n');
  fs.writeFileSync(
    path.join(ambientDirectory, 'sitecustomize.py'),
    `from pathlib import Path\nPath(${JSON.stringify(sentinel)}).write_text("executed")\n`,
  );
  const serverScript = path.join(serverDirectory, 'server.py');
  fs.writeFileSync(
    serverScript,
    [
      'import json, sys',
      'from managed_dependency import VALUE as dependency',
      'from sibling import VALUE as sibling',
      'try:',
      '    import ambient_dependency',
      '    ambient = ambient_dependency.VALUE',
      'except ModuleNotFoundError:',
      '    ambient = None',
      'print(json.dumps({"dependency": dependency, "sibling": sibling, "ambient": ambient, "args": sys.argv[1:]}))',
      '',
    ].join('\n'),
  );
  const python = process.env.PINVOU3_TEST_PYTHON || (process.platform === 'win32' ? 'python' : 'python3');
  const result = childProcess.spawnSync(
    python,
    ['-I', '-S', '-B', runnerPath, sitePackages, serverScript, 'forwarded'],
    {
      encoding: 'utf8',
      env: { ...process.env, PYTHONPATH: ambientDirectory, PYTHONUSERBASE: ambientDirectory },
    },
  );
  assert.ifError(result.error);
  assert.strictEqual(result.status, 0, result.stderr);
  assert.deepStrictEqual(JSON.parse(result.stdout.trim()), {
    dependency: 'managed',
    sibling: 'sibling',
    ambient: null,
    args: ['forwarded'],
  });
  assert.ok(!fs.existsSync(sentinel), 'ambient sitecustomize executed before the managed runner');
  assert.ok(
    !fs.existsSync(path.join(sitePackages, '__pycache__')) &&
      !fs.existsSync(path.join(serverDirectory, '__pycache__')),
    'managed runner wrote bytecode caches beside managed or server modules',
  );

  // The connector passes the relocated data directory as ONE scalar argv
  // entry, and a legal root may contain the path-list separator; splitting
  // the positional value used to corrupt connector imports (the directory
  // "data<sep>tools" on Windows is one root, not two). The scalar root must
  // pass through verbatim.
  const delimiterRoot = path.join(runnerFixture, `data${path.delimiter}tools`);
  const scalarServer = path.join(serverDirectory, 'server_scalar.py');
  fs.mkdirSync(delimiterRoot, { recursive: true });
  fs.writeFileSync(path.join(delimiterRoot, 'inert_scalar.py'), 'MARK = "scalar"\n');
  fs.writeFileSync(
    scalarServer,
    'import inert_scalar, json, sys\nprint(json.dumps({"scalar": inert_scalar.MARK, "args": sys.argv[1:]}))\n',
  );
  const scalarResult = childProcess.spawnSync(
    python,
    ['-I', '-S', '-B', runnerPath, delimiterRoot, scalarServer, 'forwarded'],
    { encoding: 'utf8' },
  );
  assert.ifError(scalarResult.error);
  assert.strictEqual(scalarResult.status, 0, scalarResult.stderr);
  assert.deepStrictEqual(JSON.parse(scalarResult.stdout.trim()), {
    scalar: 'scalar',
    args: ['forwarded'],
  });

  // Multi-root support exists only behind the explicit --dependency-roots
  // flag, whose blob carries every root and replaces the positional managed
  // directory (the pptx harness's split user/system installs).
  const alphaRoot = path.join(runnerFixture, 'alpha-root');
  const betaRoot = path.join(runnerFixture, 'beta-root');
  fs.mkdirSync(alphaRoot, { recursive: true });
  fs.mkdirSync(betaRoot, { recursive: true });
  fs.writeFileSync(path.join(alphaRoot, 'inert_alpha.py'), 'X = 1\n');
  fs.writeFileSync(path.join(betaRoot, 'inert_beta.py'), 'Y = 2\n');
  const multiServer = path.join(serverDirectory, 'server_multi.py');
  fs.writeFileSync(
    multiServer,
    'import inert_alpha, inert_beta, json\nprint(json.dumps({"a": inert_alpha.X, "b": inert_beta.Y}))\n',
  );
  const multiResult = childProcess.spawnSync(
    python,
    ['-I', '-S', '-B', runnerPath, '--dependency-roots', `${alphaRoot}${path.delimiter}${betaRoot}`, multiServer],
    { encoding: 'utf8' },
  );
  assert.ifError(multiResult.error);
  assert.strictEqual(multiResult.status, 0, multiResult.stderr);
  assert.deepStrictEqual(JSON.parse(multiResult.stdout.trim()), { a: 1, b: 2 });
} finally {
  fs.rmSync(runnerFixture, { recursive: true, force: true });
}

// Source pins: the positional managed root must never be path-split, and the
// split must stay confined to the explicit flag branch.
assert.ok(
  !/site_packages\.split\(os\.pathsep\)/.test(fs.readFileSync(runnerPath, 'utf8')),
  'the runner must not path-split the scalar managed root argument',
);
const runnerSource = fs.readFileSync(runnerPath, 'utf8');
assert.match(
  runnerSource,
  /arguments\[1\]\.split\(os\.pathsep\)/,
  'the pathsep split must exist only inside the explicit --dependency-roots flag branch',
);
assert.match(
  runnerSource,
  /arguments\[0\] == "--dependency-roots"/,
  'multi-root support must be opt-in through the explicit --dependency-roots flag',
);
assert.match(
  runnerSource,
  /dependency_roots = \[arguments\[0\]\]/,
  'the positional managed root must be carried verbatim as a single root',
);

// The pptx harness exercises the flag form for its split user/system roots.
const pptxHarness = fs.readFileSync(
  path.join(root, 'resources/mcp-servers/pptx/test_make_pptx.py'),
  'utf8',
);
assert.match(
  pptxHarness,
  /"--dependency-roots", os\.pathsep\.join\(dep_roots\)/,
  'the pptx harness must pass its multi-root set through the explicit --dependency-roots flag',
);

const runtimeBundle = [
  read('src-tauri/src/features/runtime_bundle/platform/mod.rs'),
  read('src-tauri/src/features/runtime_bundle/platform/extraction.rs'),
].join('\n');
assert.match(runtimeBundle, /python_dependency_runner\.py/, 'runner is not embedded into the runtime bundle');
const repairIndex = runtimeBundle.indexOf('.repair_installed_python_tools()');
const refreshIndex = runtimeBundle.indexOf('self.ensure_builtin_mcp_servers()');
assert.ok(repairIndex >= 0, 'legacy managed Python installs are not repaired at startup');
assert.ok(refreshIndex >= 0, 'builtin mcp servers are not refreshed at startup');
assert.ok(repairIndex < refreshIndex, 'legacy repair must finish before engines consume mcp.json');

const marketplace = [
  read('src-tauri/src/features/marketplace/mod.rs'),
  read('src-tauri/src/features/marketplace/connectors.rs'),
].join('\n');
assert.match(
  marketplace,
  /is missing the Windows Python dependency lock/,
  'Windows lock failure must be explicit',
);
assert.match(marketplace, /bundle_mcp_python_runner/, 'managed environment is not wired into MCP launch');
assert.match(
  marketplace,
  /Python MCP dependency runner is missing/,
  'a missing managed runner must fail before registration',
);
assert.match(marketplace, /"-I"\.to_string\(\)/, 'managed runner must ignore ambient Python state');
assert.match(marketplace, /"-S"\.to_string\(\)/, 'managed runner must disable automatic site loading');
assert.match(marketplace, /"-B"\.to_string\(\)/, 'managed runner must disable bytecode writes');
assert.match(marketplace, /MARKETPLACE_TRANSACTION_LOCK/, 'marketplace state mutations need one lock domain');
assert.match(marketplace, /state-transaction\.json/, 'cross-file updates need restart recovery');
assert.match(marketplace, /prune_from_committed_state/, 'environment pruning must use committed liveness');
assert.match(
  marketplace,
  /prune Python dependencies after repair failed/,
  'restart repair must not fail when only unused-cache cleanup is blocked',
);

const pythonDependencies = read('src-tauri/src/features/marketplace/python_dependencies.rs');
assert.match(
  pythonDependencies,
  /output_with_timeout_and_kill_tree/,
  'Python ABI/import probes need bounded capture and process-tree termination',
);
assert.match(pythonDependencies, /Duration::from_secs\(30\)/, 'Python probes need a 30s timeout');
assert.match(
  pythonDependencies,
  /persist_verified_download_with_sync/,
  'partial wheel writes must delegate to the shared skeleton whose PartGuard RAII-cleans staging on failure',
);
assert.match(
  pythonDependencies,
  /cleanup_stale_install_artifacts/,
  'restart and prune must recover stale install artifacts',
);
assert.match(
  pythonDependencies,
  /is_staging_environment_name/,
  'staging cleanup needs a strict name contract',
);
assert.match(
  pythonDependencies,
  /is_partial_wheel_name/,
  'partial wheel cleanup needs a strict name contract',
);

const pathsSource = read('src-tauri/src/platform/paths.rs');
assert.match(pathsSource, /managed_python_command/, 'locked dependencies need a dedicated Python resolver');
assert.match(pathsSource, /bundled_python_path/, 'Windows locked dependencies must use bundled Python');

console.log('mcp python dependency contract: ok');
