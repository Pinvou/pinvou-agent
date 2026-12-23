import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import postcss from 'postcss';
import tailwindcss from 'tailwindcss';

import { auditDistCss, auditDistPresenceProblems, auditSource, runAudit } from '../scripts/audit-compat.mjs';
import { staticRuntimeScripts } from '../vite.config.mjs';

// WebView compatibility contract: the desktop minimum is macOS 11
// (WKWebView = Safari 14.0). scripts/audit-compat.mjs parses every
// verbatim-copied runtime script and HTML inline script at the Safari 14
// syntax ceiling and flags post-14 runtime APIs (guarded calls may carry a
// `safari14-ok` line marker), and scans built dist assets: JS chunks for the
// same parse/API violations, CSS for the `inset:` shorthand that only the
// build's target-aware lightningcss pass expands to physical properties.
// `npm run audit:compat` runs the full audit after a build; the tests below
// pin both the always-available layers and the dist-CSS scan via fixtures.
const testRoot = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(testRoot, '..');
const readSrc = (...parts) => fs.readFileSync(path.join(appRoot, 'src', ...parts), 'utf8');
// Non-existent dist paths keep the tests hermetic: they must pass in CI
// without a prior build and must not depend on a developer's stale dist —
// including the relay web dist, which runAudit scans whenever it exists on
// disk (the default resolves the real one).
const noDesktopDist = path.join(appRoot, '.compat-test-no-dist');
const noWebDist = path.join(appRoot, '.compat-test-no-web-dist');
const hermeticAudit = (options = {}) => runAudit({ distDir: noDesktopDist, webDistDir: noWebDist, ...options });
const { browserslistToTargets, transform: transformCss } = createRequire(import.meta.url)('lightningcss');
const minify = (css) => transformCss({
  filename: 'main.css',
  code: Buffer.from(css),
  targets: browserslistToTargets(['safari 14']),
  minify: true,
}).code.toString();

test('guarded API lines keep LF offsets across CRLF and Unicode separators', () => {
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-lines-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'));
    fs.writeFileSync(path.join(distDir, 'assets', 'guarded.js'), [
      'const label = "😀\u2028continued"; structuredClone({}); // safari14-ok',
      'structuredClone({});',
      '[1].findLast(value => value);',
    ].join('\r\n'));
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 2, JSON.stringify(violations));
    assert.match(violations[0], /^dist:guarded\.js:2: structuredClone/);
    assert.match(violations[1], /^dist:guarded\.js:3: \.findLast\(\)/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('static runtime scripts and HTML inline scripts stay within the Safari 14 baseline', () => {
  assert.deepEqual(hermeticAudit(), []);
});

test('legacy polyfills load before app modules in every entry', () => {
  const entries = [
    ['index.html', /app\/main\.jsx/],
    ['reader.html', /app\/reader-main\.jsx/],
    ['pet.html', /app\/pet-main\.jsx/],
  ];
  for (const [entry, ...anchors] of entries) {
    const html = readSrc(entry);
    const polyfill = html.search(/legacy-polyfills\.js/);
    assert.ok(polyfill > 0, `${entry} must load shared/legacy-polyfills.js`);
    for (const anchor of anchors) {
      const at = html.search(anchor);
      assert.ok(at > polyfill, `${entry}: legacy-polyfills.js must precede ${anchor}`);
    }
  }
});

test('vendored browser runtimes stay retired and the polyfill ships as a static script', () => {
  assert.ok(staticRuntimeScripts.has('shared/legacy-polyfills.js'));
  assert.ok(!staticRuntimeScripts.has('vendor/tailwind.js'));
  assert.ok(!staticRuntimeScripts.has('vendor/marked.min.js'));
  assert.ok(!staticRuntimeScripts.has('vendor/purify.min.js'));
  assert.ok(!fs.existsSync(path.join(appRoot, 'src/vendor/marked.min.js')));
  assert.ok(!fs.existsSync(path.join(appRoot, 'src/vendor/purify.min.js')));
  assert.ok(!fs.existsSync(path.join(appRoot, 'src/vendor/tailwind.js')));
  // The retired vendor scripts must not be reintroduced through index.html
  // either — a stray tag would 404 on every startup.
  assert.ok(!/vendor\/marked\.min\.js/.test(readSrc('index.html')));
  assert.ok(!/vendor\/purify\.min\.js/.test(readSrc('index.html')));
  for (const entry of ['index.html', 'reader.html']) {
    assert.ok(!/vendor\/tailwind\.js/.test(readSrc(entry)));
    assert.ok(!/tailwind\.config/.test(readSrc(entry)));
  }
});

test('the auditor flags violations under minifier-shaped syntax (complete walker contract)', () => {
  // Adversarial fixtures in the exact shapes a minifier emits for dist
  // chunks: sequence expressions, parameter default/pattern positions, and
  // RegExp constructor calls. An earlier hand-maintained child-key table
  // skipped these node types entirely, so a lookbehind hidden behind `(0, ...)`
  // sailed through the audit. Every fixture below MUST be reported.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-adv-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'adv.js'), [
      'const x = (0, /(?<=a)b/);',
      'function f(y = /(?<=a)b/) {}',
      'new RegExp("(?<=a)b");',
      'new RegExp(src, "v");',
      'const z = (arr.findLast(n => n), 1);',
      'function g(w = [1, 2].findLastIndex(() => 0)) {}',
      'const s = (0, structuredClone({}));',
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    const expected = [
      [1, 'lookbehind assertion'],
      [2, 'lookbehind assertion'],
      [3, 'lookbehind assertion'],
      [4, 'regex flag "v"'],
      [5, '.findLast() invocation'],
      [6, '.findLastIndex() invocation'],
      [7, 'structuredClone'],
    ];
    for (const [line, needle] of expected) {
      assert.ok(
        violations.some(v => v.startsWith(`dist:adv.js:${line}:`) && v.includes(needle)),
        `line ${line} must be reported (${needle}); got: ${JSON.stringify(violations)}`,
      );
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('build-time tailwind emits inset utilities as physical properties for Safari 14.0', async () => {
  const result = await postcss([
    tailwindcss({
      content: [{ raw: '<div class="fixed inset-0"></div>', extension: 'html' }],
      corePlugins: { preflight: false },
    }),
  ]).process('@tailwind utilities;', { from: undefined });
  const compiled = transformCss({
    filename: 'tailwind.css',
    code: Buffer.from(result.css),
    targets: browserslistToTargets(['safari 14']),
    minify: true,
  }).code.toString();
  assert.match(compiled, /\.inset-0\{top:0;bottom:0;left:0;right:0\}/);
  assert.doesNotMatch(compiled, /\binset:0/);
});

test('the auditor flags inset shorthand that survives into dist CSS (Safari 14.0 contract)', () => {
  // The compiled-CSS layer guards the other half of the contract above: the
  // physical-property output depends on vite's `target/cssTarget: 'safari14'`
  // reaching the lightningcss minify pass, and a config change there is
  // silent. The audit therefore fails on the shorthand in the built artifact
  // itself. Fixtures cover the shapes that must and must not be reported:
  // Tailwind's raw JIT output (`inset:0px`), the expanded physical form, the
  // unrelated clip-path `inset()` function, and the real minified output of
  // Tailwind's `--tw-ring-inset` custom property / `.ring-inset` class name,
  // which must not phantom-match as shorthand declarations.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-css-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '.overlay{position:fixed;inset:0px;z-index:50}',
      '.ok{position:fixed;top:0;bottom:0;left:0;right:0}',
      '.shape{clip-path:inset(50%)}',
      '*{--tw-numeric-fraction: ;--tw-ring-inset: ;--tw-ring-offset-width:0px}',
      '.ring-inset{--tw-ring-inset:inset}',
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 1, `exactly the surviving shorthand must be reported; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /^dist:main\.css:1: inset shorthand survives the build/);
    assert.match(violations[0], /inset:0px/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the inset scan runs over the stripped copy, not the raw text', () => {
  // The inset regex used to run over the raw stylesheet: a `content` string
  // or license comment quoting `;inset:` flagged a declaration browsers
  // never see (probed round-5, same false-positive class the context walk
  // fixed for @layer). The scan now shares the stripped copy with the walk;
  // the 1:1 offset invariant keeps the excerpt and line attribution exact.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-inset-scan-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      'a{content:"a;inset:0"}b{c:d}',
      '/*;inset:0 license header*/c{d:e}',
      'd{background:url( ;inset:0 )}',
      'e{inset:0}',
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 1, `only the real declaration must fire; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /^dist:main\.css:4: inset shorthand survives the build/);
    assert.match(violations[0], /inset:0/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the auditor flags @layer blocks that survive into dist CSS (Safari 14.0 contract)', () => {
  // Cascade layers ship in Safari 15.4+ and lightningcss does not flatten
  // them at cssTarget safari14: a Tailwind 4 build puts most of its output
  // inside @layer blocks and the macOS 11 / Safari 14.0 floor renders
  // unstyled (the Tailwind 4 deps-bump audit verdict). The auditor fails on any survivor in
  // the built artifact; other at-rules must not phantom-match.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-layer-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@layer base{*{box-sizing:border-box}}',
      '@media (min-width:640px){.ok{display:block}}',
      '@keyframes spin{to{transform:rotate(360deg)}}',
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 1, `exactly the surviving @layer must be reported; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /^dist:main\.css:1: @layer survives the build/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the auditor flags anonymous, statement, and import-layer survivors too', () => {
  // The `@layer` substring cannot see the import form: `@import url(…)
  // layer(nav);` creates cascade layers without containing `@layer`. Pin the
  // anonymous and statement forms alongside it. The import clause is parsed
  // after the URL token: the bare anonymous `layer` clause and a clause
  // after `supports()` must fire in any position, while `layer(` inside the
  // import URL (or outside any @import) must not.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-layer-forms-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@layer{*{box-sizing:border-box}}',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const anonymous = hermeticAudit({ distDir });
    assert.equal(anonymous.length, 1, `exactly the anonymous layer must be reported; got: ${JSON.stringify(anonymous)}`);
    assert.match(anonymous[0], /^dist:main\.css:1: @layer survives the build/);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@layer;',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const anonymousStatement = hermeticAudit({ distDir });
    assert.equal(anonymousStatement.length, 1, `exactly the anonymous statement must be reported; got: ${JSON.stringify(anonymousStatement)}`);
    assert.match(anonymousStatement[0], /^dist:main\.css:1: @layer survives the build/);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@layer base, utilities;',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const statement = hermeticAudit({ distDir });
    assert.equal(statement.length, 1, `exactly the layer statement must be reported; got: ${JSON.stringify(statement)}`);
    assert.match(statement[0], /^dist:main\.css:1: @layer survives the build/);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./theme.css") layer(nav);',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const importLayer = hermeticAudit({ distDir });
    assert.equal(importLayer.length, 1, `exactly the import layer must be reported; got: ${JSON.stringify(importLayer)}`);
    assert.match(importLayer[0], /^dist:main\.css:1: @import layer survives the build/);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./a.css") layer;',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const anonymousClause = hermeticAudit({ distDir });
    assert.equal(anonymousClause.length, 1, `exactly the anonymous import clause must be reported; got: ${JSON.stringify(anonymousClause)}`);
    assert.match(anonymousClause[0], /^dist:main\.css:1: @import layer survives the build/);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./a.css") supports(display: grid) layer;',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const supportsClause = hermeticAudit({ distDir });
    assert.equal(supportsClause.length, 1, `the layer clause after supports() must be reported; got: ${JSON.stringify(supportsClause)}`);

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./layer(v2).css");',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    assert.deepEqual(hermeticAudit({ distDir }), [], 'layer( inside an import URL must not fire');

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./theme layer(v2).css");',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    assert.deepEqual(hermeticAudit({ distDir }), [], 'layer clause tokens inside the import URL must not fire');

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '.ok{background:url("./layer(v2).png")}',
    ].join('\n'));
    assert.deepEqual(hermeticAudit({ distDir }), [], 'layer( outside @import must not fire');
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the layer scan is case-insensitive, string-aware, and blind to comments and strings', () => {
  // CSS at-keywords are ASCII case-insensitive, so `@LAYER` and a `LAYER`
  // import clause create real layers. An unquoted url() token may contain
  // `;` (data URLs), which must not truncate the prelude capture before the
  // clause. Comments (`/*! … */` license headers survive minification) and
  // quoted strings (a `content` value may quote at-rule syntax) cannot
  // create layers and must not fail the build.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-layer-hard-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'upper.css'), '@LAYER base{*{box-sizing:border-box}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'upper-import.css'), '@IMPORT URL("./u.css") LAYER;');
    fs.writeFileSync(path.join(distDir, 'assets', 'semicolon-url.css'), '@import url(data:text/css;base64,QGxheWVy) layer;');
    fs.writeFileSync(path.join(distDir, 'assets', 'quoted-semicolon-anon.css'), '@import url("https://example.com/a.css?v=1;v2=2") layer;');
    fs.writeFileSync(path.join(distDir, 'assets', 'quoted-semicolon-named.css'), '@import url("https://example.com/a.css?v=1;v2=2") layer(nav);');
    fs.writeFileSync(path.join(distDir, 'assets', 'string-semicolon-named.css'), '@import "a.css;x" layer(nav);');
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 6, `all six layer shapes must be reported; got: ${JSON.stringify(violations)}`);
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      [
        'quoted-semicolon-anon.css',
        'quoted-semicolon-named.css',
        'semicolon-url.css',
        'string-semicolon-named.css',
        'upper-import.css',
        'upper.css',
      ],
      'each fixture file must be reported exactly once',
    );
    assert.match(violations.find((violation) => violation.includes('upper.css')), / @layer survives the build/);
    for (const file of ['upper-import.css', 'semicolon-url.css', 'quoted-semicolon-anon.css', 'quoted-semicolon-named.css', 'string-semicolon-named.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), / @import layer survives the build/, `${file} must be an import-layer violation`);
    }

    fs.rmSync(path.join(distDir, 'assets'), { recursive: true, force: true });
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'licensed.css'), [
      '/*! derived from the @layer utilities documentation */',
      '.ok{color:red}',
    ].join('\n'));
    fs.writeFileSync(path.join(distDir, 'assets', 'content-strings.css'), [
      '.a:before{content:"@layer base"}',
      '.b:after{content:"@import url(a) layer;"}',
      '.c{background:url("./layer(v2).png")}',
    ].join('\n'));
    assert.deepEqual(
      hermeticAudit({ distDir }),
      [],
      'comments and quoted strings must not fail the audit',
    );
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the auditor flags @layer behind an unquoted url token the minifier emits', () => {
  // lightningcss drops url quotes whenever the value needs no escaping, so a
  // quoted source url ships UNQUOTED in dist and a `/*` inside it is token
  // content, not a comment opener. Pin the real minifier output: the genuine
  // `@layer` behind that url must still be reported even though the quoted
  // source form contains no scanner-visible `/*` outside the string.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-url-comment-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    const compiled = transformCss({
      filename: 'main.css',
      code: Buffer.from('a{background:url("https://example.com/a/*b.png")}@layer demo{b{color:red}}'),
      targets: browserslistToTargets(['safari 14']),
      minify: true,
    }).code.toString();
    assert.match(compiled, /url\(https:\/\/example\.com\/a\/\*b\.png\)/, 'minifier fixture must emit the unquoted url');
    assert.match(compiled, /@layer demo/, 'minifier fixture must keep the real layer');
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), compiled);
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 1, `exactly the real layer must be reported; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /^dist:main\.css:1: @layer survives the build/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('unquoted url() bodies neither hide nor invent layer violations', () => {
  // A `/*` inside a valid unquoted url() token is token content: it must not
  // strip the remainder of the stylesheet (a real @layer behind it stays
  // reported), while an `@layer` substring inside a token body must not
  // phantom-match. A `url(` inside a comment stays comment text. All
  // fixtures share one audit pass (a full runAudit re-parses every static
  // runtime script), partitioned per file below.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-url-body-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(
      path.join(distDir, 'assets', 'layer-behind.css'),
      'a{background:url(https://example.com/a/*b.png)}@layer demo{b{color:red}}',
    );
    fs.writeFileSync(path.join(distDir, 'assets', 'inert.css'), [
      '.ok{background:url(/@layer-demo.png)}',
      'a{background:url(data:text/css;base64,QGxheWVy)}',
    ].join('\n'));
    fs.writeFileSync(path.join(distDir, 'assets', 'comment-url.css'), '/*! url(https://x/*y ) */@layer a{b{color:red}}');
    const violations = hermeticAudit({ distDir });
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      ['comment-url.css', 'layer-behind.css'],
      `exactly the two real layers must be reported; got: ${JSON.stringify(violations)}`,
    );
    for (const file of ['comment-url.css', 'layer-behind.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), /^dist:[^:]+:1: @layer survives the build/);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('a closed nested selector compound must not poison sibling layer detection', () => {
  // This fixture guards the context walk introduced by this PR, not a defect
  // that existed before it: the previous scanner had no context walk at all
  // and matched every `@layer` substring, so it reported this layer too and
  // this test passes unchanged against the base script. The hazard is
  // specific to the walk: reading `.--x:` inside a style-rule body as a
  // custom-property opener makes the nested compound's block open as a
  // non-rule frame, and the parent's marker would then survive the close and
  // suppress a later sibling `@layer`. The fix is at the ident level — a
  // `--`-prefixed ident only opens a custom property when it starts at a
  // declaration position — so the control case (a plain nested rule) and the
  // custom-property VALUE case in the next test both stay correct.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-nested-frame-'));
  try {
    const assetsDir = path.join(distDir, 'assets');
    fs.mkdirSync(assetsDir, { recursive: true });
    fs.writeFileSync(
      path.join(assetsDir, 'poisoned.css'),
      'a{.--x:hover{color:red}@layer real{b{color:red}}}',
    );
    fs.writeFileSync(
      path.join(assetsDir, 'control.css'),
      'a{b{color:red}@layer real{b{color:red}}}',
    );
    const violations = auditDistCss(assetsDir);
    const names = violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b));
    assert.deepEqual(
      names,
      ['control.css', 'poisoned.css'],
      `both sibling layers must fire; got: ${JSON.stringify(violations)}`,
    );
    // Kind pin: auditDistCss can only emit @layer violations for these
    // fixtures today, but naming the kind keeps the guard honest if the
    // violation surface ever grows.
    for (const violation of violations) {
      assert.match(violation, /@layer survives the build/, `expected a @layer violation kind: ${violation}`);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the import-prelude scan stays linear on an unterminated prelude', { timeout: 20000 }, () => {
  // Two shapes, both bounded by wall clock:
  // 1. The terminated `@import url(a)… layer;` prelude. This shape is linear
  //    in every implementation, so it does NOT discriminate — it only keeps a
  //    backtracking capture regex from returning.
  // 2. Many at-rule-position `@import` tokens with no `;` anywhere. Without
  //    the cursor that advances past each consumed prelude, every token
  //    re-reads the rest of the stylesheet: this is the shape that actually
  //    regressed (a single-pass reader without the cursor takes tens of
  //    seconds at 72 KB, and the base scanner — which jumped its regex
  //    lastIndex — takes single-digit milliseconds). Timed via auditDistCss
  //    because a full runAudit adds seconds of static-script parsing noise.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-perf-'));
  try {
    const assetsDir = path.join(distDir, 'assets');
    fs.mkdirSync(assetsDir, { recursive: true });

    fs.writeFileSync(path.join(assetsDir, 'main.css'), `@import ${'url(a)'.repeat(20000)} layer;`);
    let started = Date.now();
    const violations = auditDistCss(assetsDir);
    let elapsed = Date.now() - started;
    assert.equal(violations.length, 1, `the trailing layer clause must fire; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /@import layer survives the build/);
    assert.ok(elapsed < 2000, `the audit must stay linear; took ${elapsed}ms`);

    // Unterminated: every `@import` sits at a rule-start byte and no `;`
    // exists, so each prelude consumes to EOF. Sized so the reverted
    // per-candidate rescan (measured ~6.3 s at 8k repeats) fails this bound
    // by a wide margin on a fast CI host too — at 8k the mutant measured
    // only ~3x over the bound, which a faster host can absorb.
    fs.writeFileSync(path.join(assetsDir, 'main.css'), '@import }'.repeat(24000));
    started = Date.now();
    const unterminated = auditDistCss(assetsDir);
    elapsed = Date.now() - started;
    assert.deepEqual(unterminated, [], 'an unterminated prelude can never carry a layer clause');
    assert.ok(elapsed < 2000, `the unterminated-prelude scan must stay linear; took ${elapsed}ms`);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the per-violation line lookup stays off the quadratic prefix scan', { timeout: 120000 }, () => {
  // Thousands of `inset:` violations on ONE line: the per-violation
  // lineOfOffset(code, offset) lookup re-scans the source prefix per match
  // (quadratic — seconds at this size), while the shared indexedLineNumber
  // index is linear (tens of milliseconds). Timed via auditDistCss like the
  // import-prelude pin above; no other scan in the file is sensitive to this
  // shape, so the wall clock is what discriminates. Round-8 resized the
  // fixture 32k -> 100k violations: the round-8 host measured the reverted
  // scan at only ~3.4x over the 1000 ms bound at 32k, thin enough for a
  // fast CI core to slip under; at 100k the reverted scan fails by >10x
  // while the pass side stays in the tens-of-milliseconds range.
  const count = 100_000;
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-line-'));
  try {
    const assetsDir = path.join(distDir, 'assets');
    fs.mkdirSync(assetsDir, { recursive: true });
    fs.writeFileSync(path.join(assetsDir, 'main.css'), 'a{;inset:0}'.repeat(count));
    const started = Date.now();
    const violations = auditDistCss(assetsDir);
    const elapsed = Date.now() - started;
    assert.equal(
      violations.length,
      count,
      `every inset shorthand must fire; got ${violations.length}`,
    );
    // 1000 ms vs a ~30-100 ms actual keeps a >10x pass-side margin while the
    // reverted quadratic prefix scan fails by >10x at this size — the fail
    // side is what must discriminate on a fast CI host too.
    assert.ok(elapsed < 1000, `the line lookup must stay linear; took ${elapsed}ms`);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('the audit fails closed when a dist layer is absent or empty', () => {
  // The presence guards are the CLI's only defense against green-lighting an
  // audit whose dist layers were never produced: every layer runAudit scans
  // conditionally (desktop assets/CSS, desktop startup bundles, web dist
  // index/CSS/startup bundles) must produce an explicit problem here.
  const emptyDist = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-empty-'));
  try {
    const problems = auditDistPresenceProblems({ desktopDist: emptyDist, webDist: emptyDist });
    assert.deepEqual(
      problems.map((problem) => problem.replace(/^audit-compat: /, '')),
      [
        'dist/assets not found — run `npm run build:ui` first',
        'no startup bundles found in dist/startup — run `npm run build:ui` first',
        'no web dist found under remote-control-relay/web/dist — run `npm run build:web` first',
      ],
    );

    // A desktop dist with assets but no CSS must fail the CSS layer, and a
    // web dist with an index.html but no CSS/startup layers must fail both
    // web layers.
    fs.mkdirSync(path.join(emptyDist, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(emptyDist, 'assets', 'main.js'), 'void 0;\n');
    fs.writeFileSync(path.join(emptyDist, 'index.html'), '<html></html>\n');
    const shallowProblems = auditDistPresenceProblems({ desktopDist: emptyDist, webDist: emptyDist });
    assert.ok(
      shallowProblems.some((problem) => problem.includes('no CSS assets found in dist/assets')),
      `desktop CSS layer must be flagged; got: ${JSON.stringify(shallowProblems)}`,
    );
    assert.ok(
      shallowProblems.some((problem) => problem.includes('no CSS assets found in the web dist')),
      `web CSS layer must be flagged; got: ${JSON.stringify(shallowProblems)}`,
    );
    assert.ok(
      shallowProblems.some((problem) => problem.includes('no startup bundles found in the web dist')),
      `web startup layer must be flagged; got: ${JSON.stringify(shallowProblems)}`,
    );
    assert.ok(
      !shallowProblems.some((problem) => problem.includes('dist/assets not found')),
      'present desktop assets dir must not be flagged',
    );
    assert.ok(
      !shallowProblems.some((problem) => problem.includes('no web dist found')),
      'present web index.html must not be flagged',
    );

    // Filling every layer clears all problems — the guard set is exhaustive.
    fs.writeFileSync(path.join(emptyDist, 'assets', 'main.css'), '.ok{color:red}\n');
    fs.mkdirSync(path.join(emptyDist, 'startup'), { recursive: true });
    fs.writeFileSync(path.join(emptyDist, 'startup', 'classic.js'), 'void 0;\n');
    assert.deepEqual(
      auditDistPresenceProblems({ desktopDist: emptyDist, webDist: emptyDist }),
      [],
    );
  } finally {
    fs.rmSync(emptyDist, { recursive: true, force: true });
  }
});

test('the url() lexer keeps 1:1 offsets and value positions never fire', () => {
  // Three pins over the shared stripper and scan, each discriminating a
  // specific mutation:
  // 1. at-rule position: `@layer` inside a declaration value (an svg-url()
  //    function value's data token) is not an at-rule and must not fire.
  //    An earlier draft pinned the opposite — "must fire" — as a lexer
  //    ident-boundary discriminator, but that contract pinned a false
  //    positive: a declaration value never hosts an at-rule, so verdict
  //    correctness is owned by the rule-start/context check, not by how
  //    much of the value the lexer blanks.
  // 2. import URL peel: `url(…)layer(…)` with no whitespace before the clause
  //    must fire — the fallback `(?:^|\s)layer` cannot see `)layer(`, so only
  //    the explicit URL-token peel makes "clause in any position" true.
  // 3. offset attribution: whitespace after `url(` must not be double-counted
  //    (padded from the body start, not from `url(`), or the masked copy
  //    drifts against the original and the violation's line number moves.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-lexer-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), '.i{mask-image:svg-url(data:@layer x{})}\n');
    assert.deepEqual(
      hermeticAudit({ distDir }),
      [],
      'an @layer token inside a declaration value must not fire',
    );

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@import url("./a.css")layer(nav);',
      '@media (min-width:640px){.ok{display:block}}',
    ].join('\n'));
    const noSpaceClause = hermeticAudit({ distDir });
    assert.equal(noSpaceClause.length, 1, `the import layer clause with no whitespace before it must fire; got: ${JSON.stringify(noSpaceClause)}`);
    assert.match(noSpaceClause[0], /^dist:main\.css:1: @import layer survives the build/);

    // Whitespace inside the url() token + `@layer` as the first token of the
    // next line followed by its own newline: a double-counted pad shifts the
    // match index past line 2's newline and reports line 3.
    const drifted = 'a{background:url(        x)}\n@layer\ndemo{b{color:red}}\n';
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), drifted);
    const trueLine = drifted.split('\n').findIndex((line) => /@layer/i.test(line)) + 1;
    const attributed = hermeticAudit({ distDir });
    assert.equal(attributed.length, 1, `exactly the surviving @layer must be reported; got: ${JSON.stringify(attributed)}`);
    assert.match(attributed[0], new RegExp(`^dist:main\\.css:${trueLine}: @layer survives the build`), 'line attribution must survive whitespace inside url() tokens');

    // Newlines INSIDE the url() body are the same 1:1-offset contract: a
    // body padded from `url(` instead of the body start shifts every later
    // offset by the padding width and misattributes the next violation.
    // The body whitespace run is wide enough that the reverted padding
    // shifts the match across the `@layer` line's newline (with a 2-space
    // body the drift could never cross it and the mutant stayed green,
    // probed round-5).
    const multiline = `a{background:url(\n${' '.repeat(48)}\n)}\n@layer demo{b{color:red}}\n`;
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), multiline);
    const multilineTrueLine = multiline.split('\n').findIndex((line) => /@layer/i.test(line)) + 1;
    const multilineAttributed = hermeticAudit({ distDir });
    assert.equal(multilineAttributed.length, 1, `exactly the surviving @layer must be reported; got: ${JSON.stringify(multilineAttributed)}`);
    assert.match(multilineAttributed[0], new RegExp(`^dist:main\\.css:${multilineTrueLine}: @layer survives the build`), 'line attribution must survive newlines inside url() bodies');
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('escaped idents neither mask a real layer nor fire as one', () => {
  // Default-state CSS escapes are one token character: `.foo\"bar` is the
  // ident `foo"bar` (single-quoted ident `foo'bar` alike), so the escaped
  // quote must not open a string that blanks the rest of the stylesheet —
  // the previous scanner hid the real `@layer` behind it and returned
  // clean. Symmetrically, a bare `@layer` substring outside a rule-start
  // position is not an at-rule: `.\@layer` is a class selector,
  // `a{--token:@layer}` a custom-property value, and `@layered`/`@layering`
  // idents — none may fail the audit. The real layer after an escaped
  // selector must still be reported.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-escape-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'double-quote-ident.css'), '.foo\\"bar{color:red}@layer demo{b{color:red}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'single-quote-ident.css'), ".a\\'b{color:red}@layer demo{b{color:red}}");
    // Hex escapes decode to the same token characters: `\40` is `@`, so
    // `.\40layer` is an ident containing "layer" and `a{p:\40 layer x}` a
    // declaration value — neither may fire on its own, and a real layer
    // behind the value form still does.
    fs.writeFileSync(path.join(distDir, 'assets', 'hex-ident.css'), '.\\40layer{color:red}');
    fs.writeFileSync(path.join(distDir, 'assets', 'hex-value.css'), 'a{p:\\40 layer x}@layer demo{b{color:red}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'escaped-class.css'), '.\\@layer{color:red}');
    fs.writeFileSync(path.join(distDir, 'assets', 'custom-prop.css'), 'a{--token:@layer}');
    fs.writeFileSync(path.join(distDir, 'assets', 'layer-idents.css'), '@layered x{color:red}@layering y{color:red}');
    const violations = hermeticAudit({ distDir });
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      ['double-quote-ident.css', 'hex-value.css', 'single-quote-ident.css'],
      `exactly the real layers behind escaped idents must be reported; got: ${JSON.stringify(violations)}`,
    );
    for (const file of ['double-quote-ident.css', 'single-quote-ident.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), /^dist:[^:]+:1: @layer survives the build/);
    }

    fs.rmSync(path.join(distDir, 'assets'), { recursive: true, force: true });
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'both.css'), '.\\@layer{color:red}@layer real{b{color:red}}');
    const both = hermeticAudit({ distDir });
    assert.equal(both.length, 1, `the escaped selector must not mask the real layer after it; got: ${JSON.stringify(both)}`);
    assert.match(both[0], /^dist:both\.css:1: @layer survives the build/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('custom-property value contexts never fire and real layers around them still do', () => {
  // Minified dist keeps custom-property values verbatim (lightningcss does
  // not rewrite their tokens at cssTarget safari14), and CSS Variables §2.1
  // lets such values carry balanced `{}` component blocks, escaped
  // characters, and `;` inside function blocks — none of them ends the
  // declaration, so an `@layer` token inside the value is content, not a
  // cascade layer, and must not fail the audit. The fixtures are the real
  // minified safari14 output so the pins hold against the same producer the
  // audit gates. Symmetrically, the declaration's own rule still ends at
  // its `}` and the top-level layer after it, layers nested in layers, and
  // a layer nested in a style rule (lowered by the minifier into a real
  // layer) must all stay reported.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-declctx-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    const blockValue = minify('a{--token:{@layer demo{b{color:red}}};}');
    assert.match(blockValue, /--token:\{@layer demo\{b\{color:red\}\}\}/, 'minifier fixture must keep the custom-property block value');
    const escapedSemicolon = minify('a{--x:red\\;@layer demo{b{color:red}}}');
    assert.match(escapedSemicolon, /--x:red\\;/, 'minifier fixture must keep the escaped semicolon');
    const parenSemicolon = minify('a{--x:f(;@layer demo{b{color:red}})}');
    assert.match(parenSemicolon, /--x:f\(;/, 'minifier fixture must keep the semicolon inside the function block');
    // A `{}` component block inside the value does not end the declaration
    // either: the text after it is still value content, so a sibling
    // `@layer` / `@import … layer` token must not fire. An earlier revision
    // cleared the parent's declaration marker when such a block closed, which
    // re-classified the rest of the value as a rule list and failed the audit
    // on a stylesheet that contains no cascade layer at all.
    const blockThenLayer = minify('a{--x:{a:b}@layer real{c{color:red}}}');
    assert.match(blockThenLayer, /--x:\{a:b\}@layer real/, 'minifier fixture must keep the value block and the token after it');
    const propertyThenCustomImport = minify('a{--x:{a:b}@import "./a.css" layer(x);}');
    assert.equal(propertyThenCustomImport, 'a{--x:{a:b}@import "./a.css" layer(x)}');
    // Real lightningcss verbatim output for a custom property after a real
    // property: `;` must reset declaration-start state so `--token` opens a
    // custom-property block, keeping the inner `@layer` out of rule position.
    const afterPropertyBlock = minify('a{color:red;--token:{@layer x{b{c:d}}}}');
    assert.equal(afterPropertyBlock, 'a{color:red;--token:{@layer x{b{c:d}}}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      blockValue,
      escapedSemicolon,
      parenSemicolon,
      blockThenLayer,
      propertyThenCustomImport,
      afterPropertyBlock,
    ].join('\n'));
    assert.deepEqual(
      hermeticAudit({ distDir }),
      [],
      '@layer tokens inside custom-property value contexts must not fire',
    );

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      minify('a{--x:red\\;}@layer demo{b{color:red}}'),
      minify('@layer a{@layer b{c{color:red}}}'),
      minify('a{color:red;@layer b{c{color:red}}}'),
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    // 1 (layer after the escaped-semicolon declaration) + 2 (nested layers
    // both fire) + 1 (the style-rule layer the minifier lowers into a real
    // top-level layer).
    assert.equal(violations.length, 4, `the real layers around the value contexts must be reported; got: ${JSON.stringify(violations)}`);
    for (const violation of violations) {
      assert.match(violation, / @layer survives the build/);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('a byte-order mark before the first at-rule does not hide it', () => {
  // isAtRulePosition walks back over whitespace to find the previous
  // structural byte; U+FEFF is neither whitespace nor a delimiter, so a
  // BOM-prefixed `@layer` used to be classified as a mid-token substring and
  // silently dropped. Unreachable through lightningcss (it rejects the input
  // outright), but the position check is a general helper.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-bom-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), '\uFEFF@layer base{b{color:red}}');
    const violations = auditDistCss(path.join(distDir, 'assets'));
    assert.equal(violations.length, 1, `the BOM-prefixed layer must be reported; got: ${JSON.stringify(violations)}`);
    assert.match(violations[0], /^dist:main\.css:1: @layer survives the build/);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('a pseudo-class sibling rule does not mask the real layer after it', () => {
  // Like the nested-compound fixture above, this pins the behaviour of the
  // context walk this PR introduces and passes unchanged against the base
  // script (which matched every `@layer` substring and therefore reported
  // the layer regardless). The walk would lose it: in a rule-list frame the
  // `:` of `.x:hover` records a pending declaration on the parent frame,
  // and the nested rule's close would leave that stale state behind.
  // Opening a rule body must clear the parent's pending declaration: that
  // colon was selector syntax, not a declaration opener. The media fixture
  // is the real minified safari14 output — lightningcss keeps both the
  // pseudo-class rule and the layer verbatim, so the miss was reachable in
  // dist.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-pseudo-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    const mediaHover = minify('@media screen{.x:hover{color:red}@layer real{b{color:red}}}');
    assert.match(mediaHover, /\.x:hover\{color:red\}/, 'minifier fixture must keep the pseudo-class rule');
    assert.match(mediaHover, /@layer real\{b\{color:red\}\}/, 'minifier fixture must keep the real layer');
    fs.writeFileSync(path.join(distDir, 'assets', 'media-hover.css'), mediaHover);
    fs.writeFileSync(path.join(distDir, 'assets', 'raw-hover.css'), '@media screen{.x:hover{color:red}@layer real{b{color:red}}}');
    // Raw nesting is lowered by the safari14 minifier (the nested layer
    // becomes a top-level one), so the `&:hover` pin uses the hand-written
    // form: the scanner must not lose the layer behind the pseudo-class in
    // unminified input either.
    fs.writeFileSync(path.join(distDir, 'assets', 'amp-nesting.css'), '.card{ &:hover{color:red} @layer real{b{color:red}} }');
    fs.writeFileSync(path.join(distDir, 'assets', 'no-layer.css'), '@media screen{.x:hover{color:red}}');
    const violations = hermeticAudit({ distDir });
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      ['amp-nesting.css', 'media-hover.css', 'raw-hover.css'],
      `exactly the real layers after pseudo-class siblings must be reported; got: ${JSON.stringify(violations)}`,
    );
    for (const file of ['amp-nesting.css', 'media-hover.css', 'raw-hover.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), / @layer survives the build/);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('a `--`-prefixed selector compound does not mask the real layer after it', () => {
  // In a rule-list frame the `:` of a selector compound used to record a
  // pending declaration on the enclosing frame; a `--`-prefixed compound
  // (`.--x:hover`) recorded `custom`, so the nested rule's `{` was
  // classified as a custom-property value block and the enclosing frame
  // kept the stale `custom` state after the rule closed — the scanner
  // returned 0 violations for the media fixture below while the real
  // sibling layer survived the build. `--*` declarations are only legal
  // inside a style-rule body; in a rule-list frame (prelude starts with an
  // at-keyword: @media/@supports/@layer/…) every `:` is selector syntax
  // and must not open a declaration. lightningcss keeps both the compound
  // and the layer verbatim at the safari14 target, so the miss was
  // reachable in dist; the custom-property value negative control stays.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-custom-sel-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    const mediaCustomSel = minify('@media screen{.--x:hover{color:red}@layer real{b{color:red}}}');
    assert.match(mediaCustomSel, /\.--x:hover\{color:red\}/, 'minifier fixture must keep the `--`-prefixed compound rule');
    assert.match(mediaCustomSel, /@layer real\{b\{color:red\}\}/, 'minifier fixture must keep the real layer');
    const supportsCustomSel = minify('@supports (display:flex){.--x:hover{color:red}@layer real{b{color:red}}}');
    assert.match(supportsCustomSel, /\.--x:hover\{color:red\}/, 'supports fixture must keep the compound rule');
    assert.match(supportsCustomSel, /@layer real\{b\{color:red\}\}/, 'supports fixture must keep the real layer');
    fs.writeFileSync(path.join(distDir, 'assets', 'media-custom-sel.css'), mediaCustomSel);
    fs.writeFileSync(path.join(distDir, 'assets', 'supports-custom-sel.css'), supportsCustomSel);
    fs.writeFileSync(path.join(distDir, 'assets', 'raw-custom-sel.css'), '@media screen{.--x:hover{color:red}@layer real{b{color:red}}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'no-layer.css'), '@media screen{.--x:hover{color:red}}');
    fs.writeFileSync(path.join(distDir, 'assets', 'custom-prop.css'), 'a{--token:@layer demo{b{color:red}}}');
    const violations = hermeticAudit({ distDir });
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      ['media-custom-sel.css', 'raw-custom-sel.css', 'supports-custom-sel.css'],
      `exactly the real layers behind \`--\`-prefixed selector compounds must be reported; got: ${JSON.stringify(violations)}`,
    );
    for (const file of ['media-custom-sel.css', 'raw-custom-sel.css', 'supports-custom-sel.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), / @layer survives the build/);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('an @import token outside a rule position is not a layered import', () => {
  // The import scan shares the at-rule context walk with the @layer scan:
  // a custom-property value is token content, not a rule list, so the
  // `@import`/`LAYER(…)` tokens inside it never start a prelude. The
  // previous scanner failed the audit on the uppercase value (custom
  // properties keep their tokens verbatim through the real Vite +
  // lightningcss build), and on a `layer(` token inside a value block.
  // Real layered imports keep firing — beside a pseudo-class sibling rule
  // and with the required whitespace before the URL token. A keyword-glued
  // form like `@importurl(a.css)` is one unknown at-rule per the CSS
  // tokenizer (only `(` ends the ident), so it must NOT be reported as a
  // layered import; the audit must stay silent on it.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-import-ctx-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    const upperCustom = transformCss({
      filename: 'main.css',
      code: Buffer.from('a{--tokens:@IMPORT "x.css" LAYER(fake)}'),
      targets: browserslistToTargets(['safari 14']),
      minify: true,
    }).code.toString();
    assert.match(upperCustom, /--tokens:@IMPORT "x\.css" LAYER\(fake\)/, 'minifier fixture must keep the uppercase custom-property value');
    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      upperCustom,
      'a{--tokens:@import "x.css" layer(fake)}',
      'a{--t:{@import "./a.css" layer(fake);};}',
    ].join('\n'));
    assert.deepEqual(
      hermeticAudit({ distDir }),
      [],
      'import tokens inside declaration values must not fire',
    );

    fs.writeFileSync(path.join(distDir, 'assets', 'main.css'), [
      '@IMPORT "a.css" LAYER(named);',
      '@importurl(a.css)layer(b);',
      '@import url("./c.css") layer(d);@media screen{.x:hover{color:red}}',
    ].join('\n'));
    const violations = hermeticAudit({ distDir });
    assert.equal(violations.length, 2, `exactly the two real layered imports must be reported; got: ${JSON.stringify(violations)}`);
    // Lines 1 (@IMPORT …) and 3 (@import url …) are real layered imports;
    // line 2 (@importurl …, one unknown at-rule) must stay silent.
    assert.match(violations[0], /^dist:main\.css:1: @import layer survives the build/u, violations[0]);
    assert.match(violations[1], /^dist:main\.css:3: @import layer survives the build/u, violations[1]);
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('a layer() token inside import supports() conditions is not a layer clause', () => {
  // `supports(display: layer(x))` carries the `layer(` token as a feature
  // argument, not as the import's layer clause — the import stays
  // layer-free and must not fail the audit. The clause before or after the
  // condition still fires in any position.
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-supports-'));
  try {
    fs.mkdirSync(path.join(distDir, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(distDir, 'assets', 'supports-layer-fn.css'), '@import url("./a.css") supports(display: layer(x));');
    fs.writeFileSync(path.join(distDir, 'assets', 'supports-nested-enclosure.css'), '@import url("./a.css") supports((--t: layer));');
    // Discriminates the nested-paren depth mutant that stops supports()
    // stripping at the first inner `)`: that mutant leaves `(color: layer(y))`
    // unstripped and reports a phantom `layer(y)` clause, while the outer
    // clause after the whole supports() condition must still count once.
    fs.writeFileSync(
      path.join(distDir, 'assets', 'supports-nested-paren-inner-layer.css'),
      '@import url("./a.css") supports((display: layer(x)) and (color: layer(y)));',
    );
    fs.writeFileSync(
      path.join(distDir, 'assets', 'supports-nested-paren-real-clause.css'),
      '@import url("./a.css") supports((display: layer(x)) and (color: layer(y))) layer(real);',
    );
    fs.writeFileSync(path.join(distDir, 'assets', 'clause-then-supports.css'), '@import url("./a.css") layer(nav) supports(display: layer(x));');
    fs.writeFileSync(path.join(distDir, 'assets', 'supports-then-clause.css'), '@import url("./a.css") supports(display: grid) layer(real);');
    const violations = hermeticAudit({ distDir });
    assert.deepEqual(
      violations.map((violation) => violation.slice('dist:'.length).replace(/:.*/, '')).sort((a, b) => a.localeCompare(b)),
      ['clause-then-supports.css', 'supports-nested-paren-real-clause.css', 'supports-then-clause.css'],
      `only the imports with a real clause must be reported (exact count 3); got: ${JSON.stringify(violations)}`,
    );
    for (const file of ['clause-then-supports.css', 'supports-then-clause.css']) {
      assert.match(violations.find((violation) => violation.includes(file)), / @import layer survives the build/);
    }
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('JS line attribution stays indexed on spread violations, markers, and parse errors', { timeout: 30000 }, () => {
  // Regression pin for the six remaining lineOfOffset() call sites: prefix
  // scans per marker/violation take tens of seconds on these shapes, while
  // the single per-file line index finishes in well under a second.
  const spreadUnit = ['BroadcastChannel();', ...Array(50).fill('void 0;')].join('\n');
  const spread = Array(8000).fill(spreadUnit).join('\n');
  let started = performance.now();
  const spreadViolations = auditSource('spread.js', spread);
  const spreadMs = performance.now() - started;
  assert.equal(spreadViolations.length, 8000);
  assert.match(spreadViolations[0], /^spread\.js:1: /);
  assert.match(spreadViolations[7999], new RegExp(`^spread\\.js:${7999 * 51 + 1}: `));
  assert.ok(spreadMs < 3000, `spread violation line lookup must be indexed; took ${spreadMs.toFixed(0)}ms`);

  const markerCode = Array.from(
    { length: 20000 },
    () => `${'void 0;\n'.repeat(20)}BroadcastChannel(); // safari14-ok`,
  ).join('\n');
  started = performance.now();
  const markedViolations = auditSource('marked.js', markerCode);
  const markerMs = performance.now() - started;
  assert.deepEqual(markedViolations, []);
  assert.ok(markerMs < 3000, `marker line lookup must be indexed; took ${markerMs.toFixed(0)}ms`);

  const parseFiller = 'void 0;\r\n'.repeat(500);
  const parseViolations = auditSource('parse.js', `${parseFiller}class Broken { field = 1; }\n`);
  assert.equal(parseViolations.length, 1);
  assert.match(parseViolations[0], /^parse\.js:501: parse failure at ES2021/);
});

test('escaped at-keywords and top-level CDO/CDC stay pinned to the lightningcss normalization boundary', () => {
  // On raw CSS the byte scanner intentionally requires a literal `@` at a
  // rule-start byte, so unnormalized `@\6c ayer` and `<!--@layer`/`-->@layer`
  // are outside its raw-input contract. lightningcss normalizes all of them
  // to a literal `@layer` at rule position before dist ships; pin BOTH sides
  // of that boundary so a producer change or scanner regression is visible.
  const rawInputs = [
    '@\\6c ayer base{b{color:red}}',
    '<!--@layer base{b{color:red}}-->',
    '-->@layer base{b{color:red}}',
    '<!-- @layer base{b{color:red}} -->',
  ];
  const expectedProducerOutputs = [
    '@layer base{b{color:red}}',
    '@layer base{b{color:red}}',
    '@layer base{b{color:red}}',
    '@layer base{b{color:red}}',
  ];
  const distDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-css-boundary-'));
  try {
    const assetsDir = path.join(distDir, 'assets');
    fs.mkdirSync(assetsDir, { recursive: true });
    rawInputs.forEach((raw, index) => {
      const producerOutput = minify(raw);
      assert.equal(producerOutput, expectedProducerOutputs[index], `lightningcss normalization for ${raw}`);

      fs.rmSync(assetsDir, { recursive: true, force: true });
      fs.mkdirSync(assetsDir, { recursive: true });
      fs.writeFileSync(path.join(assetsDir, 'raw.css'), raw);
      assert.deepEqual(auditDistCss(assetsDir), [], `raw unnormalized input is outside the producer boundary: ${raw}`);

      fs.writeFileSync(path.join(assetsDir, 'producer.css'), producerOutput);
      const violations = auditDistCss(assetsDir);
      assert.equal(violations.length, 1, `producer output must be caught exactly once for ${raw}`);
      assert.match(violations[0], /^dist:producer\.css:1: @layer survives the build/);
    });
  } finally {
    fs.rmSync(distDir, { recursive: true, force: true });
  }
});

test('audit:compat CLI exits 0 on clean fixtures and non-zero on dirty or missing layers', () => {
  const scriptPath = path.join(appRoot, 'scripts', 'audit-compat.mjs');
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-audit-cli-'));
  const makeTree = (name) => {
    const desktop = path.join(root, `${name}-desktop`);
    const web = path.join(root, `${name}-web`);
    for (const base of [desktop, web]) {
      fs.mkdirSync(path.join(base, 'assets'), { recursive: true });
      fs.mkdirSync(path.join(base, 'startup'), { recursive: true });
      fs.writeFileSync(path.join(base, 'assets', 'main.css'), '.ok{color:red}\n');
      fs.writeFileSync(path.join(base, 'startup', 'classic.js'), 'void 0;\n');
    }
    fs.writeFileSync(path.join(desktop, 'assets', 'main.js'), 'void 0;\n');
    fs.writeFileSync(path.join(web, 'index.html'), '<html></html>\n');
    return { desktop, web };
  };
  try {
    const clean = makeTree('clean');
    const cleanRun = spawnSync(process.execPath, [
      scriptPath, '--dist-dir', clean.desktop, '--web-dist-dir', clean.web,
    ], { encoding: 'utf8', timeout: 30_000 });
    assert.equal(cleanRun.status, 0, `clean fixture must exit 0: ${cleanRun.stderr}`);
    assert.match(cleanRun.stdout, /audit-compat: clean against the Safari 14 baseline/);

    fs.writeFileSync(path.join(clean.desktop, 'assets', 'bad.js'), 'BroadcastChannel();\n');
    const dirtyRun = spawnSync(process.execPath, [
      scriptPath, '--dist-dir', clean.desktop, '--web-dist-dir', clean.web,
    ], { encoding: 'utf8', timeout: 30_000 });
    assert.equal(dirtyRun.status, 1, `violation must set exitCode=1: ${dirtyRun.stdout} ${dirtyRun.stderr}`);
    assert.match(dirtyRun.stderr, /BroadcastChannel/);

    fs.rmSync(path.join(clean.desktop, 'assets', 'bad.js'));
    fs.writeFileSync(path.join(clean.web, 'assets', 'bad.css'), '.x{inset:0}\n');
    const dirtyCssRun = spawnSync(process.execPath, [
      scriptPath, '--dist-dir', clean.desktop, '--web-dist-dir', clean.web,
    ], { encoding: 'utf8', timeout: 30_000 });
    assert.equal(dirtyCssRun.status, 1, `CSS violation must set exitCode=1: ${dirtyCssRun.stderr}`);

    const missing = makeTree('missing');
    fs.rmSync(path.join(missing.desktop, 'startup'), { recursive: true, force: true });
    const missingRun = spawnSync(process.execPath, [
      scriptPath, '--dist-dir', missing.desktop, '--web-dist-dir', missing.web,
    ], { encoding: 'utf8', timeout: 30_000 });
    assert.equal(missingRun.status, 1, `missing presence layer must set exitCode=1: ${missingRun.stderr}`);
    assert.match(missingRun.stderr, /no startup bundles found in dist\/startup/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
