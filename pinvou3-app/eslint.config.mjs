// Static analysis baseline for the Pinvou frontend.
//
// Language floor: ES2021 (not "latest"). The binding webview is macOS 11's
// Safari 14.0 WKWebView (see .browserslistrc and vite.config.mjs build.target);
// ES2022 syntax (class fields, static blocks, top-level await) is a parse
// error there and blanks the whole chunk. scripts/audit-compat.mjs enforces
// the same floor on built output; this config enforces it at lint time so
// violations surface before a build.
//
// Tooling notes that drove rule selection:
//   - eslint-plugin-react@7 pins `settings.react.version` because `detect`
//     still calls the removed context.getFilename() API under ESLint 10.
//   - unicorn rules whose fixes emit Safari 15.4+ APIs are deliberately off:
//     no-array-sort / no-array-reverse (→ toSorted/toReversed),
//     prefer-array-last-methods / prefer-at (→ .at()), and prefer-await
//     (top-level await is unparseable at the Safari 14 baseline).
//     prefer-blob-reading-methods (→ blob.text()/arrayBuffer(), Safari 14.0.1+)
//     is off as well, and prefer-spread is disabled per-site where the operand
//     is a WebKit non-iterable DOM list (DOMRectList/FileList/DataTransferItemList).
import { defineConfig } from 'eslint/config';
import js from '@eslint/js';
import globals from 'globals';
import compat from 'eslint-plugin-compat';
import react from 'eslint-plugin-react';
import reactHooks from 'eslint-plugin-react-hooks';
import importX from 'eslint-plugin-import-x';
import jsdoc from 'eslint-plugin-jsdoc';
import unicorn from 'eslint-plugin-unicorn';
// TypeScript 6/7 hold (2026-12 deps sweep): ts-api-utils (pulled in by
// eslint-plugin-sonarjs) and madge/typescript-estree fail at module load on
// TypeScript 6.1+/7.x (6.0.x still loads inside the ecosystem's <6.1.0 peer
// range); the JS tooling ecosystem pins the TS5 API. Stay on the TS
// 5.x line until those packages declare support for the new majors.
import sonarjs from 'eslint-plugin-sonarjs';
import nPlugin from 'eslint-plugin-n';
import eslintReact from '@eslint-react/eslint-plugin';

// Browser-context sources. .mjs siblings are ESM modules bundled by vite into
// the same webview runtime as the .js/.jsx sources (pure-logic modules plus
// DOM-adjacent helpers), so they share the ES2021 floor and browser globals.
const srcFiles = [
  'src/app/**/*.{js,jsx,mjs}',
  'src/components/**/*.{js,jsx,mjs}',
  'src/features/**/*.{js,jsx,mjs}',
  'src/hooks/**/*.{js,jsx,mjs}',
  'src/platform/**/*.{js,jsx,mjs}',
  'src/shared/**/*.{js,jsx,mjs}',
];
// React-specific blocks stay on the JSX-bearing globs: no src/**/*.mjs file
// imports React or contains JSX (verified while wiring .mjs coverage), and
// react-hooks rules should not gate plain-logic modules that never mount UI.
const srcJsxFiles = [
  'src/app/**/*.{js,jsx}',
  'src/components/**/*.{js,jsx}',
  'src/features/**/*.{js,jsx}',
  'src/hooks/**/*.{js,jsx}',
  'src/platform/**/*.{js,jsx}',
  'src/shared/**/*.{js,jsx}',
];

export default defineConfig([
  {
    files: srcFiles,
    languageOptions: {
      ecmaVersion: 2021,
      sourceType: 'module',
      parserOptions: { ecmaFeatures: { jsx: true } },
      globals: { ...globals.browser },
    },
    plugins: { compat, 'import-x': importX, jsdoc, unicorn, sonarjs },
    settings: { 'import-x/resolver': { node: { extensions: ['.js', '.jsx', '.mjs'] } } },
    rules: {
      ...js.configs.recommended.rules,

      // ---- correctness / bug class (core) ----
      'no-var': 'error',
      'prefer-const': 'error',
      eqeqeq: ['error', 'smart'],
      'no-eval': 'error',
      'no-implied-eval': 'error',
      'no-new-func': 'error',
      'no-script-url': 'error',
      'no-proto': 'error',
      'no-throw-literal': 'error',
      'no-return-await': 'error',
      'no-promise-executor-return': 'error',
      'no-async-promise-executor': 'error',
      'prefer-promise-reject-errors': 'error',
      'no-prototype-builtins': 'error',
      'no-shadow-restricted-names': 'error',
      'no-self-assign': 'error',
      'no-self-compare': 'error',
      'no-unmodified-loop-condition': 'error',
      'no-unreachable-loop': 'error',
      'no-unsafe-negation': 'error',
      'no-unsafe-optional-chaining': 'error',
      'no-unused-private-class-members': 'error',
      'no-constructor-return': 'error',
      'no-new-native-nonconstructor': 'error',
      'array-callback-return': ['error', { allowImplicit: true }],
      'no-implicit-globals': 'error',
      'no-caller': 'error',
      'no-useless-call': 'error',
      'no-labels': 'error',
      'no-multi-str': 'error',
      'no-iterator': 'error',
      'no-with': 'error',
      'no-octal': 'error',
      'symbol-description': 'error',
      'no-undef-init': 'error',
      'object-shorthand': ['error', 'properties'],
      'prefer-rest-params': 'error',
      'prefer-spread': 'error',
      'no-useless-rename': 'error',
      'no-useless-concat': 'error',
      'no-useless-catch': 'error',

      // ---- webview compatibility gate ----
      'compat/compat': 'error',

      // ---- import correctness ----
      ...importX.configs.recommended.rules,
      'import-x/no-duplicates': 'error',
      'import-x/no-self-import': 'error',
      'import-x/no-useless-path-segments': 'error',
      'import-x/no-anonymous-default-export': 'error',
      // no-cycle is delegated to madge (lint:cycles), which reports the full
      // cycle graph instead of one edge at a time.

      // ---- jsdoc: check what exists, don't demand new prose ----
      // eslint-plugin-jsdoc is pinned exactly in package.json (65.7.5 since
      // 2026-12-11, #973; was 65.3.2). The caution below was heeded at the
      // bump: the @es-joy/escodegen tree (plus nested source-map/get-tsconfig
      // copies) did arrive, but the three lagging duplicate families
      // (@es-joy/jsdoccomment, comment-parser, jsdoc-type-pratt-parser)
      // kept their copy counts. Recount lock duplicates on any further bump.
      ...jsdoc.configs['recommended-typescript-flavor'].rules,
      'jsdoc/require-jsdoc': 'off', // retrofitting ~1.9k doc blocks is churn, not signal
      'jsdoc/require-param': 'off',
      'jsdoc/require-returns': 'off',
      'jsdoc/require-property-description': 'off',
      'jsdoc/informative-docs': 'off',

      // ---- unicorn: correctness/modernization subset ----
      // Rules whose fix output would violate the Safari 14 baseline are
      // intentionally absent (see header).
      'unicorn/no-useless-undefined': 'error',
      'unicorn/prefer-includes': 'error',
      'unicorn/prefer-includes-over-repeated-comparisons': 'error',
      'unicorn/prefer-spread': 'error',
      'unicorn/no-useless-fallback-in-spread': 'error',
      'unicorn/prefer-string-replace-all': 'error',
      'unicorn/no-unsafe-string-replacement': 'error',
      'unicorn/escape-case': 'error',
      'unicorn/prefer-number-properties': 'error',
      'unicorn/prefer-number-is-safe-integer': 'error',
      'unicorn/prefer-number-coercion': 'error',
      'unicorn/prefer-optional-catch-binding': 'error',
      'unicorn/no-negated-array-predicate': 'error',
      'unicorn/no-this-outside-of-class': 'error',
      'unicorn/no-undeclared-class-members': 'error',
      'unicorn/no-typeof-undefined': 'error',
      'unicorn/no-impossible-length-comparison': 'error',
      'unicorn/no-invalid-argument-count': 'error',
      'unicorn/no-new-array': 'error',
      'unicorn/new-for-builtins': 'error',
      'unicorn/no-await-expression-member': 'error',
      'unicorn/no-immediate-mutation': 'error',
      'unicorn/no-useless-promise-resolve-reject': 'error',
      'unicorn/no-return-array-push': 'error',
      'unicorn/no-lonely-if': 'error',
      'unicorn/no-duplicate-if-branches': 'error',
      'unicorn/no-unnecessary-nested-ternary': 'error',
      'unicorn/no-negated-condition': 'error',
      'unicorn/prefer-continue': 'error',
      'unicorn/prefer-else-if': 'error',
      'unicorn/prefer-code-point': 'error',
      'unicorn/prefer-string-raw': 'error',
      'unicorn/no-unnecessary-string-trim': 'error',
      'unicorn/no-useless-coercion': 'error',
      'unicorn/no-unnecessary-global-this': 'error',
      // Autofix yields blob.text()/blob.arrayBuffer() (Safari 14.0.1+, slightly above the 14.0.0 floor) and audit-compat does not cover these two member APIs; disabled.
      'unicorn/prefer-blob-reading-methods': 'off',
      'unicorn/prefer-dom-node-append': 'error',
      'unicorn/prefer-dom-node-remove': 'error',
      'unicorn/prefer-dom-node-text-content': 'error',
      'unicorn/dom-node-dataset': 'error',
      'unicorn/prefer-query-selector': 'error',
      'unicorn/require-array-sort-compare': 'error',
      'unicorn/throw-new-error': 'error',

      // ---- sonar: bug + dead-code class ----
      ...sonarjs.configs.recommended.rules,
      'sonarjs/no-nested-conditional': 'off', // JSX className ternaries are idiomatic
      'sonarjs/no-nested-functions': 'off', // callback-based DOM/React patterns
      'sonarjs/no-ignored-exceptions': 'off', // intentional silent catches; no-empty already guards
      'sonarjs/cognitive-complexity': ['error', 30], // Sonar's 15 default is noise for UI code; 30 catches the outliers
      'sonarjs/todo-tag': 'off',
      'sonarjs/prefer-single-boolean': 'off',
      'sonarjs/no-nested-switch': 'off',
      'sonarjs/no-identical-functions': 'warn',
      'sonarjs/no-duplicated-branches': 'error',
      'sonarjs/no-all-duplicated-branches': 'error',
    },
  },
  {
    files: srcJsxFiles,
    plugins: { react },
    settings: { react: { version: '19.2' } },
    rules: {
      ...react.configs.flat.recommended.rules,
      ...react.configs.flat['jsx-runtime'].rules,
      // Pure-JS codebase: no PropTypes by design. Component prop contracts
      // are checked by tsc --checkJs (jsconfig.json) with JSDoc types.
      'react/prop-types': 'off',
    },
  },
  {
    files: srcJsxFiles,
    plugins: { 'react-hooks': reactHooks },
    rules: {
      ...reactHooks.configs.flat['recommended-latest'].rules,
      'react-hooks/exhaustive-deps': 'error',
    },
  },
  // React render-performance subset from @eslint-react. Only the three rules
  // below are adopted: the plugin's remaining rule set overlaps the react-hooks
  // compiler rules already at error in the block above. The rules are AST-based
  // and parse identically under the default espree JSX parsing from the first
  // block (verified 1:1 against @typescript-eslint/parser across all of src);
  // the TS parser additionally obsoleted the import-x/namespace disable in
  // pet-markdown.js, so it stays unwired until a type-aware rule from this
  // plugin (e.g. no-implicit-key) is actually adopted. The ES2021 webview floor
  // and globals carry over unchanged from the first block.
  {
    files: srcJsxFiles,
    plugins: { '@eslint-react': eslintReact },
    rules: {
      '@eslint-react/no-nested-component-definitions': 'error',
      '@eslint-react/no-unstable-default-props': 'error',
      '@eslint-react/no-unstable-context-value': 'error',
    },
  },
  // Node-side code (tests, build scripts) runs on Node 22 in CI, so its
  // language floor is the Node 22 feature set, not the webview ES2021 one.
  {
    files: ['tests/**/*.{js,mjs}', 'scripts/**/*.{js,mjs}', 'vite.config.mjs', 'eslint.config.mjs'],
    languageOptions: {
      ecmaVersion: 2024,
      sourceType: 'module',
      // Tests evaluate frontend sources in vm sandboxes and puppeteer pages,
      // so window/document appear as identifiers there too.
      globals: { ...globals.node, ...globals.browser },
    },
    plugins: { n: nPlugin, jsdoc, unicorn, sonarjs, 'import-x': importX },
    settings: {
      'import-x/resolver': { node: { extensions: ['.js', '.mjs'] } },
      // CI runs Node 26; local dev tracks the 22 line at the manifest's
      // engines floor (>= 22.22.2 — the locked tool graph's minimum; that
      // floor is also where import.meta.dirname is available). Pinning the
      // n plugin to that dev floor stops it from falling back to its
      // built-in >=16 floor and flagging every modern builtin.
      n: { version: '>=22.22.2 <23' },
    },
    rules: {
      ...js.configs.recommended.rules,
      ...nPlugin.configs['flat/recommended-module'].rules,
      ...importX.configs.recommended.rules,
      'no-var': 'error',
      'prefer-const': 'error',
      eqeqeq: ['error', 'smart'],
      'no-throw-literal': 'error',
      'no-promise-executor-return': 'error',
      'prefer-promise-reject-errors': 'error',
      'no-useless-catch': 'error',
      'object-shorthand': ['error', 'properties'],
      'unicorn/no-useless-undefined': 'error',
      'unicorn/prefer-includes': 'error',
      'unicorn/prefer-spread': 'error',
      'unicorn/no-unsafe-string-replacement': 'error',
      'unicorn/prefer-top-level-await': 'error',
      'unicorn/no-lonely-if': 'error',
      'unicorn/require-array-sort-compare': 'error',
      // Harness scripts deliberately exit with a code from any depth.
      'n/no-process-exit': 'off',
      // localStorage/navigator look like experimental Node globals to the n
      // plugin, but in tests they run inside puppeteer page.evaluate()
      // browser contexts where they are ordinary web APIs, not Node builtins.
      'n/no-unsupported-features/node-builtins': [
        'error',
        { ignores: ['localStorage', 'navigator'] },
      ],
      // Many test entries are run directly by URL in package.json scripts
      // without extensions in shebang form; hashbangs are intentional there.
      'n/hashbang': 'off',
    },
  },
  // CommonJS helpers are loaded with require(). Parsing them as ES modules
  // lets import/export and top-level await lint clean while Node rejects them
  // at runtime, and prefer-top-level-await actively pushes toward that syntax.
  {
    files: ['tests/**/*.cjs', 'scripts/**/*.cjs'],
    languageOptions: {
      ecmaVersion: 2024,
      sourceType: 'commonjs',
      globals: { ...globals.node, ...globals.browser },
    },
    plugins: { n: nPlugin, jsdoc, unicorn, sonarjs, 'import-x': importX },
    settings: {
      'import-x/resolver': { node: { extensions: ['.js', '.mjs', '.cjs'] } },
      n: { version: '>=22.16.0 <23' },
    },
    rules: {
      ...js.configs.recommended.rules,
      ...nPlugin.configs['flat/recommended-script'].rules,
      ...importX.configs.recommended.rules,
      'no-var': 'error',
      'prefer-const': 'error',
      eqeqeq: ['error', 'smart'],
      'no-throw-literal': 'error',
      'no-promise-executor-return': 'error',
      'prefer-promise-reject-errors': 'error',
      'no-useless-catch': 'error',
      'object-shorthand': ['error', 'properties'],
      'unicorn/no-useless-undefined': 'error',
      'unicorn/prefer-includes': 'error',
      'unicorn/prefer-spread': 'error',
      'unicorn/no-unsafe-string-replacement': 'error',
      // Top-level await is a syntax error in CommonJS.
      'unicorn/prefer-top-level-await': 'off',
      'unicorn/no-lonely-if': 'error',
      'unicorn/require-array-sort-compare': 'error',
      'n/no-process-exit': 'off',
      'n/no-unsupported-features/node-builtins': [
        'error',
        { ignores: ['localStorage', 'navigator'] },
      ],
      'n/hashbang': 'off',
    },
  },
  // eslint.config.mjs is linted too (it used to fall through every block and
  // got `rules: {}` from --print-config). It imports the lint plugins
  // themselves, and import-x cannot parse their dual ESM/CJS entries — it
  // reports phantom parse errors on those imports — so every import-x rule
  // is off for this one file; the rest of the Node-side rules still apply.
  {
    files: ['eslint.config.mjs'],
    plugins: { 'import-x': importX },
    rules: Object.fromEntries(
      Object.keys(importX.configs.recommended.rules).map((rule) => [rule, 'off'])
    ),
  },
  {
    ignores: ['dist/**', 'node_modules/**', 'src/vendor/**', 'src-tauri/**', 'coverage/**'],
  },
]);
