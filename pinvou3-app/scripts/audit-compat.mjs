#!/usr/bin/env node
// WebView compatibility auditor for the minimum supported baseline
// (macOS 11 WKWebView = Safari 14.0; Windows 10 1809 WebView2 = evergreen
// Chromium and therefore not the binding constraint).
//
// What it checks, and why each layer exists:
//   1. Parse output with acorn at ES2021: Safari 14.0 supports everything in
//      ES2020/2021 (incl. logical assignment), while ES2022+ syntax it cannot
//      parse (class fields, private fields, static blocks, top-level await)
//      fails as a SyntaxError and blanks the whole chunk.
//   2. RegExp literals and statically-known `RegExp(...)` constructions:
//      lookbehind assertions "(?<=" / "(?<!" need Safari 16.4, and the "v"/"d"
//      flags need 17/15.4 — regexes are never downlevelled by bundlers, so
//      they must not enter the bundle at all.
//   3. Runtime member/global APIs added after Safari 14.0 (.at(), findLast,
//      copy-methods, Object.hasOwn, structuredClone, ...; Error `cause` needs
//      Safari 15.0): parse-time clean but a TypeError the moment a code path runs.
//   4. Compiled CSS assets: Tailwind's JIT and hand-written rules emit the
//      `inset: <value>` shorthand (Safari 14.1+), and only the build's
//      target-aware lightningcss pass expands it back to physical
//      top/right/bottom/left properties. No source-level check can prove
//      that pass ran with `cssTarget: 'safari14'` — a config change is
//      silent — so the built artifact itself is what gets audited.
//
// Inputs: built chunks under dist/assets, plus the verbatim-copied static
// runtime scripts and the inline <script> blocks of the HTML entries (the
// first code to execute on startup). Run via `npm run audit:compat` after a
// build; tests/compat_audit.test.mjs gates this in CI.
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as acorn from 'acorn';
import { staticRuntimeScripts, staticRuntimeScriptPrefixes } from '../vite.config.mjs';

const appRoot = resolve(fileURLToPath(import.meta.url), '../..');
const sourceRoot = join(appRoot, 'src');
const distRoot = join(appRoot, 'dist');
const webDistRoot = resolve(appRoot, '../remote-control-relay/web/dist');

// APIs the startup polyfill (src/shared/legacy-polyfills.js) installs in every
// HTML entry before any other script runs. Once the contract test pins that
// wiring, these two APIs are legal everywhere *except* inside the polyfill
// itself. Everything else in the tables below stays enforced everywhere.
const POLYFILLED_APIS = new Set(['at', 'hasOwn']);
const POLYFILL_SCRIPT = 'shared/legacy-polyfills.js';

// Property accesses requiring newer engines than Safari 14.0.
// Keyed by callee property name; HOST_OBJECT restricts Object./Promise. forms.
// Null-prototype map: a plain object would let MEMBER_API_BASELINE['toString']
// resolve to Object.prototype.toString and phantom-flag every .toString() call.
const MEMBER_API_BASELINE = Object.assign(Object.create(null), {
  at: { note: 'Array/String .at() — Safari 15.4' },
  findLast: { note: 'findLast — Safari 15.4' },
  findLastIndex: { note: 'findLastIndex — Safari 15.4' },
  toSorted: { note: 'toSorted — Safari 15.4' },
  toReversed: { note: 'toReversed — Safari 15.4' },
  toSpliced: { note: 'toSpliced — Safari 15.4' },
  hasOwn: { note: 'Object.hasOwn — Safari 15.4', hostObject: 'Object' },
  groupBy: { note: 'Object/Map.groupBy — Safari 17.4', hostObject: 'Object' },
  withResolvers: { note: 'Promise.withResolvers — Safari 17.4', hostObject: 'Promise' },
  any: { note: 'AbortSignal.any — Safari 17.4', hostObject: 'AbortSignal' },
  timeout: { note: 'AbortSignal.timeout — Safari 15.4', hostObject: 'AbortSignal' },
  randomUUID: { note: 'crypto.randomUUID — Safari 15.4', hostObject: 'crypto' },
});
// Constructor/identifier globals requiring newer engines than Safari 14.0.
const GLOBAL_API_BASELINE = Object.assign(Object.create(null), {
  BroadcastChannel: 'BroadcastChannel — Safari 15.4',
  structuredClone: 'structuredClone — Safari 15.4',
  requestIdleCallback: 'requestIdleCallback — never shipped in a Safari release (Technology Preview flag only; MDN compat-data)',
  WeakRef: 'WeakRef — Safari 14.1',
  FinalizationRegistry: 'FinalizationRegistry — Safari 14.1',
});

// LF/UTF-16 offset convention with one newline index per source, so line
// lookups stay O(log L) per match instead of re-scanning the prefix.
function indexedLineNumber(source) {
  const starts = [0];
  for (let at = source.indexOf('\n'); at !== -1; at = source.indexOf('\n', at + 1)) {
    starts.push(at + 1);
  }
  return (offset) => {
    let low = 0;
    let high = starts.length;
    while (low < high) {
      const middle = Math.floor((low + high) / 2);
      if (starts[middle] <= offset) low = middle + 1;
      else high = middle;
    }
    return low;
  };
}

// A `safari14-ok` marker on the same line acknowledges a guarded call with a
// runtime fallback (e.g. `typeof structuredClone === 'function'` + JSON
// fallback) and suppresses the report, mirroring eslint-disable practice.
function suppressedLines(code, lineNumber) {
  const lines = new Set();
  const pattern = /\/\/\s*safari14-ok|\/\*\s*safari14-ok\s*\*\//g;
  let match;
  while ((match = pattern.exec(code)) !== null) {
    lines.add(lineNumber(match.index));
  }
  return lines;
}

// Complete recursive walker: recurses into every child value that is itself
// an AST node (object with a string `type`), array items included. A previous
// hand-maintained child-key table skipped node types that minifiers emit
// heavily (SequenceExpression, AssignmentPattern, object/array patterns), so
// violations nested under them were never visited — the audit must stay
// fail-closed by construction, not by enumerating node types. The key filter
// only avoids stepping into location metadata; the `type` guard inside walk()
// is what actually excludes non-node values (literal values, regex parts).
const NON_NODE_KEYS = new Set(['type', 'start', 'end', 'loc', 'range', 'regex']);

function walk(node, visit) {
  if (!node || typeof node.type !== 'string') return;
  visit(node);
  for (const key of Object.keys(node)) {
    if (NON_NODE_KEYS.has(key)) continue;
    const child = node[key];
    if (Array.isArray(child)) {
      for (const item of child) walk(item, visit);
    } else {
      walk(child, visit);
    }
  }
}

function regexViolations(pattern, flags, describe) {
  const found = [];
  if (pattern != null && /\(\?<[=!]/.test(pattern)) {
    found.push(`lookbehind assertion in ${describe} — Safari 16.4`);
  }
  if (flags && /[vd]/.test(flags)) {
    found.push(`regex flag "${flags}" — Safari ${flags.includes('v') ? '17' : '15.4'}`);
  }
  return found;
}

function propertyName(member) {
  if (!member.computed && member.property && member.property.type === 'Identifier') {
    return member.property.name;
  }
  if (member.computed && member.property && member.property.type === 'Literal') {
    return String(member.property.value);
  }
  return null;
}

export function auditSource(label, code, {
  sourceType = 'module',
  isPolyfillScript = false,
  syntaxOnly = false,
} = {}) {
  const violations = [];
  const lineNumber = indexedLineNumber(code);
  const suppressed = suppressedLines(code, lineNumber);
  let ast;
  try {
    ast = acorn.parse(code, {
      ecmaVersion: 2021,
      sourceType,
      allowHashBang: true,
      locations: false,
    });
  } catch (error) {
    const line = typeof error.pos === 'number' ? lineNumber(error.pos) : (error.loc?.line ?? 0);
    violations.push(`${label}:${line}: parse failure at ES2021 (Safari 14 ceiling) — ${error.message}`);
    return violations;
  }
  // Only flag APIs when they are actually *invoked* (callee position): bare
  // property reads like `b.at || null` are plain data fields, not the
  // Array.prototype.at builtin.
  const calleeOf = (node) => {
    const callee = node.callee;
    if (!callee || (node.type !== 'CallExpression' && node.type !== 'NewExpression' && node.type !== 'OptionalCallExpression')) return null;
    if ((callee.type === 'MemberExpression' || callee.type === 'OptionalMemberExpression') && !callee.computed) {
      return { kind: 'member', node: callee };
    }
    if (callee.type === 'Identifier') return { kind: 'global', name: callee.name, node: callee };
    return null;
  };
  walk(ast, (node) => {
    if (suppressed.size > 0 && suppressed.has(lineNumber(node.start))) return;
    if (node.type === 'Literal' && node.regex) {
      const { pattern, flags } = node.regex;
      for (const message of regexViolations(pattern, flags, `/${pattern.slice(0, 60)}/`)) {
        violations.push(`${label}:${lineNumber(node.start)}: ${message}`);
      }
      return;
    }
    // Generated classic bundles are minified from the static sources audited
    // above. Their source-level guarded-API markers are intentionally removed
    // by minification, so this layer verifies emitted syntax and regex support;
    // the source layer remains authoritative for API-baseline exceptions.
    if (syntaxOnly) return;
    const callee = calleeOf(node);
    if (!callee) return;
    if (callee.kind === 'global') {
      if (Object.hasOwn(GLOBAL_API_BASELINE, callee.name)) {
        violations.push(`${label}:${lineNumber(node.start)}: ${callee.name} — ${GLOBAL_API_BASELINE[callee.name]}`);
      }
      // `new RegExp("(?<=a)b")` is as fatal as the literal form but never
      // appears as a regex AST node, so the constructor call must be checked
      // too. Pattern and flags are checked independently — each fires on the
      // statically-knowable literal argument; computed values are beyond
      // static reach.
      if (callee.name === 'RegExp') {
        const [patternArg, flagsArg] = node.arguments;
        const patternText = patternArg?.type === 'Literal' && typeof patternArg.value === 'string'
          ? patternArg.value : null;
        const flagsText = flagsArg?.type === 'Literal' && typeof flagsArg.value === 'string'
          ? flagsArg.value : '';
        const describe = patternText != null ? `RegExp("${patternText.slice(0, 60)}")` : 'RegExp(dynamic, flags)';
        for (const message of regexViolations(patternText, flagsText, describe)) {
          violations.push(`${label}:${lineNumber(node.start)}: ${message}`);
        }
      }
      return;
    }
    const member = callee.node;
    const name = propertyName(member);
    const spec = name != null ? MEMBER_API_BASELINE[name] : undefined;
    if (!spec) return;
    // The startup polyfill ships at/hasOwn in every entry, so those two APIs
    // are legal everywhere else — but the polyfill itself must not rely on
    // what it installs (bootstrapping circularity).
    if (!isPolyfillScript && POLYFILLED_APIS.has(name)) return;
    if (spec.hostObject) {
      const host = member.object;
      const hostName = host && host.type === 'Identifier' ? host.name : null;
      if (hostName !== spec.hostObject
        && !(spec.hostObject === 'crypto' && host && host.type === 'MemberExpression' && propertyName(host) === 'crypto')) {
        return;
      }
    }
    violations.push(`${label}:${lineNumber(node.start)}: .${name}() invocation — ${spec.note}`);
  });
  return violations;
}

function auditHtmlInlineScripts(htmlPath, label) {
  const html = readFileSync(htmlPath, 'utf8');
  const violations = [];
  const pattern = /<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi;
  let match;
  while ((match = pattern.exec(html)) !== null) {
    const typeAttr = /type=["']([^"']+)["']/i.exec(match[0])?.[1] || '';
    const isModule = typeAttr.toLowerCase() === 'module';
    const code = match[1];
    if (!code.trim()) continue;
    violations.push(...auditSource(`${label}#inline${isModule ? ' (module)' : ''}`, code, {
      sourceType: isModule ? 'module' : 'script',
    }));
  }
  return violations;
}

function collectStaticRuntimeScripts() {
  const files = [];
  const visit = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name);
      if (entry.isDirectory()) {
        visit(full);
        continue;
      }
      const relative = full.slice(sourceRoot.length + 1).replaceAll('\\', '/');
      if (extname(entry.name).toLowerCase() !== '.js') continue;
      if (staticRuntimeScripts.has(relative) || staticRuntimeScriptPrefixes.some(prefix => relative.startsWith(prefix))) {
        files.push({ relative, full });
      }
    }
  };
  visit(sourceRoot);
  return files;
}

// Minified dist CSS is one huge line, so line numbers are useless; report a
// whitespace-collapsed excerpt around each match instead. The match must be
// a *declaration*: anchored to a declaration start (`{`, `;`, whitespace, or
// string start), so the `--tw-ring-inset:` custom property and the
// `.ring-inset` class name that Tailwind emits don't phantom-match.
// `inset(` (clip-path function) and logical properties (`inset-inline:`)
// don't match either: in both, `inset` is not followed by `:`.
// Replace CSS comments, quoted strings, and unquoted url() token bodies with
// same-length space runs so the layer scans cannot fire inside them. Offsets
// in the stripped copy index the original string 1:1. Default-state escapes
// are consumed first (`\X` is one token character): CSS tokenizes `.foo\"bar`
// as the ident `foo"bar`, so an escaped quote must not open a string that
// blanks the rest of the stylesheet and hides a real layer behind it. Hex
// escapes are consumed as `\` + first digit — producers emit at-keywords
// literally, so no escape-decoded form needs to match. An unquoted url()
// token is recognized before the comment arm: CSS consumes a `/*` inside it
// as token content, so treating it as a comment opener would blank the rest
// of the stylesheet and hide a real layer behind it (lightningcss emits a
// URL unquoted whenever it needs no escaping — a quoted source url ships
// unquoted in dist). `url(` only starts a token at an ident boundary
// (`svg-url(` is a function name, not a url token). A quoted body falls
// through to the string arm; an unterminated comment, string, or url() token
// blanks the remainder, keeping this single pass linear on malformed input.
function stripCssCommentsAndStrings(code) {
  let out = '';
  let i = 0;
  while (i < code.length) {
    const ch = code[i];
    if (ch === '\\' && i + 1 < code.length) {
      out += code.slice(i, i + 2);
      i += 2;
    } else if (ch === '/' && code[i + 1] === '*') {
      const end = code.indexOf('*/', i + 2);
      const stop = end === -1 ? code.length : end + 2;
      out += ' '.repeat(stop - i);
      i = stop;
    } else if (ch === '"' || ch === "'") {
      // Divergence from CSS bad-string tokens (which end at an unescaped
      // newline): a string whose quote never closes blanks to EOF. The
      // default-state escape arm above keeps escaped quotes inside idents
      // from entering here, so this fires only when the stylesheet really
      // ships an unclosed quote — a shape minified dist CSS never has.
      // Over-blanking on such malformed input loses a survivor behind it
      // (a false negative, bounded to that invalid prefix); it keeps the
      // single pass linear without ever inventing a violation.
      let j = i + 1;
      while (j < code.length && code[j] !== ch) {
        if (code[j] === '\\') j += 1;
        j += 1;
      }
      const stop = j < code.length ? j + 1 : code.length;
      out += ' '.repeat(stop - i);
      i = stop;
    } else if (
      (ch === 'u' || ch === 'U')
      && code.slice(i, i + 4).toLowerCase() === 'url('
      && (i === 0 || !/[-\w\\]/.test(code[i - 1]))
    ) {
      // Copy `url(` and its leading whitespace, blank the token body, copy
      // the closer (an escape may hide that paren from the scan). The body
      // span is padded from its own start (after the copied whitespace), so
      // the masked copy keeps indexing the original 1:1 — padding measured
      // from `url(` would double-count the whitespace and shift every later
      // line/excerpt attribution.
      out += code.slice(i, i + 4);
      let j = i + 4;
      while (j < code.length && /\s/.test(code[j])) j += 1;
      out += code.slice(i + 4, j);
      const bodyStart = j;
      if (code[j] !== '"' && code[j] !== "'") {
        while (j < code.length && code[j] !== ')') {
          if (code[j] === '\\') j += 1;
          j += 1;
        }
        if (j < code.length) {
          out += ' '.repeat(j - bodyStart);
          out += ')';
          i = j + 1;
        } else {
          out += ' '.repeat(code.length - bodyStart);
          i = code.length;
        }
      } else {
        i = j;
      }
    } else {
      out += ch;
      i += 1;
    }
  }
  return out;
}

// Byte classification for the context walk. The two hot tests used to be
// regexes (`/\s/` and `/[-\w]/`) evaluated per character, and the walk ran
// once per keyword; a single charCode comparison set plus one walk that
// collects both keywords keeps the scan close to the native regex scans it
// replaced.
const BYTE_SPACE = 32;
const BYTE_TAB = 9;
const BYTE_LF = 10;
const BYTE_CR = 13;
const BYTE_FF = 12;
const BYTE_BOM = 0xfeff;
const BYTE_BACKSLASH = 92;
const BYTE_AT = 64;
const BYTE_COLON = 58;
const BYTE_SEMICOLON = 59;
const BYTE_OPEN_BRACE = 123;
const BYTE_CLOSE_BRACE = 125;
const BYTE_OPEN_PAREN = 40;
const BYTE_CLOSE_PAREN = 41;
const BYTE_OPEN_BRACKET = 91;
const BYTE_CLOSE_BRACKET = 93;
const BYTE_DOUBLE_QUOTE = 34;
const BYTE_SINGLE_QUOTE = 39;
const BYTE_HYPHEN = 45;

// CSS whitespace plus U+FEFF. A byte-order mark is not syntax: treating it as
// ident content would make a BOM-prefixed `@layer` look like a mid-token
// substring and silently drop a real survivor.
function isSpaceByte(code) {
  return code === BYTE_SPACE || code === BYTE_TAB || code === BYTE_LF
    || code === BYTE_CR || code === BYTE_FF || code === BYTE_BOM;
}

function isIdentByte(code) {
  return (code >= 97 && code <= 122)
    || (code >= 65 && code <= 90)
    || (code >= 48 && code <= 57)
    || code === BYTE_HYPHEN
    || code === 95
    || code > 127;
}

// True when scan[index] sits where a rule may start: the previous
// non-whitespace scan byte is a block/declaration delimiter or the
// stylesheet starts here. The stripped copy keeps every byte outside the
// blanked regions verbatim, so any non-space byte before the `@` is real
// syntax — a `\` (escape content) or `:` / ident character (selector or
// declaration value) means this `@layer` substring is not an at-rule.
// This is only the byte-level gate; findAtRulePositions additionally
// tracks block and declaration context around it.
function isAtRulePosition(scan, index) {
  for (let k = index - 1; k >= 0; k -= 1) {
    const code = scan.charCodeAt(k);
    if (!isSpaceByte(code)) {
      return code === BYTE_OPEN_BRACE || code === BYTE_CLOSE_BRACE || code === BYTE_SEMICOLON;
    }
  }
  return true;
}

// A complete at-keyword: the exact case-insensitive token followed by a token
// boundary. `@layer` needs whitespace or `{`; `@import` also accepts a
// directly-attached string delimiter (`@import"a.css"` is valid CSS) and EOF —
// an identifier character after the keyword extends it (`@importurl(...)`
// tokenizes as one unknown at-rule, never as @import).
function completesAtKeyword(scan, index, keyword) {
  if (scan.slice(index, index + keyword.length).toLowerCase() !== keyword) return false;
  const next = index + keyword.length;
  if (next >= scan.length) return keyword === '@import';
  const code = scan.charCodeAt(next);
  if (isSpaceByte(code)) return true;
  if (keyword === '@layer') {
    // `@layer;` (anonymous statement, no space before the `;`) is valid CSS
    // per css-cascade-5 and the base scan flagged it — accepting only
    // whitespace and `{` made it a false negative. A directly-attached `;`
    // is still a token boundary, while an identifier character extends the
    // keyword (`@layerx` tokenizes as one unknown at-rule, never @layer).
    return code === BYTE_OPEN_BRACE || code === BYTE_SEMICOLON;
  }
  return code === BYTE_DOUBLE_QUOTE || code === BYTE_SINGLE_QUOTE;
}

// One linear pass over the stripped copy reporting every offset where the
// `@layer`/`@import` at-keyword starts an at-rule (complete keyword,
// case-insensitive). A rule-start byte alone is not enough: minified dist
// keeps custom-property values verbatim (lightningcss does not touch their
// tokens at cssTarget safari14), and CSS Variables §2.1 lets such values
// carry balanced `(`/`[`/`{` component blocks and escaped characters —
// `a{--token:{@layer demo{b{color:red}}}}`, `a{--x:red\;@layer demo{…}}`,
// and `a{--x:f(;@layer demo{…})}` are all legal non-layer CSS whose
// `@layer` substrings sit right after a `{`/`;` byte. The walk therefore
// tracks context:
//   - `(`/`[` always open component context — no at-rule starts inside;
//
// Residual conservative divergences on MALFORMED input (lightningcss never
// emits these shapes; both fire in the base scan too, so they are
// conservative-direction, not regressions): a bare `{}` component block in a
// plain declaration value re-opens rule-list position, so a later `@layer`
// in the same value is flagged; and mismatched closers pop arbitrary frames
// (`}` popping a component frame), which can resurface a `@layer` an
// unclosed `(` should have swallowed. Round 8 adds the same class's
// remaining shapes: a `--x:{…}` block directly inside an at-rule
// (grouping) frame (`@media s{--x:{@layer q{b:c}}}`) or at the stylesheet
// top level re-opens rule-list position the same way, and an escape-led
// custom property (`\--x:{…}`) is not seen as a `--*` declaration at all —
// lightningcss recovers or normalizes every one of these to a shape the
// walk handles, so all stay unreachable from real build output. The
// documented residual
// false-negative direction (an unclosed `(`/`[` swallowing the rest) is the
// opposite side of the same malformed-input class.
//   - a `{` opens a rule body at the stylesheet top level, inside a rule
//     body with no declaration open, or after a non-custom `ident:` (CSS
//     nesting re-opens a rule there, so nested real layers stay detected);
//     inside a `--*` declaration it is a value block — `@layer` inside any
//     non-rule frame or open declaration is value content. Opening a rule
//     body also closes the parent frame's pending "declaration": in a
//     rule-list frame a preceding `:` belonged to selector syntax
//     (`.x:hover`), not a declaration opener, so the stale state must not
//     suppress a sibling at-rule after that nested rule closes;
//   - rule bodies whose prelude started with an at-keyword (@media,
//     @supports, @layer, @scope, …) are rule-list frames: every `:` in
//     their prelude or selector text is selector syntax and never opens a
//     declaration, so a `--`-prefixed selector compound cannot poison the
//     frame — `@media screen{.--x:hover{color:red}@layer real{…}}` is
//     valid, minifier-surviving CSS whose real sibling layer must stay
//     reported (a `--*` declaration is only legal inside a style-rule
//     body, which has no `@` in its prelude);
//   - a declaration opens when an ident is followed by `:` in a rule body
//     and closes at `;` — an escaped `\;` is ident content, not a
//     terminator (consumed like the stripper does), and the declaration
//     ends with its frame. The ident only counts as a `--*` custom property
//     when it starts at a declaration position (after `{`/`;`/`}` or at
//     the start of the scan): `.--x:hover`/`#--x`/`&--x` are selector
//     compounds, so their `--` prefix must not mark the enclosing frame as
//     "custom property open". Closing a nested non-rule frame therefore does
//     NOT clear the parent's marker — that frame is a `{}` component block
//     inside the custom property's VALUE (`a{--x:{a:b}@layer real{…}}`), and
//     everything after it is still value content.
// Escapes are consumed as `\` + next character; hex escapes keep their
// remaining digits as ordinary ident characters, which cannot produce a
// structural byte at that position. `@import` is followed by its URL
// token, and whitespace before it is optional (`@import"a.css"` is valid
// CSS), so whitespace or a quote delimiter completes the keyword here; an
// identifier extension (`@importurl(...)`) never does. A bare `@import` at
// EOF also passes the boundary check, but its empty prelude can never
// produce a violation, so it does not count in practice.
//
// Why hand-rolled instead of a parser: postcss and lightningcss are both in
// devDependencies, but neither fits this gate. The audit inspects what
// *survived the build* at the byte level, and it must never throw on the
// pathological minified input it exists to judge — a parser-based audit
// would need parse/try/catch around exactly the malformed files where
// coverage matters most, and would silently lose them (postcss in fact
// parses the four detection cases below correctly; the disqualifiers are
// the never-throw requirement and byte-level independence, not detection
// correctness). Parsing lightningcss's output with lightningcss is also
// circular for exactly the misconfiguration (a lowered/old transform
// target) this gate watches for.
function findAtRulePositions(scan) {
  // Fast path: without a single `@` in the stripped copy there is no
  // at-keyword to classify, and the context walk cannot change that. A
  // native substring search costs far less than walking the bytes.
  if (!scan.includes('@')) return { layer: [], import: [] };
  const layer = [];
  const imports = [];
  const stack = [];
  let identLen = 0;
  let identCustom = false;
  let firstIdentChar = 0;
  // Whether the ident that is currently being read started at a declaration
  // position — right after a `{`, `;` or `}`, or at the start of the scan.
  // Only such an ident can be a `--*` custom property; `.--x`/`#--x`/`&--x`
  // are selector compounds whose `--` prefix must not open a declaration
  // (see the note on the removed close-brace clearing below).
  let identAtDeclStart = false;
  let nextIdentAtDeclStart = true;
  // Whether the current prelude (text since the last `{`/`}`/`;`) started
  // with an at-keyword: the rule body a following `{` opens is then a rule
  // list (@media/@supports/@layer/…) rather than a declaration block, so
  // colons inside it are selector syntax, never `--*` declaration openers.
  let hasAtPrelude = false;
  const resetIdent = () => {
    identLen = 0;
    identCustom = false;
    firstIdentChar = 0;
    identAtDeclStart = false;
  };
  for (let i = 0; i < scan.length; i += 1) {
    const code = scan.charCodeAt(i);
    if (isSpaceByte(code)) continue;
    if (code === BYTE_BACKSLASH && i + 1 < scan.length) {
      // `\X` is one token character. An escape-led ident must record its own
      // first character, or it inherits the previous ident's.
      if (identLen === 0) {
        firstIdentChar = code;
        identAtDeclStart = nextIdentAtDeclStart;
      }
      identLen += 1;
      nextIdentAtDeclStart = false;
      i += 1;
      continue;
    }
    if (code === BYTE_AT) {
      const top = stack[stack.length - 1];
      hasAtPrelude = true;
      if (isAtRulePosition(scan, i) && (!top || (top.rule && top.decl === null))) {
        if (completesAtKeyword(scan, i, '@layer')) layer.push(i);
        if (completesAtKeyword(scan, i, '@import')) imports.push(i);
      }
      nextIdentAtDeclStart = false;
      resetIdent();
      continue;
    }
    if (code === BYTE_COLON) {
      const top = stack[stack.length - 1];
      if (top && top.rule && top.decl === null && !top.grouping) {
        top.decl = identLen === 0 ? '' : identCustom ? 'custom' : 'plain';
      }
      nextIdentAtDeclStart = false;
      resetIdent();
      continue;
    }
    if (code === BYTE_SEMICOLON) {
      const top = stack[stack.length - 1];
      if (top && top.rule) top.decl = null;
      hasAtPrelude = false;
      nextIdentAtDeclStart = true;
      resetIdent();
      continue;
    }
    if (code === BYTE_OPEN_BRACE) {
      const top = stack[stack.length - 1];
      const rule = !top || (top.rule && top.decl !== 'custom');
      if (rule && top && top.rule) top.decl = null;
      // Rule-frame state: `decl` is null (no declaration open), '' (a `:`
      // was seen with no ident before it), 'custom' (a `--*` declaration is
      // open — `{}` component blocks in its value must not re-open rule-list
      // position) or 'plain' (a normal declaration is open). `grouping`
      // marks an at-rule prelude frame whose `{` opens a rule list, so the
      // colon arm treats its colons as selector syntax.
      stack.push({ rule, decl: null, grouping: rule && hasAtPrelude });
      hasAtPrelude = false;
      nextIdentAtDeclStart = true;
      resetIdent();
      continue;
    }
    if (code === BYTE_CLOSE_BRACE) {
      // The parent frame's pending declaration is deliberately NOT cleared
      // here. A non-rule frame closed inside a style rule is either a
      // nested selector compound (`.--x:hover{…}`, now handled at the ident
      // level by identAtDeclStart) or a `{}` component block inside a
      // custom-property VALUE (`a{--x:{a:b}@layer real{…}}`); in the latter
      // case the declaration is still open and every later `@layer` is value
      // content. Clearing it here re-classified the rest of the value as a
      // rule list and produced a false positive on a stylesheet with no
      // cascade layer at all.
      stack.pop();
      hasAtPrelude = false;
      nextIdentAtDeclStart = true;
      resetIdent();
      continue;
    }
    if (code === BYTE_OPEN_PAREN || code === BYTE_OPEN_BRACKET) {
      stack.push({ rule: false, decl: null });
      nextIdentAtDeclStart = false;
      resetIdent();
      continue;
    }
    if (code === BYTE_CLOSE_PAREN || code === BYTE_CLOSE_BRACKET) {
      stack.pop();
      nextIdentAtDeclStart = false;
      resetIdent();
      continue;
    }
    if (isIdentByte(code)) {
      if (identLen === 0) {
        firstIdentChar = code;
        identAtDeclStart = nextIdentAtDeclStart;
      } else if (identLen === 1) {
        identCustom = identAtDeclStart && firstIdentChar === BYTE_HYPHEN && code === BYTE_HYPHEN;
      }
      identLen += 1;
      nextIdentAtDeclStart = false;
      continue;
    }
    nextIdentAtDeclStart = false;
    resetIdent();
  }
  return { layer, import: imports };
}

// Removes every `supports(…)` region from an @import prelude so the clause
// scan only sees text outside those parentheses: a `layer(` token inside a
// condition value (`supports(display: layer(x))`) is a feature argument,
// not an import layer clause. Strings and url() bodies are already blank,
// so paren depth is reliable; the cursor jumps to the region's end (an
// unclosed region consumes the rest of the prelude), keeping the read
// linear by construction.
function stripSupportsConditions(prelude) {
  let out = '';
  let i = 0;
  while (i < prelude.length) {
    if (/^supports\(/i.test(prelude.slice(i, i + 9))) {
      let depth = 1;
      let j = i + 9;
      while (j < prelude.length && depth > 0) {
        if (prelude[j] === '(') depth += 1;
        else if (prelude[j] === ')') depth -= 1;
        j += 1;
      }
      i = j;
    } else {
      out += prelude[i];
      i += 1;
    }
  }
  return out;
}

// Exported for the tests' perf pin only: timing a full runAudit re-parses
// every static runtime script and drowns the CSS-scan signal.
export function auditDistCss(assetsDir) {
  const violations = [];
  for (const name of readdirSync(assetsDir)) {
    if (!name.endsWith('.css')) continue;
    const code = readFileSync(join(assetsDir, name), 'utf8');
    // One line index per file: every violation below used to re-scan the
    // source prefix up to its offset, which is quadratic in the number of
    // violations on a minified single-line stylesheet.
    const lineNumber = indexedLineNumber(code);
    // The stripped copy is computed once and shared by every scan below
    // (the inset shorthand included): comments, quoted strings and url()
    // token bodies cannot carry a real `inset:` declaration, and running
    // the regex over the raw text flagged `content:"a;inset:0"` and license
    // headers containing `;inset:` (probed). The replacement is
    // space-padded with the 1:1 offset invariant, so match indexes and the
    // excerpt/line attribution below are identical on either copy.
    const scan = stripCssCommentsAndStrings(code);
    const pattern = /(^|[{};\s])inset\s*:/g;
    let match;
    while ((match = pattern.exec(scan)) !== null) {
      const excerpt = code.slice(Math.max(0, match.index - 40), match.index + 50).replaceAll(/\s+/g, ' ');
      violations.push(
        `dist:${name}:${lineNumber(match.index)}: inset shorthand survives the build — Safari 14.0 cannot parse it (needs 14.1); context: …${excerpt}…`,
      );
    }
    // Cascade layers ship in Safari 15.4+ and lightningcss does not flatten
    // them at cssTarget safari14; a Tailwind 4 build puts ~90% of its output
    // inside @layer blocks, so any survivor means the macOS 11 / Safari 14.0
    // floor renders unstyled (same verdict as the earlier Tailwind 4 deps-bump audit).
    // Comments, quoted strings, url() token bodies, and default-state escapes
    // cannot create layers, but lightningcss keeps `/*! … */` license headers
    // verbatim and `content` strings can quote at-rule syntax, so both scans
    // run over the stripped copy. The replacement is space-padded, preserving
    // offsets for the excerpt/line attribution. A survivor must be the
    // complete at-keyword at a real rule position — findAtRulePositions
    // combines the rule-start byte check (escaped selector characters
    // (`.\@layer`) and declaration values (`a{--token:@layer}`) do not fire;
    // `@layered` is an ident) with block/declaration-context tracking, so
    // `@layer` tokens inside custom-property value blocks, behind escaped
    // terminators, or after a `;` inside function blocks do not fire either.
    // Residual false negatives on malformed input: an unterminated `(`/`[`
    // component swallows the rest of the sheet per CSS error recovery, and
    // a bare ident token ending right before `@` (`q@layer …`) is not a
    // rule start — neither shape is emitted by lightningcss. Covers the
    // block/anonymous/statement `@layer`
    // forms, case-insensitively (CSS at-keywords are ASCII case-insensitive).
    // The import form (`@import … layer|layer(name)`) carries no `@layer`
    // substring, so the @import preludes are parsed separately: the prelude
    // reader consumes through the rule's `;` (an unquoted data URL may
    // contain `;`, but its body is blanked with the token), strips the
    // leading URL token, then removes supports() conditions (a `layer(`
    // feature argument inside them is not a clause), so only a standalone
    // layer clause after it fires — `layer(` inside the URL never does and
    // the clause is caught in any position (after supports(), before/after
    // the media query, bare or named).
    // One context walk collects both keywords; the violation line numbers
    // come from a shared index instead of a per-violation prefix scan.
    const atRules = findAtRulePositions(scan);
    for (const at of atRules.layer) {
      const excerpt = code.slice(Math.max(0, at - 30), at + 50).replaceAll(/\s+/g, ' ');
      violations.push(
        `dist:${name}:${lineNumber(at)}: @layer survives the build — cascade layers need Safari 15.4, below the Safari 14.0 floor; context: …${excerpt}…`,
      );
    }
    // The prelude is read with the same single-pass shape as the stripper,
    // not a repetition regex: alternation arms that can both consume a
    // `url(…)` token backtrack exponentially on an unterminated prelude.
    // Each prelude consumes through its `;` exactly once and the scan stays
    // linear by construction. The candidate positions come from the same
    // context walk as the @layer scan, so an `@import` token that is not an
    // at-rule never starts a prelude: a custom-property value is token
    // content, not a rule list — `a{--tokens:@IMPORT "x.css" LAYER(fake)}`
    // (uppercase custom-property values survive the real build verbatim)
    // must not fail the audit, while `@import` preludes after a sibling
    // rule keep firing.
    // Each prelude consumes through its `;` exactly once: the cursor keeps
    // later @import tokens that already sit inside a consumed prelude from
    // re-reading the rest of the stylesheet, which is what made an
    // unterminated prelude quadratic.
    let cursor = 0;
    for (const at of atRules.import) {
      if (at < cursor) continue;
      const preludeStart = at + 7;
      const preludeEnd = scan.indexOf(';', preludeStart);
      const stop = preludeEnd === -1 ? scan.length : preludeEnd;
      cursor = stop;
      // @import grammar: [ <url> | <string> ] first, then the optional
      // layer clause and import conditions — only a clause after the URL
      // token creates a cascade layer. Bodies of strings and unquoted url()
      // tokens are already blank, so the leading token peels off without
      // ambiguity.
      let rest = scan.slice(preludeStart, stop).replace(/^\s+/, '');
      if (/^url\(/i.test(rest)) {
        const close = rest.indexOf(')');
        rest = close === -1 ? '' : rest.slice(close + 1);
      }
      rest = stripSupportsConditions(rest);
      if (!/(?:^|\s)layer(?:\s*\(|(?=\s|$))/i.test(rest)) continue;
      const excerpt = code.slice(Math.max(0, at - 30), at + 50).replaceAll(/\s+/g, ' ');
      violations.push(
        `dist:${name}:${lineNumber(at)}: @import layer survives the build — cascade layers need Safari 15.4, below the Safari 14.0 floor; context: …${excerpt}…`,
      );
    }
  }
  return violations;
}

export function runAudit({ distDir = distRoot, webDistDir = webDistRoot } = {}) {
  const violations = [];

  for (const { relative, full } of collectStaticRuntimeScripts()) {
    violations.push(...auditSource(`static:${relative}`, readFileSync(full, 'utf8'), {
      sourceType: 'script',
      isPolyfillScript: relative === POLYFILL_SCRIPT,
    }));
  }

  for (const entry of ['index.html', 'pet.html', 'reader.html']) {
    const htmlPath = join(sourceRoot, entry);
    if (existsSync(htmlPath)) {
      violations.push(...auditHtmlInlineScripts(htmlPath, `inline:${entry}`));
    }
  }

  const assetsDir = join(distDir, 'assets');
  if (existsSync(assetsDir)) {
    for (const name of readdirSync(assetsDir)) {
      if (!name.endsWith('.js')) continue;
      violations.push(...auditSource(`dist:${name}`, readFileSync(join(assetsDir, name), 'utf8')));
    }
    violations.push(...auditDistCss(assetsDir));
  }

  const classicStartupDir = join(distDir, 'startup');
  if (existsSync(classicStartupDir)) {
    for (const name of readdirSync(classicStartupDir)) {
      if (!name.endsWith('.js')) continue;
      violations.push(...auditSource(
        `dist:startup/${name}`,
        readFileSync(join(classicStartupDir, name), 'utf8'),
        { sourceType: 'script', syntaxOnly: true },
      ));
    }
  }

  // The web (relay) build shares the same Safari 14 cssTarget but its output
  // lives in a separate tree (remote-control-relay/web/dist). When the web
  // dist exists, its CSS and minified startup bundles fall under the same
  // inset-shorthand / ES2021 audit as the desktop artifacts.
  if (resolve(webDistDir) !== resolve(distDir) && existsSync(webDistDir)) {
    const webAssetsDir = join(webDistDir, 'assets');
    if (existsSync(webAssetsDir)) {
      violations.push(...auditDistCss(webAssetsDir));
    }
    const webStartupDir = join(webDistDir, 'startup');
    if (existsSync(webStartupDir)) {
      for (const name of readdirSync(webStartupDir)) {
        if (!name.endsWith('.js')) continue;
        violations.push(...auditSource(
          `web-dist:startup/${name}`,
          readFileSync(join(webStartupDir, name), 'utf8'),
          { sourceType: 'script', syntaxOnly: true },
        ));
      }
    }
  }

  return violations;
}

// Fail-closed presence checks for every layer runAudit only audits when its
// artifacts exist. Exported so tests/compat_audit.test.mjs pins them: these
// guards are what stop an absent or stale dist from green-lighting an audit
// that silently scanned nothing.
export function auditDistPresenceProblems({
  desktopDist = distRoot,
  webDist = webDistRoot,
} = {}) {
  const problems = [];
  const assetsDir = join(desktopDist, 'assets');
  if (!existsSync(assetsDir)) {
    // Fail closed: the dist layer is the one that catches a marked@16-style
    // parse-time regression, so silently green-lighting without it would
    // defeat the gate. The static/inline layers were still audited above.
    problems.push('audit-compat: dist/assets not found — run `npm run build:ui` first');
  } else {
    // Same fail-closed principle for the CSS layer: a dist without CSS assets
    // predates the current build and would silently skip the inset scan.
    const hasCssAssets = readdirSync(assetsDir).some((name) => name.endsWith('.css'));
    if (!hasCssAssets) {
      problems.push('audit-compat: no CSS assets found in dist/assets — run `npm run build:ui` first');
    }
  }
  // Same fail-closed principle for the generated classic startup bundles:
  // runAudit only audits them when dist/startup exists, so a dist built
  // without them would otherwise green-light without the minified layer.
  const startupDir = join(desktopDist, 'startup');
  if (!existsSync(startupDir) || !readdirSync(startupDir).some((name) => name.endsWith('.js'))) {
    problems.push('audit-compat: no startup bundles found in dist/startup — run `npm run build:ui` first');
  }
  // Same fail-closed principle for the web dist: CI builds it in the same
  // step (build:web) before this audit runs. Absent web artifacts mean the
  // web CSS/bundle layer was never produced, not that it is clean — and an
  // index.html alone is not enough, its CSS and startup layers are checked
  // with the same rigor as the desktop's.
  if (!existsSync(join(webDist, 'index.html'))) {
    problems.push('audit-compat: no web dist found under remote-control-relay/web/dist — run `npm run build:web` first');
    return problems;
  }
  const webAssetsDir = join(webDist, 'assets');
  if (!existsSync(webAssetsDir) || !readdirSync(webAssetsDir).some((name) => name.endsWith('.css'))) {
    problems.push('audit-compat: no CSS assets found in the web dist — run `npm run build:web` first');
  }
  const webStartupDir = join(webDist, 'startup');
  if (!existsSync(webStartupDir) || !readdirSync(webStartupDir).some((name) => name.endsWith('.js'))) {
    problems.push('audit-compat: no startup bundles found in the web dist — run `npm run build:web` first');
  }
  return problems;
}

function parseCliArgs(argv) {
  const options = {};
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    if (flag !== '--dist-dir' && flag !== '--web-dist-dir') {
      throw new Error(`unknown argument: ${flag}`);
    }
    const value = argv[index + 1];
    if (!value || value.startsWith('--')) throw new Error(`${flag} requires a path`);
    options[flag === '--dist-dir' ? 'distDir' : 'webDistDir'] = resolve(value);
    index += 1;
  }
  return options;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const cliOptions = parseCliArgs(process.argv.slice(2));
    const auditOptions = {
      ...(cliOptions.distDir ? { distDir: cliOptions.distDir } : {}),
      ...(cliOptions.webDistDir ? { webDistDir: cliOptions.webDistDir } : {}),
    };
    const violations = runAudit(auditOptions);
    for (const problem of auditDistPresenceProblems({
      desktopDist: auditOptions.distDir ?? distRoot,
      webDist: auditOptions.webDistDir ?? webDistRoot,
    })) {
      console.error(problem);
      process.exitCode = 1;
    }
    if (violations.length) {
      console.error(`audit-compat: ${violations.length} violation(s) against the Safari 14 baseline:`);
      for (const violation of violations) console.error(`  ${violation}`);
      process.exitCode = 1;
    } else if (!process.exitCode) {
      console.log('audit-compat: clean against the Safari 14 baseline');
    }
  } catch (error) {
    console.error(`audit-compat: ${error.message}`);
    process.exitCode = 1;
  }
}
