/**
 * Pure logic for the endpoint model picker (settings feature).
 *
 * Kept JSX-free on purpose: tests/endpoint_model_picker.test.mjs loads this
 * file in a Node `vm` context (same pattern as tests/model_catalog_grouping.test.js),
 * so it must not import React, icons, i18n, or the bridge. The component
 * (endpoint-model-picker.jsx) only renders; every decision about data shape,
 * filtering, badge text, deduplication, and batch capping lives here.
 *
 * Source of truth for the wire shapes: the frozen discovery spec
 * (.discovery-spec.md §2.1) — `EndpointModelsListing` / `DiscoveredModel`
 * arrive with serde snake_case fields from the Rust command.
 */

/** Rows above this count get the filter input rendered (spec §2.6). */
export const FILTER_VISIBLE_ROW_LIMIT = 15;

/** Hard cap for the "add all" batch (spec §2.6: >100 models truncate to 100). */
export const ADD_ALL_BATCH_LIMIT = 100;

/**
 * Format a token count with K/M units, 1000-based like the monitor view's
 * context chip (MonitorView rounds `ctxNum / 1000` + 'K'). Returns '' for
 * missing/invalid values so callers can skip the badge entirely.
 * @param {number|string|null|undefined} value Raw token count (u32 from Rust).
 * @returns {string} e.g. '999', '4K', '262K', '1M', '1.5M'; '' when absent.
 */
export function formatTokensCount(value) {
  const count = Number(value);
  if (!Number.isFinite(count) || count <= 0) return '';
  if (count >= 1000000) {
    const millions = count / 1000000;
    // >=10M drops the decimals (12.04M reads worse than 12M); below that one
    // decimal is kept with a trailing ".0" stripped (1048576 -> '1' -> '1M').
    const text = millions >= 10
      ? String(Math.round(millions))
      : millions.toFixed(1).replace(/\.0$/, '');
    return `${text}M`;
  }
  // Round before branching inside the K band (round-3 review minor):
  // 999999 previously rendered as Math.round(999.999) = '1000K' — the
  // rounded kilos crossing 1000 fold up to '1M'.
  if (count >= 1000) {
    const kilos = Math.round(count / 1000);
    if (kilos >= 1000) return '1M';
    return `${kilos}K`;
  }
  return String(Math.round(count));
}

/**
 * Map a ModelFactSource discriminant onto its i18n key under uiSettingsDetail.
 * @param {string|null|undefined} source 'endpoint' | 'catalog' | anything else.
 * @returns {string|null} i18n key name, or null when no tag should render.
 */
export function factSourceLabelKey(source) {
  if (source === 'endpoint') return 'factSourceEndpoint';
  if (source === 'catalog') return 'factSourceCatalog';
  return null;
}

// ASCII-only case fold — mirrors Rust `to_ascii_lowercase` (REVIEW round-7):
// Unicode `toLowerCase()` also folds non-ASCII homoglyphs (KELVIN SIGN
// U+212A → 'k'), so an `api.deepsee<K-212A>.com/v1` spelling folded onto the
// official host in JS while Rust's ASCII fold kept the host distinct — the
// same split class the round-6 key-layer fix closed for MÜNCHEN hosts, still
// alive at the predicate/route layer. Every comparison below that mirrors a
// Rust `to_ascii_lowercase` (official-host predicates, endpoint-mode and
// vendor route folds) must fold ASCII only.
const asciiLowercaseText = (text) => String(text).replaceAll(/[A-Z]/g, (ch) => ch.toLowerCase());

// Exact Rust `str::trim` edge set (round-38 review finding 6c). Rust
// `str::trim` removes chars with the Unicode White_Space property —
// `char::is_whitespace`, the White_Space table in
// library/core/src/unicode/unicode_data.rs: U+0009..U+000D, U+0020, U+0085,
// U+00A0, U+1680, U+2000..U+200A, U+2028, U+2029, U+202F, U+205F, U+3000.
// JS String.prototype.trim carries the REVERSE divergence on exactly two
// cells: it strips U+FEFF (BOM) but NOT U+0085 (NEL). A `\s`-based strip
// would silently keep the divergence (`\s` INCLUDES U+FEFF and EXCLUDES
// U+0085), so the set is spelled out char by char — loop form like the
// other Rust-shaped strips in this file (the sonar super-linear guard
// rejects the equivalent quantified pattern).
const RUST_TRIM_EDGE = '\t\n\u000B\u000C\r \u0085\u00A0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200A\u2028\u2029\u202F\u205F\u3000';
// WHATWG input preprocessing ("C0 control or space"): U+0000..U+0020 — the
// edge strip the url crate applies INSIDE Url::parse, after the caller's
// str::trim. Kept separate from RUST_TRIM_EDGE: the two strips compose
// sequentially in Rust, and a union set would strip past a boundary the
// Rust pair stops at (a NUL-then-NEL edge parses empty in Rust).
const WHATWG_C0_OR_SPACE_EDGE = Array.from({ length: 0x21 }, (_, index) => String.fromCodePoint(index)).join('');
const stripEdgeChars = (value, edge) => {
  const text = String(value ?? '');
  let start = 0;
  let end = text.length;
  while (start < end && edge.includes(text.charAt(start))) start += 1;
  while (end > start && edge.includes(text.charAt(end - 1))) end -= 1;
  return text.slice(start, end);
};
const rustTrimText = (value) => stripEdgeChars(value, RUST_TRIM_EDGE);
// Tail-only half of the Rust trim (str::trim_end): the same RUST_TRIM_EDGE
// set, applied after each suffix strip — NOT ECMAScript \s, whose set
// differs both ways (U+0085 NEL is Rust whitespace but outside \s; the BOM
// U+FEFF is \s but not Rust whitespace).
const rustTrimEndText = (value) => {
  const text = String(value ?? '');
  let end = text.length;
  while (end > 0 && RUST_TRIM_EDGE.includes(text.charAt(end - 1))) end -= 1;
  return text.slice(0, end);
};

// The canonical coding-plan endpoints `identify_coding_plan_endpoint`
// (src-tauri/src/platform/prefs/model.rs) rewrites a recognized base_url to
// — spelled exactly as the Rust match arms (kept in sync mechanically by
// endpoint_model_picker.test.mjs). Every spelling is already fully
// lowercase, so the JS fold rewrites the probe (the ASCII-lowercased text)
// back into the URL: the same replace normalize_provider_metadata applies.
const CODING_PLAN_CANONICAL_URLS = new Set([
  'https://open.bigmodel.cn/api/coding/paas/v4',
  'https://api.z.ai/api/coding/paas/v4',
  'https://api.kimi.com/coding/v1',
  'https://api.lkeap.cloud.tencent.com/coding/v3',
  'https://tokenhub.tencentmaas.com/plan/v3',
  'https://api.lkeap.cloud.tencent.com/plan/v3',
  'https://ark.cn-beijing.volces.com/api/coding/v3',
  'https://coding.dashscope.aliyuncs.com/v1',
  'https://api.kimi.ai/coding/v1',
  'https://coding-intl.dashscope.aliyuncs.com/v1',
]);

// Mirror the Rust `migrated_minimax_base_url`: deprecated api.minimax.chat
// origin rewrites to api.minimaxi.com at save AND load (ASCII-lowercased
// probe, exact origin or legacy prefix + '/', remainder case preserved).
const migrateMinimaxLegacyOrigin = text => {
  const origin = 'https://api.minimax.chat';
  if (text.length >= origin.length) {
    const probe = asciiLowercaseText(text.slice(0, origin.length));
    if (probe === origin
      && (text.length === origin.length || text.charAt(origin.length) === '/')) {
      return 'https://api.minimaxi.com' + text.slice(origin.length);
    }
  }
  return text;
};

const normalizeBaseUrlKeyRaw = baseUrl => {
  // Linear index scan instead of a /\/+$/ regex: sonarjs/super-linear-regex
  // flags the trailing-slash strip, and the index scan is just as clear
  // while staying O(N) on adversarial all-slash input (a slice-per-slash
  // loop re-copies the whole tail every round). '/' is one UTF-16 unit
  // (U+002F) and never occurs inside a surrogate pair, so the unit compare
  // is the exact Rust char compare. The
  // scheme+authority lowercases at the end of this function (hosts are
  // case-insensitive); the path keeps its case — see the fold at the
  // bottom for the RFC 3986 contract.
  let text = rustTrimText(String(baseUrl || ''));
  let end = text.length;
  while (end > 0 && text.charAt(end - 1) === '/') end -= 1;
  text = text.slice(0, end);
  // Mirror the Rust persistence normalization (strip_chat_completions_suffix,
  // src-tauri/src/platform/prefs/model.rs): upsert_model rewrites a
  // /chat/completions-suffixed URL to its base before the record is ever
  // listed, so the dedup key must fold the same suffix or a booking made from
  // the raw form URL can never match its own canonical listed record — the
  // false already-exists guard would then survive the record's deletion for
  // the whole session (review P2: full-URL → canonical list → delete →
  // re-add). The suffix matches case-insensitively on a folded copy with the
  // prefix case preserved. IDEMPOTENT fold (review P2, the triple-suffix
  // witness): the native pipeline strips at several stages
  // (normalize_model_record, upsert_model's record pass, the whole-list save
  // pass), so a single strip let a `.../chat/completions/chat/completions/
  // chat/completions` form key judge an INTERMEDIATE url while persistence
  // landed at the bare /v1 identity — loop to the suffix-free form, the same
  // contract as the Rust arm.
  // Round-38 review (finding 7): the fold used to lowercase the FULL string
  // on every iteration — O(N²) on repeated suffixes (an 850KB URL measured
  // seconds). Only the 17-char tail decides the match: fold that slice
  // per iteration with the ASCII-only helper (linear overall, and the same
  // fold set as the Rust strip's to_ascii_lowercase probe — a Unicode
  // toLowerCase would over-fold a homoglyph tail onto the suffix where the
  // Rust strip keeps it).
  const COMPLETIONS_SUFFIX = '/chat/completions';
  while (asciiLowercaseText(text.slice(-COMPLETIONS_SUFFIX.length)) === COMPLETIONS_SUFFIX) {
    text = text.slice(0, -COMPLETIONS_SUFFIX.length);
    // The strip exposes a fresh trailing slash (a repeated separator before
    // the completion path, "/v1//chat/completions") and can expose trailing
    // whitespace of the original (wrapped paste) — mirror the Rust
    // per-iteration trim(): whitespace first, then the exposed slashes, so
    // the key matches the canonical listed identity.
    text = rustTrimEndText(text);
    let tailEnd = text.length;
    while (tailEnd > 0 && text.charAt(tailEnd - 1) === '/') tailEnd -= 1;
    text = text.slice(0, tailEnd);
  }
  // Mirror the Rust persistence migration (migrated_minimax_base_url,
  // src-tauri/src/platform/prefs/model.rs): the deprecated api.minimax.chat
  // origin is rewritten to api.minimaxi.com at save AND load, so a
  // legacy-origin form URL and its migrated listed record are ONE endpoint
  // in the persisted identity space — without this fold the second
  // legacy-form save passes the guard and lands a duplicate pair (review
  // P2: a legacy endpoint and its replacement compare as different
  // identities here while the native writer normalizes both to the same
  // endpoint and inserts by record id). Byte-identical swap: exact-origin
  // match, or legacy prefix with a following '/', remainder case preserved
  // (the Rust comparison also ASCII-lowercases; the trailing lowercase
  // below folds the key either way).
  text = migrateMinimaxLegacyOrigin(text);
  // Mirror the Rust persistence identification (identify_coding_plan_endpoint,
  // src-tauri/src/platform/prefs/model.rs): a recognized coding-plan endpoint
  // is REWRITTEN to its canonical spelling by normalize_provider_metadata —
  // the identifier strips the completion suffix, ASCII-lowercases the WHOLE
  // URL, matches the canonical literal exactly, and REPLACES the stored
  // base_url with it. A mixed-case path spelling (`/api/CODING/paas/v4`)
  // therefore persists as the canonical lowercase row in Rust, so the form
  // key must fold the same rewrite or the mixed-case save passes the guard
  // and the native writer lands both at one canonical identity — a duplicate
  // the frontend booked as two distinct endpoints (round-38 review finding
  // 6a: stale booking). The probe runs on the suffix-stripped `text`, the
  // same shape the Rust identifier sees inside normalize_provider_metadata;
  // the fold is exact-equality on the ASCII-lowercased WHOLE text (scheme,
  // host AND path — the Rust probe lowercases everything), so non-canonical
  // paths (`/api/CODING/other`) never match, mirroring the Rust match arms.
  // Mechanically pinned against the Rust arms in
  // endpoint_model_picker.test.mjs (the vendor-table pattern).
  const codingPlanProbe = asciiLowercaseText(text);
  if (CODING_PLAN_CANONICAL_URLS.has(codingPlanProbe)) {
    text = codingPlanProbe;
  }
  // Preserve case-sensitive userinfo and paths. Only scheme/host are
  // case-folded, and ASCII-only like the Rust `to_ascii_lowercase` (a
  // Unicode `toLowerCase` folded `MÜNCHEN`/`münchen` hosts to one key while
  // Rust kept them distinct — round-6 review; the ASCII fold restores
  // agreement). The no-scheme arm stays Unicode: the Rust arm it mirrors
  // (`to_lowercase`) is Unicode too. An explicit default port is the same
  // transport endpoint.
  const schemeEnd = text.indexOf('://');
  if (schemeEnd === -1) return text.toLowerCase();
  const asciiLowercase = asciiLowercaseText;
  const scheme = asciiLowercase(text.slice(0, schemeEnd));
  const authorityStart = schemeEnd + 3;
  const authorityEndRel = text.slice(authorityStart).search(/[/?#]/);
  const authorityEnd = authorityEndRel === -1 ? text.length : authorityStart + authorityEndRel;
  const authority = text.slice(authorityStart, authorityEnd);
  const hostStart = authority.lastIndexOf('@') + 1;
  let hostPort = asciiLowercase(authority.slice(hostStart));
  const defaultPort = scheme === 'http' ? '80' : (scheme === 'https' ? '443' : '');
  const bracketEnd = hostPort.startsWith('[') ? hostPort.indexOf(']') : -1;
  const hostColon = hostPort.lastIndexOf(':');
  const hasSingleHostColon = hostPort.indexOf(':') === hostColon;
  const hostLength = hostPort.startsWith('[')
    ? (bracketEnd === -1 ? hostPort.length : bracketEnd + 1)
    : (hasSingleHostColon && hostColon !== -1 ? hostColon : hostPort.length);
  const validAuthority = !hostPort.startsWith('[') || bracketEnd !== -1;
  if (defaultPort && validAuthority && (hostPort.startsWith('[') || hasSingleHostColon)
    && hostPort.slice(hostLength) === `:${defaultPort}`) {
    hostPort = hostPort.slice(0, hostLength);
  }
  return `${scheme}://${authority.slice(0, hostStart)}${hostPort}${text.slice(authorityEnd)}`;
};

// The foundation `is_bare_https_authority` comparison (prefs/mod.rs
// `is_bare_https_authority_base_url`), hand-parser style like the other
// Rust-shaped parsers in this file: leading/trailing whitespace trimmed
// (the exact Rust str::trim set), ALL trailing slashes trimmed, then the
// scheme and the AUTHORITY — the whole remainder after the FIRST `://`,
// exactly Rust's split_once — compared with the ASCII case folded. No
// port strip and no path inspection: an explicit `:443` spelling (the
// authority is `host:443`, not `host`) or any path-bearing neighbor fails,
// the same fail-closed shape as the Rust gate arms.
const isBareHttpsAuthorityBaseUrl = (baseUrl, expectedAuthority) => {
  let text = rustTrimText(String(baseUrl || ''));
  let end = text.length;
  while (end > 0 && text.charAt(end - 1) === '/') end -= 1;
  text = text.slice(0, end);
  const schemeEnd = text.indexOf('://');
  if (schemeEnd === -1) return false;
  return asciiLowercaseText(text.slice(0, schemeEnd)) === 'https'
    && asciiLowercaseText(text.slice(schemeEnd + 3)) === asciiLowercaseText(expectedAuthority);
};

// The moonshot bare-host fold arm — the JS mirror of `canonical_url_key`'s
// `is_bare_https_authority_base_url` arms (prefs/model.rs, round-10 982
// P2-3): a bare official moonshot host and its `/v1` spelling dial the SAME
// endpoint (the transport appends `/v1` to a version-less base), so the
// booking key folds the pair onto the `/v1` canonical form exactly like the
// Rust identity key — a bare-host draft and its persisted `/v1` row are one
// identity. The pre-strip chain is the same JS-only extra the other fold
// arms carry: Rust probes the persistence-normalized probe
// (strip_chat_completions_suffix) while this mirror receives the RAW form
// input, so the arm strips what Rust never sees (entry str::trim + trailing
// slashes, then suffix strips that re-trim the exposed whitespace and
// slashes each round) or `https://api.moonshot.ai/chat/completions` would
// book the raw-host key while persistence lands the `/v1` identity. The
// bare comparison itself stays fail-closed (see the helper above): `:443`,
// other paths and HTTP downgrades fall through to the raw key.
const bareHostKeyFold = (baseUrl, host) => {
  let text = rustTrimText(String(baseUrl || ''));
  let end = text.length;
  while (end > 0 && text.charAt(end - 1) === '/') end -= 1;
  text = text.slice(0, end);
  // ASCII fold of the 17-char tail per iteration (round-38 finding 7
  // linearization, the same shape as the raw chain above).
  while (asciiLowercaseText(text.slice(-'/chat/completions'.length)) === '/chat/completions') {
    text = text.slice(0, -'/chat/completions'.length);
    // Exposed whitespace first, then the exposed slashes — the Rust
    // per-iteration order.
    text = rustTrimEndText(text);
    let tailEnd = text.length;
    while (tailEnd > 0 && text.charAt(tailEnd - 1) === '/') tailEnd -= 1;
    text = text.slice(0, tailEnd);
  }
  return isBareHttpsAuthorityBaseUrl(text, host);
};

/**
 * Identity endpoint key — mirrors the Rust `canonical_url_key`: the raw
 * canonical line above is path-preserving (a path segment may be a tenant
 * id), but the OFFICIAL endpoints are already folded by their route
 * predicates. Arm order mirrors the Rust fold exactly: the OpenAI host
 * folds the bare host and `/v1` (`/beta` keeps a path-bearing key there —
 * that predicate strips `/v1` only); the official DeepSeek `/beta` surface
 * folds to its OWN canonical key (a distinct wire — `beta/chat/completions`
 * with `function.strict` kept; folding it onto the origin merged two API
 * surfaces into one selectable row, round-11 finding 5); the DeepSeek
 * non-beta spellings (origin, `/v1`) fold to the canonical origin; the
 * bare official moonshot hosts (`https://api.moonshot.ai` /
 * `https://api.moonshot.cn`, round-10 982 P2-3) fold onto their `/v1`
 * spelling — one wire (the transport appends `/v1` to a version-less
 * base), one booking, with `:443`/other-path/HTTP neighbors failing
 * closed like the Rust bare helper; and
 * `SavedModel::effective_route` folds those spellings to their routes
 * (`""` Chat for DeepSeek — both halves, since the beta surface is still
 * the Deepseek Chat provider; GPT/OpenAI records at `api.openai.com` ride
 * `openai_responses`). Keeping the path in the identity key let those
 * spellings persist as separate rows that all ride one runtime route — the
 * "two rows, one route" shape this identity contract exists to prevent.
 *
 * The fold decision probes the form the route predicates actually see — the
 * raw input (these JS predicates strip the completion suffix themselves),
 * NOT the port-stripped canonical key. Probing the key merged spellings the
 * route predicates did not treat as one endpoint (REVIEW fixwave
 * REQUIRED). The DeepSeek predicates normalize EXACTLY like the foundation
 * (`trim_end_matches('/')` + ASCII case): no whitespace trim, no `:443`
 * strip, no suffix fixpoint — so `:443` and path-composed spellings are
 * OUTSIDE the official family in both layers now, and their route falls to
 * the record's preset arm. Residual family (round-11 finding 5 doc true-up;
 * the reopened duplicate-row cells are tracked in #992): the raw key above
 * still omits the default port, so a bare `:443` spelling folds onto the
 * origin KEY and `:443/beta` onto the beta KEY even though the predicates
 * answer false; `:443/v1`, `/v1/beta`, `/beta/v1` and `:443/beta/v1` keep
 * path-bearing keys. The OpenAI host folds origin/`:443`/`/v1` (case
 * variants included) and keeps `/beta` and non-default ports (`:8443`)
 * distinct — all in BOTH layers.
 */
const normalizeBaseUrlKey = baseUrl => {
  const key = normalizeBaseUrlKeyRaw(baseUrl);
  const routeProbe = migrateMinimaxLegacyOrigin(rustTrimText(String(baseUrl || '')));
  if (isOfficialOpenaiBaseUrl(routeProbe)) return 'https://api.openai.com';
  if (isOfficialDeepSeekBetaBaseUrl(routeProbe)) return 'https://api.deepseek.com/beta';
  if (isOfficialDeepSeekBaseUrl(routeProbe)) return 'https://api.deepseek.com';
  // After the deepseek non-beta arm, before the raw fallthrough — the same
  // position as the Rust canonical_url_key arms: a bare official moonshot
  // host books its `/v1` identity (bareHostKeyFold).
  if (bareHostKeyFold(routeProbe, 'api.moonshot.ai')) return 'https://api.moonshot.ai/v1';
  if (bareHostKeyFold(routeProbe, 'api.moonshot.cn')) return 'https://api.moonshot.cn/v1';
  if (bareHostKeyFold(routeProbe, 'api.minimax.io')) return 'https://api.minimax.io/v1';
  if (bareHostKeyFold(routeProbe, 'api.minimaxi.com')) return 'https://api.minimaxi.com/v1';
  return key;
};

/**
 * Mirror of `prefs::model::openai_responses_wire_model` (string-taking; the
 * model-catalog.js twin `isOpenaiResponsesWireModel` takes the record):
 * GPT ids for which the official OpenAI endpoint rides the Responses wire.
 * Hand-typed ids outside the prefix set keep the Chat wire. This module
 * must stay import-free (the vm logic tests load it directly), so the
 * prefix list is kept equal to the Rust/bridge list by
 * endpoint_model_picker.test.mjs instead of by a shared import.
 * @param {string|null|undefined} modelId Wire model id.
 * @returns {boolean} Whether the id matches the catalog Responses prefix set.
 */
/**
 * Vendor stamps the engine dispatch resolves BEFORE the preset match
 * (prefs/model.rs `vendor_provider`, consumed by bridge.rs
 * `Bridge::provider`): the value is the identity route key the record
 * actually rides (`''` = a Chat provider; `'anthropic_messages'` = the
 * native Messages arm). A vendor MISSING from this map is unrecognized —
 * the dispatch maps it to `None` and continues to the preset match, so
 * the identity fold takes the same preset fallback (Jensen 16:18Z P2;
 * booking every nonempty stamp as Chat falsely collides an unknown relay
 * on an Anthropic preset with a vendorless Chat sibling at the same
 * (model, base_url)). The siliconflow CN/COM fork is resolved from the
 * base URL by the dispatch; both spellings ride Chat either way, so one
 * entry covers it. Mechanical cross-language pin:
 * endpoint_model_picker.test.mjs extracts the Rust match-arm spellings
 * and compares them with this map's keys.
 */
export const VENDOR_ROUTE_BY_PROVIDER_GROUP = {
  deepseek: '',
  kimi: '',
  moonshot: '',
  glm: '',
  zai: '',
  zhipu: '',
  minimax: '',
  openrouter: '',
  siliconflow: '',
  mimo: '',
  xiaomi: '',
  'xiaomi-mimo': '',
  doubao: '',
  volcengine: '',
  anthropic: 'anthropic_messages',
  claude: 'anthropic_messages',
  xai: '',
  grok: '',
  qwen: '',
  tencent: '',
  openai: '',
  gemini: '',
  google: '',
};

const RECOGNIZED_EXPLICIT_MODES = new Set([
  'openai_responses',
  'chat',
  'full_chat_completions',
  'anthropic',
  'anthropic_messages',
]);

export function isOpenaiResponsesWireModelId(modelId) {
  const lower = rustTrimText(String(modelId || '')).toLowerCase();
  return lower.startsWith('gpt-6')
    || lower.startsWith('gpt-5.6')
    || lower.startsWith('gpt-5.5')
    || lower.startsWith('gpt-5.4-mini');
}

/**
 * Mirror of `prefs::model::is_official_openai_base_url` (src-tauri/src/platform/prefs/model.rs): trim, strip every
 * trailing slash, lowercase, then strip `/v1` suffixes, and require the
 * official host. The lowercase runs AFTER the slash strip and BEFORE the
 * `/v1` strip (same order as the Rust arm), so `https://api.openai.com/V1/`
 * normalizes to the official form. Aggregator or private hosts keep the
 * Chat wire — a hand-edited `preset = "openai"` record must not silently
 * change protocol just because its id looks like a GPT model.
 * @param {string|null|undefined} baseUrl Endpoint base URL.
 * @returns {boolean} Whether the URL is the official OpenAI endpoint.
 */
export function isOfficialOpenaiBaseUrl(baseUrl) {
  // Loop form, not regex: trim_end_matches strips the suffix REPEATEDLY
  // (Rust semantics — `…/v1/v1` folds to the official host), and the
  // sonar super-linear guard rejects the equivalent quantified pattern.
  let normalized = rustTrimText(String(baseUrl || ''));
  // Same linear index-scan tail-slash strip as the key chain (O(N) on
  // all-slash input; '/' is a single UTF-16 unit, U+002F).
  let end = normalized.length;
  while (end > 0 && normalized.charAt(end - 1) === '/') end -= 1;
  normalized = normalized.slice(0, end);
  // Round-16b (zhuowp P2): the form side feeds this predicate the RAW
  // endpoint input, which may be the full completion URL
  // (`…/v1/chat/completions`) — persistence rewrites that to its base
  // (strip_chat_completions_suffix, prefs/model.rs) before the record is
  // ever listed, and the dedup URL key already folds the same suffix
  // (normalizeBaseUrlKey). Fold it here too (idempotent loop — the native
  // pipeline strips at several stages, each re-trimming the slash), or an
  // official GPT entry typed by its completion URL derives a Chat route on
  // the form side while the saved record derives Responses, and the
  // identity splits around the same wire. The Rust arm needs no fold: it
  // only ever sees the persistence-normalized stored base_url. The loop
  // mirrors the Rust fold's shape: tail slashes first, then suffix strips
  // that re-trim the exposed separator each round. ASCII fold of the tail
  // slice per iteration (round-38 finding 7: the full-string lowercase per
  // pass was O(N²); the 17-char tail decides the match, ASCII-only like the
  // Rust arm's to_ascii_lowercase).
  while (asciiLowercaseText(normalized.slice(-'/chat/completions'.length)) === '/chat/completions') {
    normalized = normalized.slice(0, -'/chat/completions'.length);
    // Rust per-iteration trim(): exposed whitespace before the slash run
    // (wrapped paste) is trimmed first, then the slashes.
    normalized = rustTrimEndText(normalized);
    let tailEnd = normalized.length;
    while (tailEnd > 0 && normalized.charAt(tailEnd - 1) === '/') tailEnd -= 1;
    normalized = normalized.slice(0, tailEnd);
  }
  // REVIEW round-7: ASCII-only fold, like Rust to_ascii_lowercase (Unicode
  // toLowerCase folds the U+212A homoglyph and over-folded here).
  normalized = asciiLowercaseText(normalized);
  while (normalized.endsWith('/v1')) normalized = normalized.slice(0, -3);
  // REVIEW round-2 (option B): fold the explicit default port where the
  // transport already does — `https://api.openai.com:443` IS
  // `https://api.openai.com` on the wire, so the route must not depend on
  // the port spelling (the identity key follows the route outcome; see the
  // Rust arm for the near-miss guards). A non-default port (`:8443`) stays
  // distinct.
  if (normalized.endsWith(':443')) normalized = normalized.slice(0, -':443'.length);
  return normalized === 'https://api.openai.com';
}

/**
 * The official DeepSeek surface a base URL belongs to — the JS mirror of the
 * Rust `prefs::model::deepseek_official_surface`
 * (src-tauri/src/platform/prefs/model.rs), the shared normalizer behind
 * `isOfficialDeepSeekBaseUrl` / `isOfficialDeepSeekBetaBaseUrl`. The
 * foundation's canonical tables (`DEEPSEEK_CANONICAL_BETA_URLS` vs
 * `DEEPSEEK_CANONICAL_NON_BETA_URLS`) are mirrored exactly: normalization is
 * `trim_end_matches('/')` + an ASCII-only case fold — NO whitespace trim, NO
 * explicit-default-port strip, NO `/beta`+`/v1` suffix fixpoint (the former
 * app predicate's extra folds were RESCINDED with the round-11 finding 5
 * foundation alignment — the foundation never treated those spellings as
 * official; the reopened duplicate-row cells are tracked in #992).
 * Membership is exactly three spellings in total (the non-beta surface
 * holds two, the beta surface one), plus their
 * trailing-slash and ASCII-case variants (the fold runs before the compare):
 * - non-beta: `https://api.deepseek.com`, `https://api.deepseek.com/v1`
 * - beta: `https://api.deepseek.com/beta` — a DISTINCT wire surface
 *   (`beta/chat/completions`, `function.strict` kept), never folded onto
 *   the origin.
 * Everything else — `:443` spellings, `/beta/v1`, `/v1/beta`, padded URLs,
 * query/fragment tails, other paths — is outside the official family, like
 * the foundation. Residuals disclosed at the Rust gate's doc: the raw key's
 * default-port omission still folds a bare `:443` (and `:443/beta`) onto
 * the origin (beta) KEY while the predicate answers false and dispatch
 * falls to the record's preset arm; `:443/v1`, `/v1/beta`, `/beta/v1` and
 * `:443/beta/v1` keep path-bearing keys (#992).
 *
 * The one JS-only extra is the repeated `/chat/completions` pre-strip below.
 * It is legitimate here, not drift — Rust's identity/dispatch only ever
 * probes the persistence-normalized stored `base_url` (suffix already
 * stripped, `prefs::model::strip_chat_completions_suffix` /
 * `normalize_provider_metadata`), while this mirror receives the RAW form
 * input, so it must normalize what Rust never sees (the catalog twin's
 * comment in model-catalog.js documents the same rationale). The loop keeps
 * the Rust strip's shape: entry `str::trim` + trailing slashes
 * (trim_url_tail), then suffix strips that re-trim the exposed separator
 * each round, each match decided by the ASCII-lowercased 17-char tail slice
 * only (round-38 finding 7 linearization; byte-identical to a per-pass full
 * lowercase). The predicate proper runs AFTER the strip and does NOT trim
 * whitespace — exactly the Rust split (the strip layer trims, the surface
 * predicate only folds case and trailing slashes).
 * @param {string|null|undefined} baseUrl Endpoint base URL.
 * @returns {'non-beta'|'beta'|null} The official surface, or null.
 */
function deepseekOfficialSurface(baseUrl) {
  // JS-only extra vs the Rust predicate — see the JSDoc: a pasted
  // `…/v1/chat/completions` must fold like its normalized form. The entry
  // trim is the strip layer's trim_url_tail (str::trim + trailing
  // slashes), the same first link as the Rust pipeline.
  let routeProbe = rustTrimText(String(baseUrl || ''));
  // Same linear index-scan tail-slash strip as the key chain (O(N) on
  // all-slash input; '/' is a single UTF-16 unit, U+002F).
  let end = routeProbe.length;
  while (end > 0 && routeProbe.charAt(end - 1) === '/') end -= 1;
  routeProbe = routeProbe.slice(0, end);
  // Loop form, not regex: the sonar super-linear guard rejects the
  // equivalent quantified pattern. ASCII fold of the tail slice per
  // iteration (round-38 finding 7: the full-string lowercase per pass was
  // O(N²); the 17-char tail decides the match, ASCII-only like the Rust
  // arm's to_ascii_lowercase).
  while (asciiLowercaseText(routeProbe.slice(-'/chat/completions'.length)) === '/chat/completions') {
    routeProbe = routeProbe.slice(0, -'/chat/completions'.length);
    // The strip exposes a fresh trailing slash (a repeated separator before
    // the completion path, "/v1//chat/completions") and can expose trailing
    // whitespace of the original (wrapped paste) — re-trim both before the
    // next suffix check, like the Rust per-iteration chain (whitespace
    // first, then the slashes).
    routeProbe = rustTrimEndText(routeProbe);
    let tailEnd = routeProbe.length;
    while (tailEnd > 0 && routeProbe.charAt(tailEnd - 1) === '/') tailEnd -= 1;
    routeProbe = routeProbe.slice(0, tailEnd);
  }
  // The Rust surface predicate itself (round-11 finding 5):
  // trim_end_matches('/') + ASCII fold ONLY. No whitespace trim — the KEY
  // chain's rustTrim is a separate concern and stays in normalizeBaseUrlKey;
  // no `:443` strip; no `/beta`+`/v1` fixpoint (RESCINDED with the
  // foundation alignment — see the JSDoc).
  let slashEnd = routeProbe.length;
  while (slashEnd > 0 && routeProbe.charAt(slashEnd - 1) === '/') slashEnd -= 1;
  routeProbe = routeProbe.slice(0, slashEnd);
  // ASCII-only fold, like Rust to_ascii_lowercase (Unicode toLowerCase
  // folds the U+212A KELVIN homoglyph and over-folded — the round-7 fix).
  const normalized = asciiLowercaseText(routeProbe);
  if (normalized === 'https://api.deepseek.com' || normalized === 'https://api.deepseek.com/v1') {
    return 'non-beta';
  }
  if (normalized === 'https://api.deepseek.com/beta') return 'beta';
  return null;
}

/**
 * Official-DeepSeek endpoint check — the JS mirror of the Rust
 * `prefs::model::is_official_deepseek_base_url`: the UNION of BOTH official
 * surfaces (non-beta origin//v1 AND `/beta`). This is the dispatch shape
 * (`bridge::provider` returns `deepseek` before any vendor metadata is read
 * and the Responses remap stays suppressed there; prefs
 * `SavedModel::effective_route` folds every official-host spelling to the
 * empty Chat key), so the identity fold must converge `vendor = claude`
 * `openai_compatible` records and Deepseek-preset records — including ones
 * on the beta surface — on the same DeepSeek Chat key instead of growing
 * two selectable rows for one runtime route.
 * @param {string|null|undefined} baseUrl Endpoint base URL.
 * @returns {boolean} Whether the URL is either official DeepSeek surface.
 */
export function isOfficialDeepSeekBaseUrl(baseUrl) {
  return deepseekOfficialSurface(baseUrl) !== null;
}

/**
 * The `/beta` half of the official DeepSeek family — the JS mirror of the
 * Rust `prefs::model::is_official_deepseek_beta_base_url`. The foundation
 * treats `/beta` as a DISTINCT wire (`beta/chat/completions` with
 * `function.strict` kept, `DEEPSEEK_CANONICAL_BETA_URLS`), so the identity
 * key must never fold it onto the non-beta origin: the booking key
 * (normalizeBaseUrlKey) checks this arm BEFORE the origin arm, mirroring
 * the Rust canonical_url_key arm order, and `/beta` keeps its own
 * canonical key (two selectable rows for origin vs `/beta`, each riding
 * the Deepseek Chat route).
 * @param {string|null|undefined} baseUrl Endpoint base URL.
 * @returns {boolean} Whether the URL is the official DeepSeek beta surface.
 */
export function isOfficialDeepSeekBetaBaseUrl(baseUrl) {
  return deepseekOfficialSurface(baseUrl) === 'beta';
}

/**
 * Effective wire route of a model configuration (review P2 r10): the
 * identity's protocol dimension is the ACTUAL wire, not endpoint_mode as a
 * proxy. endpoint_mode is authoritative when set; otherwise the preset
 * selects the wire — `openai_responses` runs the Responses protocol
 * (openai_responses_wire_model) while every other preset (including the
 * custom `openai_compatible`) runs Chat Completions. The two custom catalog
 * choices both leave endpoint_mode empty, so deriving from the preset is
 * what lets a Chat and a Responses configuration coexist for the same
 * gateway base URL/model.
 *
 * Round-16 (zhuowp P2): the official OpenAI catalog entry is NOT a Chat
 * configuration. The engine remaps `preset = "openai"` × a Responses wire
 * model × the official host to the Responses wire
 * (bridge.rs `uses_responses_wire`), so the identity must fold the same
 * three facts — otherwise the official `gpt-6.1-sol` entry and the same
 * destination added through the custom Responses form save as two rows
 * for one wire. Non-GPT ids and aggregator hosts stay Chat, and the
 * recognized explicit endpoint_mode still wins over the derived arm. This form-side
 * fold takes the four UI inputs only; the vendor-stamped leg of the
 * engine's route check is carried by the record fold below
 * (savedModelEffectiveRoute), which mirrors SavedModel::effective_route.
 * @param {string|null|undefined} endpointMode Persisted endpoint_mode ('' = derive from preset).
 * @param {string|null|undefined} preset SavedModel preset id.
 * @param {string|null|undefined} [modelId] Wire model id (Responses-arm gate).
 * @param {string|null|undefined} [baseUrl] Endpoint base URL (Responses-arm gate).
 * @returns {string} Route key ('' = default Chat Completions wire).
 */
export function effectiveRouteKey(endpointMode, preset, modelId, baseUrl, vendor) {
  const explicit = asciiLowercaseText(rustTrimText(endpointMode || ''));
  if (explicit) {
    // Recognized declarations map to the actual vendor/preset wire.
    // Unknown metadata falls through to the derived compatibility path.
    if (explicit === 'openai_responses') return 'openai_responses';
    if (RECOGNIZED_EXPLICIT_MODES.has(explicit)) {
      const mapped = asciiLowercaseText(rustTrimText(vendor || ''));
      const recognized = Object.prototype.hasOwnProperty.call(
        VENDOR_ROUTE_BY_PROVIDER_GROUP,
        mapped,
      )
        ? VENDOR_ROUTE_BY_PROVIDER_GROUP[mapped]
        : undefined;
      if (recognized !== undefined) return recognized;
      return preset === 'anthropic' ? 'anthropic_messages' : '';
    }
    // Unknown metadata follows the derived route for backward compatibility.
  }
  // Three-protocol fold (review P2): the Responses preset runs the
  // Responses wire, the anthropic preset runs the native Messages wire,
  // and every other preset runs Chat Completions. Messages and Chat are
  // two legal configurations for one (model, base_url), so the identity
  // must carry the effective protocol.
  if (preset === 'openai_responses') return 'openai_responses';
  if (preset === 'anthropic') return 'anthropic_messages';
  // Round-16 (zhuowp P2): official OpenAI catalog entries ride the
  // Responses wire for catalog GPT ids (bridge.rs uses_responses_wire) —
  // the identity has to say so or the official entry and the custom
  // Responses form collapse into two rows for the same destination.
  if (preset === 'openai'
    && isOpenaiResponsesWireModelId(modelId)
    && isOfficialOpenaiBaseUrl(baseUrl)) {
    return 'openai_responses';
  }
  return '';
}

/**
 * Effective wire route of a saved record (the same fold as the Rust
 * SavedModel::effective_route — the native resolver/upsert/destination
 * checks compare this dimension). The record fold carries one input the
 * form side never sees: a `vendor = "openai"` stamp outside the openai
 * preset (engine is_openai_route's second leg). UI lanes cannot produce
 * that pairing — vendor stamps come from catalog groups where the openai
 * vendor implies the openai preset — but CLI/native-created records can,
 * so the record-derived key books mirror the engine fold exactly.
 *
 * Recognized explicit modes are resolved before the derived arms. Unknown
 * values retain the derived routing used before explicit modes were honored.
 * @param {{endpoint_mode?: string|null, preset?: string|null, model?: string|null, base_url?: string|null, vendor?: string|null}} model SavedModel-shaped record.
 * @returns {string} Route key ('' = default Chat Completions wire).
 */
export function savedModelEffectiveRoute(model) {
  const record = model || {};
  // Official DeepSeek override FIRST (zhuowp 03:29Z P2 + JensenChen28
  // 03:47Z P2 independent witness, mirror of the Rust effective_route's first arm): the dispatch pins provider=deepseek
  // on the official base before reading endpoint_mode or vendor metadata,
  // and the Responses remap is suppressed there — every record on this
  // base rides the DeepSeek Chat wire, so the identity converges on the
  // empty Chat key regardless of a retained claude stamp, an
  // openai_responses preset, or an explicit mode spelling.
  if (isOfficialDeepSeekBaseUrl(record.base_url)) return '';
  if (rustTrimText(record.endpoint_mode || '')) {
    const explicit = rustTrimText(record.endpoint_mode).toLowerCase();
    if (RECOGNIZED_EXPLICIT_MODES.has(explicit)) {
      return effectiveRouteKey(explicit, record.preset, record.model, record.base_url, record.vendor);
    }
  }
  // Omitted-mode arm mirrors the ENGINE'S FULL COMPOSITE (Jensen 18:51Z P2
  // + the two follow-ups): engine_route_provider = uses_responses_wire()
  // FIRST, provider() second. So: ① the openai_responses preset's gate
  // precedes any vendor fold (a claude stamp on it rides the Responses
  // wire — the explicit-`chat` sibling is the genuinely-Messages config);
  // ② the catalog remap's openai participant is the LITERAL openai stamp
  // or the openai preset (canonical aliases that merely map to the openai
  // provider do not qualify); ③ only then does the recognized-vendor fold
  // apply — the same fold the explicit arm books, so a vendor-owned
  // Messages record and its retained-`chat` sibling converge on one
  // identity. Own-property membership keeps inherited names
  // ('constructor'/'__proto__') unrecognized.
  if (record.preset === 'openai_responses') return 'openai_responses';
  // REVIEW round-8 (review MAJOR follow-up): ASCII-only fold — this mirrors
  // effective_route's vendor fold (`to_ascii_lowercase`, prefs/mod.rs);
  // `effectiveRouteKey`'s explicit arm also folds through
  // `asciiLowercaseText`, while the record-level explicit-mode check above
  // intentionally keeps Rust `effective_route`'s Unicode `mode.to_lowercase()`
  // parity (recognized mode literals contain no homoglyph-foldable char).
  // Unicode toLowerCase folded a U+212A homoglyph ('ʞimi' → 'kimi') onto a
  // recognized vendor route here while the Rust record fold kept it
  // unrecognized and rode the preset fallback (pinned in the picker test).
  const mappedVendor = asciiLowercaseText(rustTrimText(typeof record.vendor === 'string' ? record.vendor : ''));
  const vendorRoute = Object.prototype.hasOwnProperty.call(
    VENDOR_ROUTE_BY_PROVIDER_GROUP,
    mappedVendor,
  )
    ? VENDOR_ROUTE_BY_PROVIDER_GROUP[mappedVendor]
    : undefined;
  if ((record.preset === 'openai' || mappedVendor === 'openai')
    && isOpenaiResponsesWireModelId(record.model)
    && isOfficialOpenaiBaseUrl(record.base_url)) {
    return 'openai_responses';
  }
  if (vendorRoute !== undefined) return vendorRoute;
  return effectiveRouteKey(null, record.preset, record.model, record.base_url);
}

/**
 * Effective wire route of a FORM DRAFT (round-16b, zhuowp P2): the same
 * fold as the saved record (savedModelEffectiveRoute) applied to the five
 * inputs the form retains — endpoint_mode, preset, model, base_url AND the
 * retained vendor stamp. The vendor-stamped leg only fires for records
 * whose vendor says openai while the preset does not (CLI/native-created
 * records can carry that pairing; UI catalog groups cannot), but editing
 * such a record in the UI is a normal lane — and the draft must be judged
 * through the SAME fold the save will land, or a vendor-stamped Responses
 * entry is compared as Chat and can phantom-conflict with an unrelated
 * Chat entry on the same (model, base_url), disabling Save for a legal
 * edit. With an empty vendor this is exactly effectiveRouteKey (the vendor
 * leg cannot fire), so every non-vendor draft keeps its existing key.
 * @param {string|null|undefined} endpointMode Draft endpoint_mode ('' = derive from preset).
 * @param {string|null|undefined} preset Draft preset id.
 * @param {string|null|undefined} modelId Draft wire model id.
 * @param {string|null|undefined} baseUrl Draft base URL (raw form input; the
 *   official-host gate folds the completion-URL suffix itself).
 * @param {string|null|undefined} vendor Retained vendor stamp (may be '').
 * @returns {string} Route key ('' = default Chat Completions wire).
 */
export function draftEffectiveRoute(endpointMode, preset, modelId, baseUrl, vendor) {
  return savedModelEffectiveRoute({
    endpoint_mode: endpointMode || null,
    preset: preset || null,
    model: modelId,
    base_url: baseUrl,
    vendor: vendor || null,
  });
}

/**
 * Dedup key for one model entry: (model id + base_url), case-insensitive on
 * the id AND on the URL, trailing-slash-insensitive on the URL (spec §2.6
 * batch dedup rule; ids already fold via toLowerCase, the URL folds here).
 * '\n' separates the parts so an id can never collide across base URLs.
 *
 * URL canonical fold (review P2): a /chat/completions suffix is stripped
 * exactly like the Rust persistence arm (normalize_provider_metadata), so a
 * raw-form key and the canonical listed record share one key — dedup,
 * in-flight bookings, and the settled-book retirement all compare the same
 * identity space Rust persists.
 *
 * Preset-driven `:latest` fold (round-2 review minor-17, scoped by review
 * P2): this key folds through `foldLatestForPreset` with the id's OWN
 * preset — the local family's probe enricher resolves a bare name to the
 * canonical `{name}:latest` (ollama_canonical_name), so a saved local
 * `llama3` and a discovery row `llama3:latest` dedup as one. Custom/cloud
 * gateways keep exact IDs here (a registry proxy may serve `x` and
 * `x:latest` as two different models), and any other tag (`x:v1`) or a
 * deeper `:latest` never folds (a different tag is a different model). The
 * endpoint-scoped Ollama alias for custom presets at an Ollama endpoint is
 * the separate `O:` channel (`ollamaModelKey` in modelDuplicationKeys).
 * @param {string} modelId Wire model id (folded here per the preset).
 * @param {string} baseUrl Endpoint base URL the model was found on / saved with.
 * @param {string} [route] Effective wire route (see effectiveRouteKey; ''
 *   = default Chat Completions). A gateway can serve the same model at the
 *   same base URL under different protocols, so the route is part of the
 *   persisted identity (review P2; preset-derived since r10).
 * @param {string|null|undefined} [preset] Preset the id belongs to — the
 *   caller passes its own record's/selection's preset.
 */
/**
 * Ollama endpoint gate — the JS mirror of `is_ollama_endpoint`
 * (src-tauri/src/core/model_endpoint.rs): the same default management port
 * the discovery ladder probes.
 *
 * Parsed by hand rather than with `new URL`: this module must stay
 * import-free and vm-loadable (endpoint_model_picker.test.mjs evaluates it
 * in a bare `node:vm` context that has no Node globals), and a `URL`
 * reference would throw there — so the natural try/catch-wrapped spelling
 * would mask the missing global as a permanent `false`. Only an EXPLICIT
 * `:11434` matches, which is what Rust's `port_or_known_default()` yields
 * for these URLs (a URL without a spelled-out port resolves to the scheme
 * default, never 11434).
 *
 * Disclosed drift (round-7/round-8 reviews; every cell below is pinned by
 * endpoint_model_picker.test.mjs — round-38 review finding 6d re-derived the
 * directions against the WHATWG oracle and dropped the misclassified ones):
 * on MALFORMED authorities this hand-parser disagrees with the WHATWG url
 * crate. Cells answering TRUE here and false in Rust — `a:b:11434` (the
 * non-numeric `a:b` host fails the crate's host parse while the LAST-colon
 * port reads 11434 here), forbidden host code points (`<`, `|`, NUL),
 * `%40`-encoded `@` in the host, IPv6 zones, `host%20` — over-block a save
 * the backend would admit. (`11434:11434` is NOT a drift cell: the crate
 * reads the FIRST colon's port on the numeric host and answers true, the
 * same as this gate. `userinfo spaces` is NOT an over-block either: the
 * crate percent-encodes userinfo, `http://user name@localhost:11434` parses
 * with port 11434 there, and the whitespace guard below answers FALSE — an
 * inverse cell. Trailing C0 controls agree too: `str::trim` keeps them, the
 * url crate's WHATWG preprocessing strips them, and the sequential edge
 * strip below now does the same.) The inverse cells answer FALSE here and
 * true in Rust — the pre-block is missed and the backend refusal surfaces
 * instead: backslash-authority paths (`http:\localhost:11434`,
 * `http://localhost:11434\path`), extra-slash forms (`http:///…`), userinfo
 * spaces (`http://user name@localhost:11434`), interior U+FEFF in the
 * authority (`http://loc\ufeffalhost:11434` — the crate's IDNA strips the
 * ignorable BOM inside domains while the whitespace guard answers false),
 * and the bare no-slash scheme forms (`http:localhost:11434`, `http:/…`) —
 * WHATWG's special-authority-slashes state admits them where this gate
 * requires `://` followed by a valid scheme (`^[A-Za-z][A-Za-z0-9+.-]*$`;
 * empty/invalid schemes are rejected to match the url crate). The TRIM-SET
 * cells used to sit in this inverse family (`U+0085`/`U+FEFF` edges), but
 * the sequential edge strip below now mirrors `base_url.trim()` + the
 * crate's preprocessing exactly, so edge NEL and edge BOM spellings agree
 * with Rust on both sides. Both directions are guard-level UX only for
 * valid endpoints; on malformed inputs the `O:` channel can also differ in
 * `pairConflict`/`keySet` judgments, and the family is registered in #992.
 * @param {string|null|undefined} baseUrl Endpoint base URL.
 * @returns {boolean} Whether the URL points at an Ollama endpoint.
 */
export function isOllamaEndpoint(baseUrl) {
  // Rust: Url::parse(base_url.trim()) — the caller's `str::trim` strips the
  // Unicode White_Space edges FIRST (U+0085 in, U+FEFF out — rustTrimText),
  // then the url crate's WHATWG preprocessing removes ASCII tab / LF / CR
  // from the whole input (`http://localhost:\t11434` parses with port 11434
  // in Rust, so the JS gate must admit it too) and trims the remaining
  // leading/trailing C0-control-or-space edges (U+0000..U+0020). The three
  // strips run SEQUENTIALLY in that order: a NUL-then-NEL edge must stop
  // after the NUL in both layers (Rust's str::trim does not cross it, the
  // C0 strip does not cross the NEL), so a union-set strip would answer
  // true where Rust fails to parse.
  let text = rustTrimText(String(baseUrl || ''));
  text = text.replaceAll(/[\t\n\r]/g, '');
  text = stripEdgeChars(text, WHATWG_C0_OR_SPACE_EDGE);
  const schemeEnd = text.indexOf('://');
  if (schemeEnd === -1) return false;
  const scheme = text.slice(0, schemeEnd);
  if (!/^[A-Za-z][A-Za-z0-9+.-]*$/.test(scheme)) return false;
  // The authority ends at the first `/`, `?` or `#` — WHATWG, like the url
  // crate Rust parses with. A query or fragment used to be swallowed into the
  // port text and made the gate disagree with Rust.
  const rest = text.slice(schemeEnd + 3);
  const end = rest.search(/[/?#]/);
  const authority = end === -1 ? rest : rest.slice(0, end);
  const hostPort = authority.slice(authority.lastIndexOf('@') + 1);
  // WHATWG parity (the url crate fails to parse these, so
  // `is_ollama_endpoint` answers false): an authority still carrying
  // whitespace after the tab/newline strip (`http://host :11434`) or an
  // empty host (`http://:11434`) must not admit the gate either — the JS
  // side used to book an `O:` channel the backend never has, over-blocking
  // a save the backend admits.
  if (/\s/.test(authority)) return false;
  if (hostPort.startsWith('[')) {
    const bracket = hostPort.indexOf(']');
    if (bracket === -1 || !hostPort.slice(1, bracket)) return false;
  } else if (!hostPort.slice(0, Math.max(hostPort.lastIndexOf(':'), 0))) {
    return false;
  }
  let portText;
  if (hostPort.startsWith('[')) {
    const bracket = hostPort.indexOf(']');
    if (bracket === -1) return false;
    portText = hostPort.slice(bracket + 1);
  } else {
    const colon = hostPort.lastIndexOf(':');
    if (colon === -1) return false;
    portText = hostPort.slice(colon);
  }
  if (!portText.startsWith(':')) return false;
  const port = portText.slice(1);
  // Numeric compare, mirroring Rust's `port_or_known_default() == Some(11434)`.
  // A string compare disagreed on leading zeros (`:011434` parses to 11434 in
  // the url crate) and on a port followed by a query or fragment.
  return /^\d+$/.test(port) && Number(port) === 11434;
}

/**
 * Ollama canonical name — the JS mirror of `ollama_canonical_name`
 * (src-tauri/src/core/model_endpoint.rs): a tagless model segment resolves
 * to `{name}:latest`; a name that already carries a tag is returned
 * verbatim. Case is preserved: the server's canonical form does not fold it.
 * @param {string|null|undefined} name Wire model id.
 * @returns {string} Canonical Ollama name.
 */
export function ollamaCanonicalName(name) {
  const raw = String(name || '');
  const segment = raw.slice(raw.lastIndexOf('/') + 1);
  return segment.includes(':') ? raw : `${raw}:latest`;
}

/**
 * Ollama-endpoint identity key (own `O:` namespace, unreachable from raw id
 * bytes). Two records at the SAME Ollama endpoint key and route collide when
 * their Ollama-canonical names are equal — a tagless `llama3` and
 * `llama3:latest` are one served model. This is endpoint-scoped, not
 * preset-scoped: the probe/adoption gates apply the same canonicalization
 * with no preset parameter, so a custom-preset record aimed at an Ollama
 * endpoint resolves identically and must not persist a second row AT THE
 * SAME canonical base-URL key (path-differing spellings such as `/v1` vs
 * the bare endpoint remain the disclosed path-blindness residual).
 */
export function ollamaModelKey(modelId, baseUrl, route) {
  const id = ollamaCanonicalName(rustTrimText(modelId || ''));
  const routeKey = rustTrimText(route || '').toLowerCase();
  return `O:${id}\n${normalizeBaseUrlKey(baseUrl)}\n${routeKey}`;
}

/**
 * Scope the preset-driven `:latest` alias fold to the local family
 * (`local_vllm`, whose probe enricher resolves a bare name to the canonical
 * `{name}:latest`). Custom/cloud gateways define their own ID semantics — a
 * registry proxy can serve `x` and `x:latest` as two different models, and
 * exact-match gateways (e.g. FastChat) register `Foo` and `foo` as distinct
 * ids and validate exact — so this preset fold keeps custom IDs' exact case
 * bytes (round-34 review P2). The separate endpoint-scoped Ollama alias
 * (`O:` channel, `ollamaModelKey`) applies to custom presets at an Ollama
 * endpoint via `modelDuplicationKeys`.
 * @param {string} modelId Wire model id.
 * @param {string|null|undefined} preset SavedModel preset id.
 * @returns {string} Canonical id: trimmed; the local family additionally
 *   lowercases and strips one trailing `:latest`; custom/cloud keep exact
 *   case.
 */
export function foldLatestForPreset(modelId, preset) {
  const raw = rustTrimText(modelId || '');
  if (preset !== 'local_vllm') return raw;
  const id = raw.toLowerCase();
  if (id.endsWith(':latest')) {
    return id.slice(0, -':latest'.length);
  }
  return id;
}

export function modelDuplicationKey(modelId, baseUrl, route, preset) {
  const id = foldLatestForPreset(modelId, preset);
  const routeKey = rustTrimText(route || '').toLowerCase();
  return `${id}\n${normalizeBaseUrlKey(baseUrl)}\n${routeKey}`;
}

/**
 * EXACT key: byte-equal wire id at the same endpoint and route. Cross-form
 * guarantee (round-35 review P2): the SAME wire id spelled identically is
 * ONE configuration even across forms — a Local `MiXeD` and an OpenAI
 * Compatible `MiXeD` at the same endpoint/route are the same model+route
 * identity (the native resolver/upsert treat them as one), so the manual
 * guard must block the second save even though the lane folds differ.
 */
export function exactModelKey(modelId, baseUrl, route) {
  // Round-36 review (J P2, namespace): the exact channel carries its own
  // `E:` tag — a custom id literally named `L:foo` would otherwise produce
  // the byte-identical string as a saved local Foo's tagged canonical key
  // (zhuowp: the same witness with `L:mixer`). Both channels are
  // unreachable from raw id bytes.
  const id = rustTrimText(modelId || '');
  const routeKey = rustTrimText(route || '').toLowerCase();
  return `E:${id}\n${normalizeBaseUrlKey(baseUrl)}\n${routeKey}`;
}

/**
 * BOTH identity keys for one candidate/record (round-35 review P2): the
 * lane-canonical key (modelDuplicationKey — local case/:latest aliases fold,
 * custom stays exact) AND the exact key. Two configurations collide iff
 * their endpoint+route match AND (ids are byte-equal OR both sides are the
 * local family and their canonical ids fold together) — expressed as: the
 * key sets intersect. This preserves the scoped custom case variants
 * (`Foo` vs `foo` custom stays two records) while closing the cross-form
 * exact duplicate.
 * @returns {Set<string>} One or two keys (deduped when they coincide).
 */
export function modelDuplicationKeys(modelId, baseUrl, route, preset) {
  // Round-35 review J P2: the canonical line is LANE-TAGGED (`L:`) — the
  // fold applies exclusively between two local-family sides. A blind
  // untagged intersection made saved Local `Foo` (canonical `foo`) falsely
  // block a custom `foo` whose exact bytes differ; with the tag, a
  // non-local candidate simply has no `L:` line to meet.
  // Both channels are tag-prefixed (`E:`/`L:`), so raw id bytes can never
  // cross from one domain into the other.
  const keys = new Set([exactModelKey(modelId, baseUrl, route)]);
  if (preset === 'local_vllm') {
    keys.add(`L:${modelDuplicationKey(modelId, baseUrl, route, preset)}`);
  }
  // Third channel: the Ollama endpoint alias (tagless ≡ `:latest`), scoped
  // to the endpoint rather than the preset — see ollamaModelKey.
  if (isOllamaEndpoint(baseUrl)) {
    keys.add(ollamaModelKey(modelId, baseUrl, route));
  }
  return keys;
}

/**
 * Whether ANY of the candidate's identity keys is present in the key set.
 * @param {Set<string>} keys Keys from modelDuplicationKeys.
 * @param {Set<string>} keySet Saved/registered key set (carries both keys per record).
 * @returns {boolean}
 */
export function keysHit(keys, keySet) {
  if (!(keys instanceof Set) || !(keySet instanceof Set)) return false;
  for (const key of keys) {
    if (keySet.has(key)) return true;
  }
  return false;
}

/**
 * Key set of already-saved models, used to tag/disable picker rows and to
 * dedupe the "add all" batch.
 * @param {Array<{model?: string, id?: string, base_url?: string, endpoint_mode?: string|null, preset?: string|null}>} savedModels SavedModel records.
 * @returns {Set<string>} BOTH keys per record (exact + lane-canonical,
 *   round-35 review P2) as produced by modelDuplicationKeys.
 */
export function savedModelKeys(savedModels) {
  const keys = new Set();
  for (const model of Array.isArray(savedModels) ? savedModels : []) {
    if (!model) continue;
    const wireId = model.model || model.id;
    if (!wireId) continue;
    for (const key of modelDuplicationKeys(wireId, model.base_url, savedModelEffectiveRoute(model), model.preset)) {
      keys.add(key);
    }
  }
  return keys;
}

/**
 * The identity PAIR of one candidate/record: both collision lines (exact
 * bytes + lane-canonical) plus the lane flag and the key triple parts, so a
 * PAIRWISE conflict test can apply the fold exclusively between two
 * local-family sides (round-36 review J+zhuowp P2, legacy edits).
 * @returns {{exact: string, canonical: string, local: boolean}}
 */
export function identityPair(modelId, baseUrl, route, preset) {
  const exact = exactModelKey(modelId, baseUrl, route);
  return {
    exact,
    canonical: modelDuplicationKey(modelId, baseUrl, route, preset),
    local: preset === 'local_vllm',
    ollama: isOllamaEndpoint(baseUrl),
    ollamaKey: ollamaModelKey(modelId, baseUrl, route),
    url: normalizeBaseUrlKey(baseUrl),
    route: rustTrimText(route || '').toLowerCase(),
  };
}

/**
 * Pairwise conflict: same endpoint+route AND (byte-equal ids OR both sides
 * local with folded-equal canonical ids) — the exact JS mirror of the
 * native identity_ids_conflict.
 */
export function pairConflict(a, b) {
  return (a.exact === b.exact)
    || (a.local && b.local && a.canonical === b.canonical)
    || (a.ollama && b.ollama && a.ollamaKey === b.ollamaKey);
}

/**
 * Identity pairs of already-saved models (round-36 review J+zhuowp P2):
 * per-record pairs let the form guard run the pairwise introduced-conflict
 * test against every other record instead of a flat string-key set that
 * cannot tell WHICH record a shared key belongs to.
 * @param {Array<{model?: string, id?: string, base_url?: string, endpoint_mode?: string|null, preset?: string|null}>} savedModels SavedModel records.
 * @returns {Array<{exact: string, canonical: string, local: boolean}>}
 */
export function savedIdentityPairs(savedModels) {
  const pairs = [];
  for (const model of Array.isArray(savedModels) ? savedModels : []) {
    if (!model) continue;
    const wireId = model.model || model.id;
    if (!wireId) continue;
    const pair = identityPair(wireId, model.base_url, savedModelEffectiveRoute(model), model.preset);
    // Round-36 review (zhuowp P2-1): the PERSISTED record id rides the pair
    // — a rename keeps its id across the list refresh, so excluding the
    // edited record by id (not by its opening identity) works in both the
    // live list and the confirmed mirror.
    pair.id = model.id;
    // Round-36 review (zhuowp P2-2): the stock first-run row rides its
    // migration provenance — the form guard exempts a conflict whose only
    // source is this row (the native first-run add replaces it).
    pair.firstRun = model.first_run_synthesized === true;
    pairs.push(pair);
  }
  return pairs;
}

/**
 * Normalize an `EndpointModelsListing` into render rows. Tolerates a missing
 * listing (returns []), legacy string-only model entries, and keeps the
 * optional per-fact source discriminants so rows can tag 端点/目录 origins.
 * Rows keep discovery order; `key` is a stable React key from the id.
 * @param {{status?: string, models?: Array<object|string>}|null} listing - Raw serde listing from the probe command.
 * @returns {Array<{key: string, id: string, title: string, contextWindowTokens: number|null, contextFrom: string, maxOutputTokens: number|null, outputFrom: string, loaded: boolean|null}>} Render-ready picker rows.
 */
export function normalizeDiscoveredRows(listing) {
  const entries = listing && Array.isArray(listing.models) ? listing.models : [];
  const rows = [];
  for (const entry of entries) {
    const model = entry && typeof entry === 'object' ? entry : { id: String(entry || '') };
    const id = String(model.id || '').trim();
    if (!id) continue;
    const contextValue = Number(model.context_window_tokens);
    const outputValue = Number(model.max_output_tokens);
    rows.push({
      key: `${id}:${rows.length}`,
      id,
      title: String(model.title || '').trim(),
      contextWindowTokens: Number.isFinite(contextValue) && contextValue > 0 ? contextValue : null,
      contextFrom: model.context_from === 'endpoint' || model.context_from === 'catalog' ? model.context_from : '',
      maxOutputTokens: Number.isFinite(outputValue) && outputValue > 0 ? outputValue : null,
      outputFrom: model.output_from === 'endpoint' || model.output_from === 'catalog' ? model.output_from : '',
      loaded: model.loaded === true || model.loaded === false ? model.loaded : null,
    });
  }
  return rows;
}

/**
 * Case-insensitive substring filter over the row id and display title.
 * Empty/whitespace query returns every row.
 * @param {Array<{id: string, title?: string}>} rows - Normalized picker rows.
 * @param {string} query - Raw filter input value.
 * @returns {Array<{id: string, title?: string}>} Filtered rows in discovery order.
 */
export function filterModelRows(rows, query) {
  const needle = (query || '').trim().toLowerCase();
  if (!needle) return Array.isArray(rows) ? [...rows] : [];
  return (Array.isArray(rows) ? rows : []).filter(row =>
    row.id.toLowerCase().includes(needle)
    || String(row.title || '').toLowerCase().includes(needle));
}

/**
 * Split a discovered listing into the "add all" batch:
 * rows already saved (same model id + base_url + effective route) are
 * skipped, duplicate ids inside one listing collapse to the first occurrence,
 * and the batch caps at `limit` entries with a `truncated` flag for the
 * confirm copy (spec §2.6).
 * @param {Array<{id: string}>} rows - Normalized picker rows.
 * @param {Set<string>} savedKeys - Keys from savedModelKeys.
 * @param {string} baseUrl - The base URL the batch would be saved with.
 * @param {string} [endpointMode] - Persisted endpoint_mode of the save;
 *   each row derives its own effective route through effectiveRouteKey
 *   (round-13 zhuowp P2; '' = derive from the preset).
 * @param {string} [preset] - Preset the batch would be saved under (drives
 *   the scoped :latest fold; review P2).
 * @param {number} [limit] - Batch cap (default ADD_ALL_BATCH_LIMIT).
 * @param {string} [vendor] - Retained vendor stamp the batch would save
 *   with (round-16b zhuowp P2: the route fold must carry the same vendor
 *   metadata the save lands — see draftEffectiveRoute).
 * @returns {{addable: Array, truncated: boolean, duplicates: number}} Batch plan; duplicates counts skipped rows.
 */
export function splitBatchAdd(rows, savedKeys, baseUrl, endpointMode = '', preset = '', limit = ADD_ALL_BATCH_LIMIT, vendor = '') {
  const all = Array.isArray(rows) ? rows : [];
  const saved = savedKeys instanceof Set ? savedKeys : new Set();
  const seenInBatch = new Set();
  const unique = [];
  let duplicates = 0;
  for (const row of all) {
    if (!row || !row.id) continue;
    // Round-13 (zhuowp P2): the route is PER-ROW now — the official OpenAI
    // preset rides the Responses wire for GPT ids on the official host
    // while non-GPT ids at the same URL keep the Chat wire.
    const route = draftEffectiveRoute(endpointMode, preset, row.id, baseUrl, vendor);
    const keys = modelDuplicationKeys(row.id, baseUrl, route, preset);
    if (keysHit(keys, saved) || keysHit(keys, seenInBatch)) {
      duplicates += 1;
      continue;
    }
    for (const key of keys) seenInBatch.add(key);
    unique.push(row);
  }
  return {
    addable: unique.slice(0, limit),
    truncated: unique.length > limit,
    duplicates,
  };
}
