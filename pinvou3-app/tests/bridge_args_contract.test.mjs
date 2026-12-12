// Bridge invoke args ↔ Rust command params contract (round-4 m-19).
//
// protocol_tests.rs pins command NAMES and bridge_domain_protocol.test.mjs
// pins the JS-side payload TEXT, but no suite cross-checks the two sides:
// renaming a Rust parameter sails through both (JS keys unchanged, Tauri v2
// then silently delivers null for the renamed param at runtime). This test
// extracts every literal-payload `invoke("cmd", { keys })` call from every
// JS/JSX source under src/ (bridge facades, shared helpers AND the feature
// layers), extracts every Rust command
// definition (#[tauri::command] fns and command_passthrough! macro
// registrations) with its parameter names, and asserts for each command:
//   1. a Rust definition exists, and
//   2. every JS payload key, mapped camelCase→snake_case (Tauri v2's
//      automatic argument renaming), is a real Rust parameter (Rust-side
//      injections like State/AppHandle only ADD parameters, so JS ⊆ Rust
//      is exactly the contract).
// Dynamic first arguments / dynamic payload keys cannot be resolved
// statically; their count is pinned below so new ones get noticed.

import { readFileSync, readdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { test } from 'node:test';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

// Balanced-paren slice of `callee(...)` calls, comment/string aware (same
// technique as bridge_domain_protocol.test.mjs).
function extractCalls(source, callee) {
  const calls = [];
  // round-12 L22-1：无法解出的括号配对计数（见下方断言）。
  let unresolved = 0;
  const needle = `${callee}(`;
  let cursor = 0;
  while ((cursor = source.indexOf(needle, cursor)) !== -1) {
    const previous = source[cursor - 1] || '';
    if (/[A-Za-z0-9_$]/.test(previous)) {
      cursor += needle.length;
      continue;
    }
    const { end } = scanBalanced(source, cursor + needle.length - 1);
    if (end === -1) {
      // round-11 审：一次无法解出的括号配对（如正则字面量里含未闭合的
      // 引号打开了伪引用态）此前会放弃整个文件的余下扫描——其后新增的
      // invoke 会在 324/62 总数钉之外静默漏检。改为只跳过这一个命中点，
      // 从命中点之后继续扫描；解不出本身仍是当前树零命中的不变量。
      // round-12 L22-1：不变量升格为断言——扫描器将来若被新源码形态打
      // 破（误跳过真 invoke），总数钉可能侥幸存活（漏检与新增互相抵消），
      // 这里的计数钉直接红。
      unresolved += 1;
      cursor += needle.length;
      continue;
    }
    calls.push(source.slice(cursor, end + 1));
    cursor = end + 1;
  }
  assert.equal(unresolved, 0, `${callee}: unresolvable paren scan hits must stay zero (a nonzero count means the scanner mis-skipped real invokes — extend the scanner instead of raising this)`);
  return calls;
}

function scanBalanced(source, openIndex) {
  let depth = 0;
  let quote = null;
  let escaped = false;
  let lineComment = false;
  let blockComment = false;
  for (let index = openIndex; index < source.length; index += 1) {
    const char = source[index];
    const next = source[index + 1];
    if (lineComment) {
      if (char === '\n') lineComment = false;
      continue;
    }
    if (blockComment) {
      if (char === '*' && next === '/') { blockComment = false; index += 1; }
      continue;
    }
    if (quote) {
      if (escaped) escaped = false;
      else if (char === '\\') escaped = true;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === '/' && next === '/') { lineComment = true; index += 1; continue; }
    if (char === '/' && next === '*') { blockComment = true; index += 1; continue; }
    if (char === '"' || char === "'" || char === '`') { quote = char; continue; }
    if (char === '(') depth += 1;
    else if (char === ')') {
      depth -= 1;
      if (depth === 0) return { end: index };
    }
  }
  return { end: -1 };
}

// Strip JS line/block comments while leaving string contents intact, so an
// apostrophe inside a call-site comment (`/* user's id */) can neither open
// nor close a quote during payload parsing below.
function stripJsComments(text) {
  let out = '';
  let quote = null;
  for (let i = 0; i < text.length; i += 1) {
    const char = text[i];
    const next = text[i + 1];
    if (quote) {
      out += char;
      if (char === '\\') { out += next ?? ''; i += 1; continue; }
      if (char === quote) quote = null;
      continue;
    }
    if (char === '"' || char === "'" || char === '`') { quote = char; out += char; continue; }
    if (char === '/' && next === '/') {
      while (i < text.length && text[i] !== '\n') i += 1;
      out += ' ';
      continue;
    }
    if (char === '/' && next === '*') {
      const end = text.indexOf('*/', i + 2);
      i = end === -1 ? text.length : end + 2;
      out += ' ';
      continue;
    }
    out += char;
  }
  return out;
}

// Top-level object-literal keys of the payload: `{ a, b: expr, "c": ... }`.
// Returns null for non-literal payloads (variables, spreads of computed
// objects, missing payload) — those are counted separately below.
function payloadKeys(callText) {
  const openParen = callText.indexOf('(');
  const inner = stripJsComments(callText.slice(openParen + 1, callText.length - 1));
  const args = splitTopLevel(inner, false);
  // Command-only calls (`invoke("cmd")`) carry no payload keys to check. They
  // are fully resolvable statically, so they must NOT be counted as dynamic —
  // doing so hid every zero-argument command from the contract below.
  if (args.length <= 1) return [];
  // A payload that is not an object literal (variable / spread / computed)
  // genuinely cannot be resolved statically.
  if (!args[1].startsWith('{')) return null;
  // First top-level `{` after the command argument opens the payload; match
  // its closing brace (string/depth aware) on the comment-stripped text.
  let openBrace = -1;
  let depth = 0;
  let quote = null;
  let escaped = false;
  let close = -1;
  for (let i = 0; i < inner.length; i += 1) {
    const char = inner[i];
    if (quote) {
      if (escaped) escaped = false;
      else if (char === '\\') escaped = true;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === '"' || char === "'" || char === '`') { quote = char; continue; }
    if (char === '{') { if (depth === 0 && openBrace === -1) openBrace = i; depth += 1; continue; }
    if (char === '}') { depth -= 1; if (depth === 0 && openBrace !== -1) { close = i; break; } continue; }
    if (char === '(' || char === '[') depth += 1;
    else if (char === ')' || char === ']') depth -= 1;
  }
  if (openBrace === -1 || close === -1) return null;
  const segments = splitTopLevel(inner.slice(openBrace + 1, close), false);
  const keys = [];
  for (const segment of segments) {
    const match = segment.match(/^(?:"((?:[^"\\]|\\.)*)"|'([^']+)'|([A-Za-z_$][\w$]*))\s*(?::|$)/);
    if (!match) return null;
    keys.push(match[1] ?? match[2] ?? match[3]);
  }
  return keys;
}

// Top-level comma split. `rustLifetimes` enables the Rust reading of an
// apostrophe (`'_`, `'a` are lifetimes, not char quotes — see balancedArgs);
// JS call text must use plain quote handling or every single-quoted
// `invoke('cmd', { … })` payload is swallowed as one opaque string.
function splitTopLevel(text, rustLifetimes) {
  const segments = [];
  let depth = 0;
  let quote = null;
  let escaped = false;
  let current = '';
  for (let i = 0; i < text.length; i += 1) {
    const char = text[i];
    if (quote) {
      current += char;
      if (escaped) escaped = false;
      else if (char === '\\') escaped = true;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === `'`) {
      if (rustLifetimes) {
        const next = text[i + 1];
        if (next === '\\' || text[i + 2] === `'`) { quote = char; current += char; continue; }
        if (/[A-Za-z_]/.test(next || '')) { current += char; continue; }
      }
      quote = char; current += char; continue;
    }
    if (char === '"' || char === '`') { quote = char; current += char; continue; }
    if (char === '{' || char === '(' || char === '[') depth += 1;
    if (char === '}' || char === ')' || char === ']') depth -= 1;
    if (char === ',' && depth === 0) { segments.push(current.trim()); current = ''; continue; }
    current += char;
  }
  if (current.trim()) segments.push(current.trim());
  return segments.filter(Boolean);
}

function camelToSnake(key) {
  return key.replace(/[A-Z]/g, (char) => `_${char.toLowerCase()}`);
}

function listFilesRecursive(directory, extensions) {
  const suffixes = Array.isArray(extensions) ? extensions : [extensions];
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) files.push(...listFilesRecursive(path, suffixes));
    else if (suffixes.some((suffix) => entry.name.endsWith(suffix))) files.push(path);
  }
  return files;
}

function collectRustCommands() {
  const commands = new Map();
  for (const path of listFilesRecursive(join(ROOT, 'src-tauri', 'src'), '.rs')) {
    const source = readFileSync(path, 'utf8');
    for (const match of source.matchAll(
      /#\[tauri::command(?:\(async\))?\]\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([a-z_][\w]*)\s*\(/g,
    )) {
      const name = match[1];
      if (commands.has(name)) continue;
      const { text } = balancedArgs(source, match.index + match[0].length - 1);
      commands.set(name, parseRustParams(text));
    }
    // Passthrough macro registrations: `async_command_passthrough!(domain,
    // name(param: Type, ...) -> Result<...>);` — the macro generates the
    // #[tauri::command] wrapper with exactly these parameters.
    for (const match of source.matchAll(
      /(?:async|sync)_command_passthrough!\s*\(\s*[A-Za-z_][\w]*\s*,\s*([a-z_][\w]*)\s*\(/g,
    )) {
      const name = match[1];
      if (commands.has(name)) continue;
      const { text } = balancedArgs(source, match.index + match[0].length - 1);
      commands.set(name, parseRustParams(text));
    }
  }
  return commands;
}

// Balanced-paren capture of a `fn name( ... )` / macro arg list.
function balancedArgs(source, openParen) {
  const { end, text } = (() => {
    let depth = 0;
    let quote = null;
    let escaped = false;
    let lineComment = false;
    let blockComment = false;
    for (let index = openParen; index < source.length; index += 1) {
      const char = source[index];
      const next = source[index + 1];
      if (lineComment) {
        if (char === '\n') lineComment = false;
        continue;
      }
      if (blockComment) {
        if (char === '*' && next === '/') { blockComment = false; index += 1; }
        continue;
      }
      if (quote) {
        if (escaped) escaped = false;
        else if (char === '\\') escaped = true;
        else if (char === quote) quote = null;
        continue;
      }
      if (char === '/' && next === '/') { lineComment = true; continue; }
      if (char === '/' && next === '*') { blockComment = true; index += 1; continue; }
      // Rust lifetimes (`'_`, `'a`) are not string quotes: `'` followed by an
      // identifier char with no immediate closing `'` is a lifetime, not a
      // char literal — treating it as a quote would swallow every parameter
      // up to the next apostrophe in the file.
      if (char === `'`) {
        if (next === '\\' || source[index + 2] === `'`) { quote = char; continue; }
        if (/[A-Za-z_]/.test(next || '')) { index += 1; continue; }
        quote = char;
        continue;
      }
      if (char === '"') { quote = char; continue; }
      if (char === '(') depth += 1;
      else if (char === ')') {
        depth -= 1;
        if (depth === 0) return { end: index, text: source.slice(openParen + 1, index) };
      }
    }
    return { end: -1, text: '' };
  })();
  // Strip line/block comments so doc text cannot fabricate parameters.
  const stripped = text.replace(/\/\/[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '');
  return { end, text: stripped };
}

// Parameter names of a Rust argument list: split at top-level commas, take
// the binding name before the single-colon separator (`::` path separators
// are skipped so fully-qualified types cannot fabricate parameters).
function parseRustParams(argList) {
  const params = [];
  for (const segment of splitTopLevel(argList, true)) {
    const match = segment.match(/^\s*(?:mut\s+)?([a-z_][\w]*)\s*:(?!:)/);
    if (match) params.push(match[1]);
  }
  return params;
}

test('every literal-payload bridge invoke resolves to a Rust command with matching params', () => {
  // Every JS/JSX source under src/ — not just the tauri bridge facades. The
  // previous three-path scan left 32 of the 207 non-web literal-payload invoke
  // commands unvalidated (codex checkpoint/rewind, ACP login, marketplace, pet,
  // scene-capability): exactly the calls a Rust parameter rename silently
  // breaks. The web lane is included too — its `invoke` resolves the same
  // `#[tauri::command]` surface, so leaving it out would only hide more drift.
  const jsFiles = listFilesRecursive(join(ROOT, 'src'), ['.js', '.jsx', '.mjs', '.html']);
  const commandKeys = new Map();
  let dynamicCalls = 0;
  for (const path of jsFiles) {
    const source = readFileSync(path, 'utf8');
    for (const callee of ['invoke', 'invokeTauri']) {
      for (const call of extractCalls(source, callee)) {
        // Both quote styles: single-quoted command names were silently
        // dropped into the dynamic bucket before, which is where most
        // feature-layer calls live. invokeTauri is client.js's verbatim
        // passthrough to the same #[tauri::command] surface (round-6: the
        // scan was blind to that entire lane — 111 commands with no
        // bare-invoke site anywhere).
        const match = call.match(new RegExp('^' + callee + '\\(\\s*[\'"]([^\'"]+)[\'"]'));
        if (!match) { dynamicCalls += 1; continue; }
        const keys = payloadKeys(call);
        if (keys === null) { dynamicCalls += 1; continue; }
        const known = commandKeys.get(match[1]) ?? new Set();
        keys.forEach((key) => known.add(key));
        commandKeys.set(match[1], known);
      }
    }
  }

  const rustCommands = collectRustCommands();
  const injectedParams = new Set(['app', 'state', 'window', 'handle']);
  const missingCommands = [];
  const mismatchedArgs = [];
  const exemptedArgs = [];
  for (const [command, keys] of commandKeys) {
    const params = rustCommands.get(command);
    if (!params) { missingCommands.push(command); continue; }
    const paramSet = new Set(params);
    for (const key of keys) {
      const snake = camelToSnake(key);
      if (paramSet.has(snake)) continue;
      if (injectedParams.has(snake)) { exemptedArgs.push(`${command}.${key}`); continue; }
      mismatchedArgs.push(`${command}.${key} (→ ${snake})`);
    }
  }

  assert.deepEqual(
    missingCommands.sort((a, b) => a.localeCompare(b)),
    [],
    'invoke commands with no #[tauri::command] fn or passthrough registration',
  );
  assert.deepEqual(
    mismatchedArgs.sort((a, b) => a.localeCompare(b)),
    [],
    'JS payload keys with no matching Rust parameter (Tauri v2 would deliver null)',
  );

  // The four Tauri-injected parameter names used to be an unconditional
  // exemption: any payload key named app/state/window/handle skipped the check
  // forever. Pin the exact set that relies on it (currently empty), so a new
  // colliding payload key surfaces instead of hiding behind the exemption.
  assert.deepEqual(
    exemptedArgs.sort((a, b) => a.localeCompare(b)),
    [],
    'payload keys relying on the Tauri injection-name exemption',
  );

  // Exact extraction pins: a silent regression (narrowed scan set, dropped
  // quote style, payload parsing giving up) must fail loudly rather than pass
  // vacuously. Bump these deliberately when the call surface really changes.
  assert.equal(
    commandKeys.size,
    324,
    `literal-payload invoke commands extracted: ${commandKeys.size}`,
  );

  // Dynamic calls cannot be resolved statically; pin the count so new ones
  // are reviewed and moved to the literal set (or the pin is consciously
  // bumped).
  assert.equal(dynamicCalls, 62, 'dynamic (non-literal) invoke call count changed');
});
