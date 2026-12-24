import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

// 端点模型选择面板的纯逻辑单测(规格 §2.10 JS 侧)。组件 JSX 无法在 node:vm
// 里加载,故徽章格式化/过滤/去重/批量截断等纯函数被抽到
// endpoint-model-picker-logic.js(无 JSX、无 import),本文件按
// tests/model_catalog_grouping.test.js 的 vm 剥 ESM 关键字模式加载它。
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const readUtf8Lf = (file, encoding) => fs.readFileSync(file, encoding).replace(/\r\n/g, '\n');
const srcPath = path.join(root, 'src', 'features', 'settings', 'endpoint-model-picker-logic.js');
let code = readUtf8Lf(srcPath, 'utf8');
// 剥离 ESM export(与 model_catalog_grouping.test.js 同款):先剥 export {} 清单,
// 再剥剩余的 export 前缀。文件必须保持无 import、无 JSX,vm 直接求值。
code = code.replace(/\bexport\s+\{[^}]+\};?/g, '').replace(/\bexport\s+/g, '');
// JSX-free/import-free 检查在剥注释后做:JSDoc 的 {Array<object|string>} 之类
// 类型标注会误触 <> 正则。
const codeNoComments = code.replace(/\/\*[\s\S]*?\*\//g, '').split('\n').map(line => line.replace(/\/\/.*$/, '')).join('\n');
assert.doesNotMatch(codeNoComments, /\bimport\s/, 'logic module must stay import-free for vm loading');
assert.doesNotMatch(codeNoComments, /<[A-Za-z][^>]*>/, 'logic module must stay JSX-free');

const ctx = { console };
vm.createContext(ctx);
vm.runInContext(
  `${code}\n` +
  `this.formatTokensCount = formatTokensCount;\n` +
  `this.factSourceLabelKey = factSourceLabelKey;\n` +
  `this.modelDuplicationKey = modelDuplicationKey;\n` +
  `this.effectiveRouteKey = effectiveRouteKey;\n` +
  `this.draftEffectiveRoute = draftEffectiveRoute;\n` +
  `this.savedModelKeys = savedModelKeys;\n` +
  `this.normalizeDiscoveredRows = normalizeDiscoveredRows;\n` +
  `this.filterModelRows = filterModelRows;\n` +
  `this.splitBatchAdd = splitBatchAdd;\n` +
  `this.FILTER_VISIBLE_ROW_LIMIT = FILTER_VISIBLE_ROW_LIMIT;\n` +
  `this.ADD_ALL_BATCH_LIMIT = ADD_ALL_BATCH_LIMIT;\n` +
  `this.VENDOR_ROUTE_BY_PROVIDER_GROUP = VENDOR_ROUTE_BY_PROVIDER_GROUP;\n` +
  `this.isOllamaEndpoint = isOllamaEndpoint;\n` +
  `this.ollamaCanonicalName = ollamaCanonicalName;\n` +
  `this.normalizeBaseUrlKey = normalizeBaseUrlKey;\n` +
  `this.stripChatCompletionsSuffixOnce = stripChatCompletionsSuffixOnce;\n` +
  `this.stripChatCompletionsSuffixProbe = stripChatCompletionsSuffixProbe;\n` +
  `this.isOfficialDeepSeekBetaBaseUrl = isOfficialDeepSeekBetaBaseUrl;\n` +
  `this.ollamaModelKey = ollamaModelKey;\n` +
  `this.identityPair = identityPair;\n` +
  `this.pairConflict = pairConflict;\n`,
  ctx,
  { filename: srcPath },
);
const {
  formatTokensCount,
  factSourceLabelKey,
  exactModelKey,
  keysHit,
  modelDuplicationKey,
  modelDuplicationKeys,
  effectiveRouteKey,
  draftEffectiveRoute,
  savedModelKeys,
  savedModelEffectiveRoute,
  isOpenaiResponsesWireModelId,
  isOfficialDeepSeekBaseUrl,
  isOfficialDeepSeekBetaBaseUrl,
  isOfficialOpenaiBaseUrl,
  normalizeDiscoveredRows,
  filterModelRows,
  splitBatchAdd,
  FILTER_VISIBLE_ROW_LIMIT,
  ADD_ALL_BATCH_LIMIT,
  VENDOR_ROUTE_BY_PROVIDER_GROUP,
  isOllamaEndpoint,
  ollamaCanonicalName,
  ollamaModelKey,
  normalizeBaseUrlKey,
  identityPair,
  pairConflict,
} = ctx;

// vm 里创建的数组/对象/Set 属于另一个 realm,与宿主字面量 deepStrictEqual 会因
// 原型不等而误报;统一过一遍 JSON 边界(被测值全部 JSON 安全)再断言。
const toHost = value => JSON.parse(JSON.stringify(value));

// --- formatTokensCount(徽章 K/M 格式化,1000 基,与 MonitorView 上下文档一致) ---
test('formatTokensCount: K/M thresholds', () => {
  assert.equal(formatTokensCount(999), '999');
  assert.equal(formatTokensCount(1000), '1K');
  assert.equal(formatTokensCount(4096), '4K');
  assert.equal(formatTokensCount(262144), '262K');
  assert.equal(formatTokensCount(1048576), '1M');
  assert.equal(formatTokensCount(2000000), '2M');
  assert.equal(formatTokensCount(1500000), '1.5M');
  assert.equal(formatTokensCount(12000000), '12M');
});
test('formatTokensCount: the K→M rounding boundary folds to 1M, never 1000K (round-3 review minor)', () => {
  assert.equal(formatTokensCount(999499), '999K', 'below the rounding midpoint stays K');
  assert.equal(formatTokensCount(999500), '1M', '999500/1000 rounds to 1000 kilos → 1M');
  assert.equal(formatTokensCount(999999), '1M', 'the top of the K band must fold to 1M');
});
test('formatTokensCount: absent or invalid values render no badge', () => {
  assert.equal(formatTokensCount(null), '');
  assert.equal(formatTokensCount(), '');
  assert.equal(formatTokensCount(0), '');
  assert.equal(formatTokensCount(-5), '');
  assert.equal(formatTokensCount('not-a-number'), '');
  assert.equal(formatTokensCount(Number.NaN), '');
});
test('formatTokensCount: tolerates string digits from loose backends', () => {
  assert.equal(formatTokensCount('8192'), '8K');
  assert.equal(formatTokensCount('32768'), '33K'); // 1000 基四舍五入,与 monitor 同口径
});

// --- factSourceLabelKey(来源 tag → i18n 键) ---
test('factSourceLabelKey maps endpoint/catalog, rejects unknown', () => {
  assert.equal(factSourceLabelKey('endpoint'), 'factSourceEndpoint');
  assert.equal(factSourceLabelKey('catalog'), 'factSourceCatalog');
  assert.equal(factSourceLabelKey(''), null);
  assert.equal(factSourceLabelKey(), null);
  assert.equal(factSourceLabelKey('server'), null);
});

// --- modelDuplicationKey / savedModelKeys(model id + base_url 去重键) ---
test('modelDuplicationKey folds id case for the local family only, trailing-slash-insensitive', () => {
  // round-34 review P2: id-case folding is scoped to the local family —
  // exact-match custom gateways register `Foo`/`foo` as distinct ids, so
  // the case fold below pins local_vllm; custom stays exact (see the
  // scoped-fold test's case pins).
  assert.equal(modelDuplicationKey('GLM-5', 'https://api.example.com/v1', '', 'local_vllm'), modelDuplicationKey('glm-5', 'https://api.example.com/v1/', '', 'local_vllm'));
  assert.notEqual(modelDuplicationKey('GLM-5', 'https://api.example.com/v1', '', 'openai_compatible'), modelDuplicationKey('glm-5', 'https://api.example.com/v1/', '', 'openai_compatible'));
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/v1'), modelDuplicationKey('glm-5', 'https://b.com/v1'));
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/v1'), modelDuplicationKey('glm-6', 'https://a.com/v1'));
});
test('modelDuplicationKey folds scheme+authority case, keeps path case (r7 review P2)', () => {
  // scheme+host 大小写折叠(DNS 不区分大小写);路径段保持原大小写
  // (RFC 3986 §3.3:路径区分大小写——网关路径段可能是租户/资源 id,
  // 折叠会把两个不同端点并成一个身份)。
  assert.equal(modelDuplicationKey('glm-5', 'HTTPS://API.Example.COM/v1'), modelDuplicationKey('glm-5', 'https://api.example.com/v1'));
  assert.equal(modelDuplicationKey('glm-5', 'https://GW.test/v1/TenantA'), modelDuplicationKey('glm-5', 'https://gw.test/v1/TenantA'));
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/V1/'), modelDuplicationKey('glm-5', 'https://a.com/v1'));
  assert.notEqual(modelDuplicationKey('glm-5', 'https://gw.test/v1/TenantA'), modelDuplicationKey('glm-5', 'https://gw.test/v1/tenanta'));
  // 大小写折叠不得吞掉真正不同的端点。
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/v1'), modelDuplicationKey('glm-5', 'https://a.com/v2'));
});
test('modelDuplicationKey carries the endpoint route as a third dimension (r7 review P2)', () => {
  // 同一网关可以在同一 base URL 下同时以两种协议服务同一模型:生效路由
  // 是持久化身份的一部分(Rust resolve/upsert/destination 的三参身份同线)。
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/v1', ''), modelDuplicationKey('glm-5', 'https://a.com/v1', 'anthropic'));
  assert.notEqual(modelDuplicationKey('glm-5', 'https://a.com/v1', 'anthropic'), modelDuplicationKey('glm-5', 'https://a.com/v1', 'full_chat_completions'));
  // 路由缺省/空串折叠为同一路由;路由大小写归一。
  assert.equal(modelDuplicationKey('glm-5', 'https://a.com/v1'), modelDuplicationKey('glm-5', 'https://a.com/v1', ''));
  assert.equal(modelDuplicationKey('glm-5', 'https://a.com/v1', 'Anthropic'), modelDuplicationKey('glm-5', 'https://a.com/v1', 'anthropic'));
});
test('modelDuplicationKey folds the MiniMax legacy origin exactly like the Rust migration (r13 review P2)', () => {
  // migrated_minimax_base_url: api.minimax.chat → api.minimaxi.com(精确源,
  // 或 legacy 前缀 + '/')。表单里的旧域名必须与迁移后的落库记录共享一个
  // 去重键——否则第二次旧域名保存通过守卫、落成重复对(记录 id 不同,
  // 原生按 id 原地插入)。
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.minimax.chat/v1'),
    modelDuplicationKey('glm-5', 'https://api.minimaxi.com/v1'),
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.minimax.chat'),
    modelDuplicationKey('glm-5', 'https://api.minimaxi.com'),
  );
  // Migration matches case-insensitively (Rust compares in ASCII lowercase).
  assert.equal(
    modelDuplicationKey('glm-5', 'HTTPS://API.MINIMAX.CHAT/v1'),
    modelDuplicationKey('glm-5', 'https://api.minimaxi.com/v1'),
  );
  // 前缀非边界不得迁移:同源更长主机名是另一个端点。
  assert.notEqual(
    modelDuplicationKey('glm-5', 'https://api.minimax.chat.example.com/v1'),
    modelDuplicationKey('glm-5', 'https://api.minimaxi.com/v1'),
  );
  // Other hosts are unaffected: their keys keep the exact endpoint verbatim and skip migration folds.
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'glm-5\nhttps://api.example.com/v1\n',
    'an unrelated host keeps its own canonical key — the migration must not rewrite it',
  );
});

test('effectiveRouteKey derives the wire from the preset at null endpoint_mode (r10 review P2)', () => {
  // The two custom catalog choices both leave endpoint_mode empty; their
  // presets select different runtime protocols (openai_responses_wire_model
  // vs the Chat wire) — the route derives from endpoint_mode else preset.
  assert.equal(effectiveRouteKey(null, 'openai_responses'), 'openai_responses');
  assert.equal(effectiveRouteKey(null, 'openai_compatible'), '');
  assert.equal(effectiveRouteKey('', 'openai_responses'), 'openai_responses');
  assert.equal(effectiveRouteKey('  ', 'openai_compatible'), '');
  assert.equal(effectiveRouteKey('Anthropic', 'openai_compatible'), '', 'a Messages declaration on a Chat preset still follows the Chat provider');
});
test('effectiveRouteKey distinguishes Messages from Chat at null endpoint_mode (review P2)', () => {
  // The Anthropic Messages preset dispatches the foundation's native
  // anthropic provider while the OpenAI-compatible Chat preset runs Chat
  // Completions — two transports for one (model, base_url), so the
  // identity route must carry the effective protocol.
  assert.equal(effectiveRouteKey(null, 'anthropic'), 'anthropic_messages');
  assert.equal(effectiveRouteKey(null, 'deepseek'), '', 'chat-family presets keep the default route');
  assert.notEqual(
    effectiveRouteKey(null, 'anthropic'),
    effectiveRouteKey(null, 'openai_compatible'),
    'Messages and Chat must not share the default identity key'
  );
});
test('effectiveRouteKey folds the official OpenAI catalog entry to the Responses wire (round-16 zhuowp P2)', () => {
  // bridge.rs uses_responses_wire remaps preset="openai" × a Responses
  // wire model × the official host to the Responses wire; the identity
  // fold must say the same or the official gpt-6.1-sol entry and the same
  // destination added through the custom Responses form save as two rows
  // for one wire.
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1'),
    'openai_responses',
    'the official catalog entry is a Responses configuration',
  );
  // URL normalization pinned to the bridge arm (trim/slash/case/v1 order).
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', '  https://API.OPENAI.com/v1/  '),
    'openai_responses',
  );
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://api.openai.com/V1'),
    'openai_responses',
    'lowercase runs before the /v1 strip, mirroring the Rust order',
  );
  // Aggregator/private hosts keep the Chat wire: a hand-edited
  // preset="openai" record must not silently change protocol.
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://relay.example.com/v1'),
    '',
  );
  // Hand-typed ids outside the catalog prefix set keep the Chat wire.
  assert.equal(
    effectiveRouteKey(null, 'openai', 'text-embedding-3-large', 'https://api.openai.com/v1'),
    '',
  );
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-4o-mini', 'https://api.openai.com/v1'),
    '',
    'legacy chat-only ids stay on the Chat wire',
  );
  // A non-Responses declaration suppresses the derived Responses arm and
  // follows the preset's OpenAI Chat provider.
  assert.equal(
    effectiveRouteKey('anthropic_messages', 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1'),
    '',
  );
  // Without model/URL context the arm stays off — preset="openai" alone
  // is still the Chat configuration for an unknown id.
  assert.equal(effectiveRouteKey(null, 'openai'), '');
});
test('isOfficialOpenaiBaseUrl folds the completion-URL suffix (round-16b zhuowp P2)', () => {
  // Persistence rewrites a /chat/completions-suffixed URL to its base
  // (strip_chat_completions_suffix) before the record is ever listed; the
  // form side feeds this gate the RAW input, so the gate must fold the
  // same suffix or an official GPT entry typed by its completion URL
  // derives Chat on the form side while the saved record derives
  // Responses — the identity splits around the same wire.
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/v1/chat/completions'), true);
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/Chat/Completions'), true, 'case-insensitive suffix');
  assert.equal(
    isOfficialOpenaiBaseUrl('https://api.openai.com/v1/chat/completions/chat/completions/'),
    true,
    'idempotent loop, mirroring the multi-stage native strip',
  );
  assert.equal(
    isOfficialOpenaiBaseUrl('https://api.openai.com/v1/messages'),
    false,
    'only the completion-URL suffix folds — a foreign path never turns official',
  );
  assert.equal(
    isOfficialOpenaiBaseUrl('https://relay.example.com/v1/chat/completions'),
    false,
    'the fold never turns a foreign host official',
  );
});
test('identity fold trims whitespace exposed by each suffix strip (round-51 982 P2)', () => {
  // A wrapped paste can leave whitespace BETWEEN repeated completion
  // suffixes ("… /chat/completions /chat/completions"). The Rust identity
  // loop re-runs its trim after every strip, so exposed whitespace never
  // survives into the key; the JS mirrors must fold the same input to the
  // same identity or the form key and the saved-record key split.
  assert.equal(
    normalizeBaseUrlKey('https://api.deepseek.com/v1/chat/completions /chat/completions'),
    normalizeBaseUrlKey('https://api.deepseek.com/v1'),
    'the key chain folds the wrapped paste to the bare /v1 identity',
  );
  assert.equal(
    isOfficialOpenaiBaseUrl('https://api.openai.com/v1/chat/completions /chat/completions'),
    true,
    'the official fold rides the same per-iteration whitespace trim',
  );
  assert.equal(
    isOfficialDeepSeekBaseUrl('https://api.deepseek.com/v1/chat/completions /chat/completions'),
    true,
    'the deepseek surface fold rides the same per-iteration whitespace trim',
  );
  assert.equal(
    isOfficialDeepSeekBetaBaseUrl('https://api.deepseek.com/beta/chat/completions /chat/completions'),
    true,
    'the beta surface fold rides the same per-iteration whitespace trim',
  );
  // Documented set boundaries: the mirrors must use the Rust whitespace set
  // (RUST_TRIM_EDGE), not ECMAScript \s — the two sets differ both ways.
  assert.equal(
    normalizeBaseUrlKey('https://api.deepseek.com/v1/chat/completions\u{85}/chat/completions'),
    normalizeBaseUrlKey('https://api.deepseek.com/v1'),
    'NEL (U+0085) is Rust whitespace: the fold trims it per iteration',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.deepseek.com/v1/chat/completions\u{FEFF}/chat/completions'),
    'https://api.deepseek.com/v1/chat/completions\u{FEFF}',
    'the BOM (U+FEFF) is not Rust whitespace: the fold must NOT trim it',
  );
  // Round-10 (982 pin gap): the official-host cells above are masked from a
  // RAW-KEY-loop revert — an official host returns through its fold arm
  // (the predicates carry their own per-iteration trim), so reverting only
  // normalizeBaseUrlKeyRaw's rustTrimEndText stayed green. A NON-official
  // host returns the raw key itself: the wrapped paste must still fold, or
  // the form key and the saved-record key split.
  assert.equal(
    normalizeBaseUrlKey('https://relay.example/v1/chat/completions /chat/completions'),
    'https://relay.example/v1',
    'the raw chain re-trims the whitespace exposed by each strip (non-official host: the raw key IS the returned key)',
  );
  assert.equal(
    normalizeBaseUrlKey('https://relay.example/v1/chat/completions\u{85}/chat/completions'),
    'https://relay.example/v1',
    'NEL is Rust whitespace on the non-official face too (the Rust trim set, not \\s)',
  );
});

// Round-10 (982 P2-3): the bare official moonshot hosts dial the SAME
// endpoint as their `/v1` spelling (the transport appends `/v1` to a
// version-less base — foundation tui/client.rs +
// app-server/chat_completions.rs), and the Rust canonical_url_key folds the
// pair onto the `/v1` identity (the same bare≡/v1 family the K3.1 gate's
// is_bare_https_authority arms pin). The booking key must fold the same
// pair or a bare-host draft and its persisted `/v1` row book as two
// identities for one wire.
test('the bare minimax hosts book the /v1 identity too (round-11 review)', () => {
  assert.equal(
    normalizeBaseUrlKey('https://api.minimax.io'),
    normalizeBaseUrlKey('https://api.minimax.io/v1'),
    'bare minimax.io host and /v1 are one booking identity',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.minimaxi.com/'),
    'https://api.minimaxi.com/v1',
    'bare minimaxi.com host folds onto its /v1 identity',
  );
  assert.equal(
    normalizeBaseUrlKey('HTTPS://API.MINIMAX.IO///'),
    'https://api.minimax.io/v1',
    'case/trailing-slash variants fold like the bare helper',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.minimax.io/chat/completions'),
    'https://api.minimax.io/v1',
    'pasted completion URL folds like its persisted base',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://api.minimax.io:443'),
    normalizeBaseUrlKey('https://api.minimax.io/v1'),
    ':443 stays fail-closed outside the bare family',
  );
});

test('the bare moonshot hosts book the /v1 identity (round-10 982 P2-3)', () => {
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai'),
    normalizeBaseUrlKey('https://api.moonshot.ai/v1'),
    'the bare international host and its /v1 spelling are one booking identity',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.cn'),
    'https://api.moonshot.cn/v1',
    'the bare CN host folds onto its /v1 spelling too',
  );
  // Whitespace-edge / trailing-slash / ASCII-case variants fold like the
  // Rust bare helper (trim the Rust set, ALL trailing slashes, authority
  // ASCII-folded whole).
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai/'),
    'https://api.moonshot.ai/v1',
    'trailing slashes are insignificant',
  );
  assert.equal(
    normalizeBaseUrlKey('HTTPS://API.MOONSHOT.CN///'),
    'https://api.moonshot.cn/v1',
    'scheme+authority fold ASCII case, all trailing slashes strip',
  );
  assert.equal(
    normalizeBaseUrlKey('  https://api.moonshot.ai  '),
    'https://api.moonshot.ai/v1',
    'padded edges trim with the Rust whitespace set',
  );
  // The JS-only composition cell: Rust probes the persistence-stripped
  // probe, so a pasted completion URL lands on the /v1 identity too.
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai/chat/completions'),
    'https://api.moonshot.ai/v1',
    'the pasted completion URL folds like its persisted base (the JS-only pre-strip)',
  );
  // Fail-closed like the Rust bare helper: an explicit default port is NOT
  // the bare authority (no port strip in the comparison) — it keeps its
  // raw-key line (the disclosed default-port-omission residual, JS parity),
  // which is a DIFFERENT key from the bare//v1 identity.
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai:443'),
    'https://api.moonshot.ai',
    ':443 must not fold onto the bare//v1 identity (fail-closed bare comparison; only the raw key omits the default port)',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://api.moonshot.ai:443'),
    normalizeBaseUrlKey('https://api.moonshot.ai/v1'),
    'the :443 spelling books a distinct identity from the moonshot rows',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai:8443'),
    'https://api.moonshot.ai:8443',
    'a non-default port keeps its own key',
  );
  // Other paths and HTTP downgrades stay fail-closed.
  assert.equal(
    normalizeBaseUrlKey('https://api.moonshot.ai/v2'),
    'https://api.moonshot.ai/v2',
    'a neighboring path is a distinct booking',
  );
  assert.equal(
    normalizeBaseUrlKey('http://api.moonshot.ai'),
    'http://api.moonshot.ai',
    'the HTTP downgrade is not the bare HTTPS authority',
  );
});
test('isOfficialDeepSeekBaseUrl mirrors the moved Rust predicate', () => {
  // Non-beta surface: origin + /v1 (the deepseek_official_surface union —
  // the dispatch/provider shape, bridge.rs provider() first arm).
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com/v1'), true);
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com'), true);
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com/v1/chat/completions'), true);
  // Beta surface (round-11 finding 5): a DISTINCT official wire — still in
  // the official family (the union answers true, dispatch pins deepseek)
  // but never folded onto the origin key.
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com/beta/'), true);
  assert.equal(isOfficialDeepSeekBetaBaseUrl('https://api.deepseek.com/beta/'), true);
  assert.equal(
    isOfficialDeepSeekBetaBaseUrl('https://api.deepseek.com/BETA'),
    true,
    'the ASCII case fold reads the beta surface',
  );
  assert.equal(
    isOfficialDeepSeekBetaBaseUrl('https://api.deepseek.com/v1'),
    false,
    'the non-beta spellings are not the beta surface',
  );
  assert.equal(isOfficialDeepSeekBetaBaseUrl('https://api.deepseek.com'), false);
  // Foundation alignment (round-11 finding 5): the /beta+/v1 fixpoint and
  // the :443 strip are RESCINDED — the foundation's canonical tables never
  // covered those spellings, so both predicates answer false (a bare :443
  // still folds onto the origin KEY via the raw key's default-port
  // omission; see the booking test below).
  for (const url of [
    'https://api.deepseek.com:443',
    'https://api.deepseek.com:443/v1',
    'https://api.deepseek.com/v1/beta',
    'https://api.deepseek.com/beta/v1',
  ]) {
    assert.equal(isOfficialDeepSeekBaseUrl(url), false, `${url} left the official family with the foundation alignment`);
    assert.equal(isOfficialDeepSeekBetaBaseUrl(url), false);
  }
  assert.equal(
    isOfficialDeepSeekBaseUrl('https://api.deepseek.com.evil.test/v1'),
    false,
    'an aggregator host never turns official',
  );
});
test('savedModelEffectiveRoute converges the official DeepSeek override (zhuowp 03:29Z P2 + JensenChen28 03:47Z P2)', () => {
  // The bridge provider selection pins deepseek on the official base
  // BEFORE reading vendor metadata, and suppresses the Responses remap
  // there — a vendor=claude openai_compatible record and a Deepseek-preset
  // record ride the SAME DeepSeek Chat wire, so the identity must converge
  // on the empty Chat key (they used to split into anthropic_messages vs
  // '', two selectable rows for one runtime route).
  assert.equal(
    savedModelEffectiveRoute({
      preset: 'openai_compatible',
      vendor: 'claude',
      model: 'deepseek-v4-pro',
      base_url: 'https://api.deepseek.com/v1',
    }),
    '',
    'the official base overrides the vendor fold',
  );
  assert.equal(
    savedModelEffectiveRoute({
      preset: 'deepseek',
      model: 'deepseek-v4-pro',
      base_url: 'https://api.deepseek.com/v1',
    }),
    '',
    'the Deepseek-preset record keeps the Chat key',
  );
  // The route fold stays the UNION (prefs/mod.rs effective_route first arm):
  // is_official_deepseek_base_url answers is_some() — the beta surface is a
  // distinct wire but still the Deepseek Chat provider, so a vendor=claude
  // record on /beta converges on the Chat key exactly like its /v1 twin.
  assert.equal(
    savedModelEffectiveRoute({
      preset: 'openai_compatible',
      vendor: 'claude',
      model: 'deepseek-v4-pro',
      base_url: 'https://api.deepseek.com/beta',
    }),
    '',
    'the beta surface is a distinct KEY but the same Chat route (union fold)',
  );
  // Residual (round-11 finding 5, #992): a :443 spelling left the official
  // family, so dispatch falls to the record's own arms — a vendor=claude
  // record at :443 rides the vendor's Messages route while its origin twin
  // rides the official Chat override.
  assert.equal(
    savedModelEffectiveRoute({
      preset: 'openai_compatible',
      vendor: 'claude',
      model: 'deepseek-v4-pro',
      base_url: 'https://api.deepseek.com:443',
    }),
    'anthropic_messages',
    ':443 falls to the record preset/vendor arms — the official override no longer fires',
  );
  assert.equal(
    savedModelEffectiveRoute({
      endpoint_mode: 'anthropic_messages',
      preset: 'openai_compatible',
      vendor: 'claude',
      model: 'deepseek-v4-pro',
      base_url: 'https://api.deepseek.com',
    }),
    '',
    'an explicit mode yields to the dispatch override on the official base',
  );
  const savedChat = savedModelKeys([{
    model: 'deepseek-v4-pro',
    base_url: 'https://api.deepseek.com/v1',
    preset: 'deepseek',
  }]);
  const rawDraft = modelDuplicationKeys(
    'deepseek-v4-pro',
    'https://api.deepseek.com/v1/chat/completions',
    draftEffectiveRoute(null, 'openai_responses', 'deepseek-v4-pro', 'https://api.deepseek.com/v1/chat/completions', ''),
    'openai_responses',
  );
  assert.ok(keysHit(rawDraft, savedChat), 'the raw completion URL and saved Chat record share one identity');
  assert.equal(
    savedModelEffectiveRoute({
      preset: 'openai_compatible',
      vendor: 'claude',
      model: 'claude-opus-5-5',
      base_url: 'https://api.deepseek.com.evil.test/v1',
    }),
    'anthropic_messages',
    'an aggregator host keeps the vendor-owned Messages fold',
  );
});
test('effectiveRouteKey folds a full completion URL for the official host (round-16b zhuowp P2)', () => {
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1/chat/completions'),
    'openai_responses',
    'the completion-URL spelling of the official host rides Responses',
  );
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://relay.example.com/v1/chat/completions'),
    '',
    'a foreign host keeps the Chat wire at either spelling',
  );
});
test('draftEffectiveRoute carries the retained vendor stamp (round-16b zhuowp P2)', () => {
  // The record fold books vendor=openai × GPT id × official host as
  // Responses even when the preset is not openai (CLI/native-created
  // records can carry that pairing). The form draft must use the SAME
  // fold the save lands, or editing such a record compares as Chat and
  // can phantom-conflict with an unrelated Chat entry on the same
  // (model, base_url), disabling Save for a legal edit.
  assert.equal(
    savedModelEffectiveRoute({
      endpoint_mode: null,
      preset: 'openai_compatible',
      model: 'gpt-6.1-sol',
      base_url: 'https://api.openai.com/v1',
      vendor: 'openai',
    }),
    'openai_responses',
    'the record fold books the vendor-stamped draft as Responses',
  );
  assert.equal(
    draftEffectiveRoute(null, 'openai_compatible', 'gpt-6.1-sol', 'https://api.openai.com/v1', 'openai'),
    'openai_responses',
    'the draft fold agrees with the record fold',
  );
  assert.equal(
    draftEffectiveRoute(null, 'openai_compatible', 'gpt-6.1-sol', 'https://api.openai.com/v1', ''),
    '',
    'an empty vendor keeps the Chat key — the vendor leg cannot fire',
  );
  assert.equal(
    draftEffectiveRoute('chat', 'openai_compatible', 'gpt-6.1-sol', 'https://api.openai.com/v1', 'openai'),
    '',
    'an explicit Chat mode wins before the vendor leg on both layers; the identity spelling folds to the empty Chat key (round-16b follow-up, Jensen+zhuowp P2)',
  );
});
test('effectiveRouteKey canonicalizes the explicit Chat family (round-16b follow-up, Jensen+zhuowp P2)', () => {
  // The explicit mode keeps its WIRE authority but not a private identity
  // spelling: an explicit Chat record and an implicit Chat record for the
  // same (model, base_url) ride the same wire, so both must book the empty
  // key or the dedup guards admit two selectable rows for one wire.
  assert.equal(effectiveRouteKey('chat', 'openai_compatible'), '');
  assert.equal(effectiveRouteKey('  CHAT  ', 'openai_compatible'), '', 'case/whitespace folds first');
  assert.equal(effectiveRouteKey('full_chat_completions', 'openai_compatible'), '', "the catalog's full-URL mode rides the same Chat wire");
  assert.equal(effectiveRouteKey('legacy_unknown_mode', 'openai_compatible'), '');
  assert.equal(effectiveRouteKey('future_mode', 'openai_responses'), 'openai_responses');
  assert.equal(
    effectiveRouteKey('future_mode', 'openai', 'gpt-6.1-sol', 'https://api.openai.com/v1'),
    'openai_responses',
    'unknown metadata preserves the derived Responses compatibility route',
  );
  assert.equal(effectiveRouteKey('Anthropic', 'openai_compatible'), '');
  assert.equal(effectiveRouteKey('Anthropic', 'anthropic'), 'anthropic_messages');
  assert.equal(effectiveRouteKey('anthropic_messages', 'anthropic'), 'anthropic_messages');
  // Mechanical cross-language pin: extract the Chat-family spellings from
  // prefs/model.rs canonical_route_key and compare with the JS literals —
  // a spelling added on one side would otherwise silently drift on the other.
  const rustSrc = readUtf8Lf(
    path.join(root, 'src-tauri', 'src', 'platform', 'prefs', 'model.rs'),
    'utf8',
  );
  const rustStart = rustSrc.indexOf('fn canonical_route_key(');
  assert.notStrictEqual(rustStart, -1, 'prefs/model.rs canonical_route_key moved — update this guard');
  const rustBody = rustSrc.slice(rustStart, rustSrc.indexOf('\n}', rustStart));
  const armsLine = (rustBody.split('\n').find(line => line.includes('| "anthropic_messages" =>')) || '');
  const rustSpellings = [...armsLine.matchAll(/"([^"]+)"/g)].map(m => m[1]).sort((a, b) => a.localeCompare(b));
  // The JS side is extracted from the production module source too (the
  // vendor-table / coding-plan-set pattern): RECOGNIZED_EXPLICIT_MODES is
  // the one canonical JS list. `openai_responses` resolves to its own wire
  // key BEFORE this Rust match (both layers mirror that), so the non-Responses
  // declarations are the spellings this match covers. A mode added to the JS
  // set without a Rust arm — or removed from it — now fails this pin instead
  // of silently drifting against the hardcoded list that used to live here.
  const jsSource = readUtf8Lf(srcPath, 'utf8');
  const modesStart = jsSource.indexOf('const RECOGNIZED_EXPLICIT_MODES = new Set([');
  assert.notStrictEqual(modesStart, -1, 'RECOGNIZED_EXPLICIT_MODES moved — update this guard');
  const modesEnd = jsSource.indexOf(']);', modesStart);
  const recognizedModes = [...jsSource.slice(modesStart, modesEnd).matchAll(/'([^']+)'/g)].map(m => m[1]);
  assert.ok(recognizedModes.includes('openai_responses'), 'the wire-authoritative Responses spelling stays recognized');
  const jsSpellings = recognizedModes.filter(mode => mode !== 'openai_responses').sort((a, b) => a.localeCompare(b));
  assert.ok(jsSpellings.length >= 4, 'js recognized modes parsed: ' + jsSpellings.join(', '));
  assert.deepStrictEqual(jsSpellings, rustSpellings, 'the non-Responses declaration map must match the Rust match arms');
  // The Anthropic Messages fold target is part of the cross-language
  // contract too — both layers must carry it.
  assert.ok(rustBody.includes('"anthropic_messages"'), 'the Rust arm carries the Anthropic Messages fold target');
  assert.ok(String(effectiveRouteKey).includes("'anthropic_messages'"), 'the JS fold carries the Anthropic Messages fold target');
  // Convergence: an explicit Chat record and an implicit Chat record for
  // the same destination share ONE duplication key — the second save is
  // refused instead of landing two selectable rows for one wire.
  const explicitChatKeys = modelDuplicationKeys('gpt-6.1-sol', 'https://api.openai.com/v1', effectiveRouteKey('chat', 'openai_compatible'), 'openai_compatible');
  const implicitSaved = savedModelKeys([{ id: 'impl1', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible' }]);
  assert.ok(keysHit(explicitChatKeys, implicitSaved), 'the explicit Chat spelling hits the implicit Chat sibling identity');
  // CONDITIONED ON THE ACTUAL WIRE (Jensen 14:39Z P2): the Anthropic
  // preset's dispatch is preset-owned — provider() returns the native
  // Messages route without reading endpoint_mode — so a Messages record
  // carrying a retained `chat` spelling folds to the Messages key (shared
  // with its no-mode sibling), never to the empty Chat key it would
  // otherwise collide with.
  assert.equal(
    effectiveRouteKey('chat', 'anthropic'),
    'anthropic_messages',
    'a retained Chat spelling on the Anthropic preset folds to the wire it actually rides',
  );
  assert.equal(
    effectiveRouteKey('full_chat_completions', 'anthropic'),
    'anthropic_messages',
    'the full-URL mode spelling folds the same way on the Anthropic preset',
  );
  const claudeChatKeys = modelDuplicationKeys('claude-opus-5-5', 'https://relay.example/v1', effectiveRouteKey('chat', 'anthropic'), 'anthropic');
  const claudePlainSaved = savedModelKeys([{ id: 'claude2', model: 'claude-opus-5-5', base_url: 'https://relay.example/v1', preset: 'anthropic' }]);
  assert.ok(keysHit(claudeChatKeys, claudePlainSaved), 'the spelling-retaining record and its no-mode sibling are one configuration');
  const genuineChatKeys = modelDuplicationKeys('claude-opus-5-5', 'https://relay.example/v1', '', 'openai_compatible');
  assert.ok(!keysHit(genuineChatKeys, claudePlainSaved), 'a genuine Chat configuration stays distinct from the Messages identity');
  // VENDOR-BEFORE-PRESET (Jensen 15:16Z P2): the dispatch resolves the
  // saved vendor before the preset match, so the fold must too — the
  // preset alone false-merges both directions.
  assert.equal(
    effectiveRouteKey('chat', 'openai_compatible', 'shared-model', 'https://relay.example/v1', 'anthropic'),
    'anthropic_messages',
    'a vendor that maps to the anthropic provider rides Messages regardless of the preset',
  );
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'openai'),
    '',
    'vendor selects OpenAI and the explicit mode suppresses Responses: the Chat key',
  );
  assert.equal(
    effectiveRouteKey('CHAT', 'openai_compatible', 'shared-model', 'https://relay.example/v1', 'Claude'),
    'anthropic_messages',
    'the vendor match is case/whitespace-folded like the dispatch arm',
  );
  const vendorOpenaiKeys = modelDuplicationKeys('shared-model', 'https://relay.example/v1', effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'openai'), 'anthropic');
  const vendorlessAnthropicSaved = savedModelKeys([{ id: 'va3', model: 'claude-opus-5-5', base_url: 'https://relay.example/v1', preset: 'anthropic' }]);
  assert.ok(!keysHit(vendorOpenaiKeys, vendorlessAnthropicSaved), 'the reverse pair keeps distinct keys (Chat vs the vendorless Anthropic Messages sibling)');
});
test('effectiveRouteKey lets unrecognized vendors fall back to the preset (round-16b Jensen 16:18Z P2)', () => {
  // The dispatch maps a vendor outside the recognized table to `None` and
  // CONTINUES to its preset match — {preset:'anthropic', vendor:'relay-team',
  // endpoint_mode:'chat'} rides native Messages at runtime. The identity
  // must book the Messages key, not the empty Chat key that falsely
  // collides with a vendorless Chat sibling at the same (model, base_url).
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'relay-team'),
    'anthropic_messages',
    'an unrecognized vendor takes the preset fallback the dispatch takes',
  );
  const relayKeys = modelDuplicationKeys(
    'shared-model',
    'https://relay.example/v1',
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'relay-team'),
    'anthropic',
  );
  const vendorlessChatSaved = savedModelKeys([{
    id: 'chat1',
    model: 'shared-model',
    base_url: 'https://relay.example/v1',
    preset: 'openai_compatible',
  }]);
  assert.ok(
    !keysHit(relayKeys, vendorlessChatSaved),
    'the unknown-vendor Messages record stays distinct from the vendorless Chat sibling',
  );
  assert.equal(
    effectiveRouteKey('chat', 'openai_compatible', 'shared-model', 'https://relay.example/v1', 'relay-team'),
    '',
    'the same stamp on a Chat preset still books the Chat key (preset fallback)',
  );
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'deepseek'),
    '',
    'a recognized Chat-provider vendor keeps overriding the Anthropic preset',
  );
  // Mechanical cross-language pin: the recognized vendor table itself must
  // match the Rust dispatch arm (prefs/model.rs vendor_provider) — a vendor
  // added on one side would otherwise silently drift on the other, and the
  // two layers would disagree about which stamps take the preset fallback.
  const rustSrc = readUtf8Lf(
    path.join(root, 'src-tauri', 'src', 'platform', 'prefs', 'model.rs'),
    'utf8',
  );
  const fnStart = rustSrc.indexOf('pub(crate) fn vendor_provider(');
  assert.notStrictEqual(fnStart, -1, 'prefs/model.rs vendor_provider moved — update this guard');
  const fnBody = rustSrc.slice(fnStart, rustSrc.indexOf('\n}', fnStart));
  // Vendor spellings sit LEFT of the match arrow; provider values sit right
  // of it and must not leak into the vendor set.
  const rustVendors = [];
  for (const line of fnBody.split('\n')) {
    const arrow = line.indexOf('=>');
    if (arrow === -1) continue;
    for (const match of line.slice(0, arrow).matchAll(/"([^"]+)"/g)) rustVendors.push(match[1]);
  }
  const jsVendors = Object.keys(VENDOR_ROUTE_BY_PROVIDER_GROUP);
  assert.deepStrictEqual(
    [...jsVendors].sort((a, b) => a.localeCompare(b)),
    [...new Set(rustVendors)].sort((a, b) => a.localeCompare(b)),
    'the recognized vendor table must match the Rust dispatch arm',
  );
  // The Messages arms are the same spellings on both layers.
  for (const vendor of ['anthropic', 'claude']) {
    assert.equal(VENDOR_ROUTE_BY_PROVIDER_GROUP[vendor], 'anthropic_messages');
    assert.ok(
      new RegExp(`"${vendor}"`).test(fnBody),
      `${vendor} stays a Messages vendor in the Rust arm`,
    );
  }
});
test('vendor lookup reads own properties only and the omitted-mode arm folds the vendor (round-19 JensenChen28 P2s)', async () => {
  // P2-1: a plain object inherits 'constructor' and '__proto__' — a
  // free-form stamp with either spelling must take the preset fallback,
  // never a non-string route (the old index read threw
  // `(route || '').trim is not a function` inside savedModelKeys).
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', 'constructor'),
    'anthropic_messages',
    "an inherited 'constructor' stamp is not a recognized vendor",
  );
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', 'shared-model', 'https://relay.example/v1', '__proto__'),
    'anthropic_messages',
    "an inherited '__proto__' stamp is not a recognized vendor",
  );
  assert.doesNotThrow(() => savedModelKeys([{
    id: 'relay1',
    model: 'shared-model',
    base_url: 'https://relay.example/v1',
    preset: 'anthropic',
    vendor: 'constructor',
    endpoint_mode: 'chat',
  }]), 'inherited-name stamps must not break saved-model key generation');

  // P2-2: the omitted-mode arm folds the vendor exactly like the explicit
  // arm — the dispatch resolves the vendor before the preset regardless of
  // endpoint_mode.
  const explicit = savedModelKeys([{
    id: 'va-explicit',
    model: 'claude-opus-5-5',
    base_url: 'https://relay.example/v1',
    preset: 'openai_compatible',
    vendor: 'anthropic',
    endpoint_mode: 'chat',
  }]);
  const omitted = savedModelKeys([{
    id: 'va-omitted',
    model: 'claude-opus-5-5',
    base_url: 'https://relay.example/v1',
    preset: 'openai_compatible',
    vendor: 'anthropic',
  }]);
  assert.equal(savedModelEffectiveRoute({ preset: 'openai_compatible', vendor: 'anthropic', model: 'claude-opus-5-5', base_url: 'https://relay.example/v1' }), 'anthropic_messages');
  assert.ok(
    keysHit(explicit, omitted),
    'the explicit and omitted-mode spellings of the same vendor-owned Messages record are one configuration',
  );
  // A genuine Chat sibling at the same destination stays distinct.
  const genuineChat = savedModelKeys([{
    id: 'gc1',
    model: 'claude-opus-5-5',
    base_url: 'https://relay.example/v1',
    preset: 'openai_compatible',
  }]);
  assert.ok(
    !keysHit(explicit, genuineChat),
    'the vendor-owned Messages identity stays distinct from a genuine Chat sibling',
  );
  // Vendor precedence reaches every preset arm: a Chat-provider stamp on a
  // Messages preset books the Chat key the dispatch actually selects, and a
  // Messages stamp on the Responses preset books Messages.
  assert.equal(
    savedModelEffectiveRoute({ preset: 'anthropic', vendor: 'deepseek', model: 'shared-model', base_url: 'https://relay.example/v1' }),
    '',
    'the dispatch maps the deepseek vendor before the preset: the Chat key',
  );
  // The preset's Responses gate precedes the vendor fold
  // (uses_responses_wire first in engine_route_provider): a claude stamp on
  // the openai_responses preset really rides Responses.
  assert.equal(
    savedModelEffectiveRoute({ preset: 'openai_responses', vendor: 'claude', model: 'shared-model', base_url: 'https://relay.example/v1' }),
    'openai_responses',
    "the preset's Responses gate runs before the vendor fold",
  );
  // The catalog remap's openai participant is the LITERAL openai stamp —
  // canonical aliases that map to the openai provider stay Chat.
  assert.equal(
    savedModelEffectiveRoute({ preset: 'openai_compatible', vendor: 'qwen', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1' }),
    '',
    'a mapped alias is not the remap literal openai participant: Chat',
  );
  // And the remap beats the vendor's Messages fold when its participant
  // (openai preset included) fires.
  assert.equal(
    savedModelEffectiveRoute({ preset: 'openai', vendor: 'claude', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1' }),
    'openai_responses',
    "the Openai preset's remap runs before the vendor's Messages fold",
  );
  // The official catalog's Responses remap keeps its openai-vendor
  // participant (openai vendor + responses-model id + official host).
  assert.equal(
    savedModelEffectiveRoute({ preset: 'openai_compatible', vendor: 'openai', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1' }),
    'openai_responses',
  );
  assert.equal(
    savedModelEffectiveRoute({ preset: 'openai', vendor: 'openai', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1' }),
    'openai_responses',
  );
});
test('splitBatchAdd folds the vendor into the batch plan (round-16b zhuowp P2)', () => {
  // A vendor-stamped official Responses record on disk (as the CLI lands
  // it) must be skipped by the batch planner when the batch would save
  // with the same retained vendor — otherwise the plan offers an add the
  // identity dedup then counts as a duplicate.
  const rows = normalizeDiscoveredRows({
    models: [{ id: 'gpt-6.1-sol', context_window_tokens: 1050000, max_output_tokens: 128000 }],
  });
  const saved = savedModelKeys([{
    id: 'saved-1',
    preset: 'openai_compatible',
    model: 'gpt-6.1-sol',
    base_url: 'https://api.openai.com/v1',
    vendor: 'openai',
  }]);
  assert.equal(
    toHost(splitBatchAdd(rows, saved, 'https://api.openai.com/v1', '', 'openai_compatible', ADD_ALL_BATCH_LIMIT, 'openai')).addable.length,
    0,
    'the vendor-aware plan skips the record the vendor-less plan would offer',
  );
  assert.equal(
    toHost(splitBatchAdd(rows, saved, 'https://api.openai.com/v1', '', 'openai_compatible', ADD_ALL_BATCH_LIMIT, '')).addable.length,
    1,
    'control: a vendor-less batch plan still offers the row (distinct identity)',
  );
});
test('isOpenaiResponsesWireModelId mirrors the bridge prefix set', () => {
  // The prefix list must equal bridge.rs openai_responses_wire_model's
  // list (catalog ∩ official Responses support, verified 2026-09-29; see
  // the Rust doc): every id below hits, everything else misses.
  for (const id of ['gpt-6', 'gpt-6.1-sol', 'GPT-5.6-terra', 'gpt-5.5-pro', 'gpt-5.4-mini', '  gpt-5.4-mini-latest ']) {
    assert.ok(isOpenaiResponsesWireModelId(id), String(id));
  }
  for (const id of ['', null, undefined, 'gpt-4o-mini', 'gpt-5.3', 'text-embedding-3-large', 'oomi-gpt-6']) {
    assert.equal(isOpenaiResponsesWireModelId(id), false, String(id));
  }
  // Prefix semantics, mirroring the Rust starts_with arm: even a
  // non-catalog spelling sharing the prefix rides Responses.
  assert.ok(isOpenaiResponsesWireModelId('gpt-5.5x'), 'prefix match, not whole-id');
  // Mechanical cross-language pin (same technique as
  // model_catalog_grouping.test.js): extract the literal prefixes from
  // prefs/model.rs openai_responses_wire_model and compare — a new family
  // added on one side would otherwise silently drift on the other.
  const rustSrc = readUtf8Lf(
    path.join(root, 'src-tauri', 'src', 'platform', 'prefs', 'model.rs'),
    'utf8',
  );
  const rustStart = rustSrc.indexOf('fn openai_responses_wire_model(');
  assert.notStrictEqual(rustStart, -1, 'prefs/model.rs predicate moved — update this guard');
  const rustBody = rustSrc.slice(rustStart, rustSrc.indexOf('\n}', rustStart));
  const rustPrefixes = [...rustBody.matchAll(/starts_with\("([^"]+)"\)/g)].map(m => m[1]).sort((a, b) => a.localeCompare(b));
  const jsBody = String(isOpenaiResponsesWireModelId);
  const jsPrefixes = [...jsBody.matchAll(/startsWith\('([^']+)'\)/g)].map(m => m[1]).sort((a, b) => a.localeCompare(b));
  assert.ok(rustPrefixes.length >= 4, 'rust prefixes parsed: ' + rustPrefixes.join(', '));
  assert.deepStrictEqual(jsPrefixes, rustPrefixes);
});
test('isOfficialOpenaiBaseUrl mirrors the bridge endpoint fold', () => {
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com'), true);
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/v1'), true);
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/V1'), true);
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/v1/'), true);
  assert.equal(isOfficialOpenaiBaseUrl('  https://API.OPENAI.COM/v1  '), true);
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com/v1/v1'), true, 'the Rust trim_end_matches strips repeated /v1 suffixes');
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com.evil.test/v1'), false);
  assert.equal(isOfficialOpenaiBaseUrl('http://api.openai.com/v1'), false, 'the scheme is part of the official form');
  assert.equal(isOfficialOpenaiBaseUrl(''), false);
  assert.equal(isOfficialOpenaiBaseUrl(null), false);
});
test('the OpenAI /beta spelling keeps a path-bearing key on both layers (982 pin gap)', () => {
  // The documented both-layers cell: is_official_openai_base_url strips
  // `/v1` suffixes ONLY — a `/beta` tail never folds onto the official
  // host (the predicate answers false), and the identity key keeps the
  // path — so a `/beta` spelling stays a DISTINCT endpoint from the
  // origin in BOTH layers (unlike the DeepSeek `/beta` surface, which has
  // its own canonical key arm). A `/beta` strip added to the OpenAI
  // predicate, or a `/beta` fold added to the key chain, goes red here.
  assert.equal(
    isOfficialOpenaiBaseUrl('https://api.openai.com/beta'),
    false,
    'the OpenAI predicate strips /v1 only — /beta is not the official form',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.openai.com/beta'),
    'https://api.openai.com/beta',
    'the /beta key keeps its exact path spelling',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://api.openai.com/beta'),
    normalizeBaseUrlKey('https://api.openai.com'),
    'the /beta key stays path-bearing — distinct from the origin key',
  );
});
test('the official catalog entry and the custom Responses form share one identity (round-16 zhuowp P2 regression)', () => {
  // zhuowp's repro: save the official catalog entry (gpt-6.1-sol), then
  // add the same model/URL through the custom Responses form. Both rows
  // configure one Responses destination — the keys must collide so the
  // second save is refused, while a genuinely different configured wire
  // stays distinct.
  const official = { id: 'off1', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1', preset: 'openai', endpoint_mode: null, vendor: 'openai' };
  // The explicit Chat configuration of the same id/URL is the
  // "genuinely different wire" control (an explicit endpoint_mode wins).
  const chatExplicit = { id: 'chat1', model: 'gpt-6.1-sol', base_url: 'https://api.openai.com/v1', preset: 'openai', endpoint_mode: 'chat', vendor: 'openai' };
  const saved = savedModelKeys([official, chatExplicit]);
  assert.equal(saved.size, 2, 'two configured wires for one destination stay two identities: ' + [...saved].join(' | '));
  assert.equal(savedModelEffectiveRoute(official), 'openai_responses', 'the official entry folds to the Responses wire');
  assert.equal(savedModelEffectiveRoute(chatExplicit), '', 'the explicit Chat configuration keeps its WIRE (vs the Responses sibling); the identity spelling folds to the empty Chat key');
  // The custom Responses form's incoming identity for the same destination
  // hits the official entry's key (refused), not the Chat one.
  const responsesFormKeys = modelDuplicationKeys(
    'gpt-6.1-sol',
    'https://api.openai.com/v1',
    effectiveRouteKey(null, 'openai_responses'),
    'openai_responses',
  );
  assert.ok(keysHit(responsesFormKeys, saved), 'the same destination through the Responses form hits the official entry key');
  const chatFormKeys = modelDuplicationKeys(
    'gpt-6.1-sol',
    'https://api.openai.com/v1',
    effectiveRouteKey('chat', 'openai'),
    'openai',
  );
  assert.ok(keysHit(chatFormKeys, saved), 'the explicit Chat form configuration hits the chat sibling key');
  assert.ok(!keysHit(chatFormKeys, savedModelKeys([official])), 'the Chat and Responses forms must not collapse into one identity');
  // Batch guard: a discovery row for the official id is a duplicate
  // against the saved official entry under the responses endpoint mode.
  const plan = splitBatchAdd([{ id: 'gpt-6.1-sol' }], saved, 'https://api.openai.com/v1', 'openai_responses', 'openai_responses');
  assert.equal(plan.addable.length, 0, 'the Responses-form add of the same destination is refused');
  assert.equal(plan.duplicates, 1);
});
test('savedModelEffectiveRoute carries the vendor-stamped leg (bridge is_openai_route second arm)', () => {
  // UI lanes cannot produce vendor="openai" outside the openai preset
  // (vendor stamps come from catalog groups), but CLI/native-created
  // records can: the record fold must mirror the engine fold exactly.
  assert.equal(
    savedModelEffectiveRoute({ id: 'v1', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: null, vendor: 'openai' }),
    'openai_responses',
  );
  assert.equal(
    savedModelEffectiveRoute({ id: 'v2', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: null, vendor: 'OpenAI' }),
    'openai_responses',
    'the vendor match is ASCII-case-insensitive',
  );
  assert.equal(
    savedModelEffectiveRoute({ id: 'v3', model: 'gpt-6', base_url: 'https://relay.example.com/v1', preset: 'openai_compatible', endpoint_mode: null, vendor: 'openai' }),
    '',
    'a non-official host keeps the Chat wire',
  );
  assert.equal(
    savedModelEffectiveRoute({ id: 'v4', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: null, vendor: 'moonshot' }),
    '',
    'a non-openai vendor keeps the Chat wire',
  );
  // Explicit endpoint_mode wins BEFORE the vendor leg (J round-16 P3
  // parity, mirroring the Rust SavedModel::effective_route order): a
  // retained vendor="openai" stamp must not override the explicitly
  // configured wire.
  assert.equal(
    savedModelEffectiveRoute({ id: 'v5', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: 'chat', vendor: 'openai' }),
    '',
    'an explicit Chat configuration beats the vendor-stamped Responses derivation on the WIRE; the identity spelling folds to the empty Chat key (round-16b follow-up)',
  );
  assert.equal(
    savedModelEffectiveRoute({ id: 'v6', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: '  Anthropic_Messages ', vendor: 'OpenAI' }),
    '',
    'case/whitespace folds apply, then the OpenAI vendor selects Chat',
  );
  assert.equal(
    savedModelEffectiveRoute({ id: 'v7', model: 'gpt-6', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible', endpoint_mode: '   ', vendor: 'openai' }),
    'openai_responses',
    'a whitespace-only endpoint_mode is not an explicit choice',
  );
});
test('splitBatchAdd judges the route: a Chat record does not block a Responses row (r10/r11 review P2)', () => {
  // The read-side entry points (row saved/disabled tags, the batch prefilter)
  // must judge the same effective wire the mutation loop does — an existing
  // Chat record must not disable a same-gateway/model Responses discovery
  // row, and the batch prefilter must not return addable=[] before the
  // route-aware mutation ever runs.
  const saved = savedModelKeys([
    { id: 'c1', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'openai_compatible', endpoint_mode: null },
  ]);
  const rows = [{ id: 'shared-model', title: 'Shared' }];
  const planResponses = splitBatchAdd(rows, saved, 'https://gateway.test/v1', 'openai_responses');
  assert.equal(planResponses.addable.length, 1, 'the Responses discovery row is addable under the responses route');
  assert.equal(planResponses.duplicates, 0);
  const planChat = splitBatchAdd(rows, saved, 'https://gateway.test/v1', '');
  assert.equal(planChat.addable.length, 0, 'the same row under the chat route is already saved');
  assert.equal(planChat.duplicates, 1);
});

test('savedModelKeys distinguishes the two custom presets at null endpoint_mode (r10 review P2)', () => {
  // J's concrete false-collision witness: an existing openai_compatible
  // record and a new openai_responses record for the same model at the same
  // gateway, both endpoint_mode=null, used to produce exactly the same key —
  // savedModelKeys blocked creating the valid Responses configuration.
  const keys = savedModelKeys([
    { id: 'c1', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'openai_compatible', endpoint_mode: null },
    { id: 'r1', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'openai_responses', endpoint_mode: null },
  ]);
  assert.equal(keys.size, 2, 'the two wires are two identities: ' + [...keys].join(' | '));
});

test('savedModelKeys distinguishes Messages from Chat records at null endpoint_mode (review P2)', () => {
  // zhuowp's P2 witness: the normal Anthropic Messages and the OpenAI-
  // compatible Chat presets both used to produce the default identity key —
  // the picker disabled the Messages row for an existing Chat record and
  // the batch prefilter rejected it before the route-aware loop ran.
  const keys = savedModelKeys([
    { id: 'c1', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'openai_compatible', endpoint_mode: null },
    { id: 'a1', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'anthropic', endpoint_mode: null },
    { id: 'a2', model: 'shared-model', base_url: 'https://gateway.test/v1', preset: 'anthropic', endpoint_mode: null },
  ]);
  assert.equal(keys.size, 2, 'Messages and Chat are distinct; the Messages pair folds together: ' + [...keys].join(' | '));
});

test('savedModelKeys reads SavedModel wire ids and tolerates junk', () => {
  const keys = [...savedModelKeys([
    { id: 'm1', model: 'DeepSeek-V4', base_url: 'https://api.deepseek.com' },
    { id: 'm2', model: 'qwen', base_url: null },
    { id: 'm3', model: '', base_url: 'https://x' }, // 空 wire id → 回退记录 id
    { id: '', model: '', base_url: 'https://y' }, // 全空 → 跳过
    null,
  ])].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  assert.deepEqual(keys, [
    // round-34 review P2: no preset field → exact id bytes only (not the
    // local family, so nothing folds). round-36 review J P2: the exact
    // channel is E:-tagged.
    exactModelKey('DeepSeek-V4', 'https://api.deepseek.com', ''),
    exactModelKey('qwen', '', ''),
    exactModelKey('m3', 'https://x', ''),
  ].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)));
  assert.deepEqual([...savedModelKeys(null)], []);
  assert.deepEqual([...savedModelKeys('nope')], []);
});

// --- normalizeDiscoveredRows(EndpointModelsListing → 渲染行) ---
test('normalizeDiscoveredRows: maps snake_case facts and clamps invalid values', () => {
  const rows = toHost(normalizeDiscoveredRows({
    status: 'listed',
    models: [
      { id: 'glm-5', title: ' GLM-5 Flagship ', context_window_tokens: 1048576, context_from: 'endpoint', max_output_tokens: 32768, output_from: 'catalog', loaded: false },
      { id: 'm2', context_window_tokens: -3, max_output_tokens: 'oops', context_from: 'server', loaded: true },
    ],
  }));
  assert.equal(rows.length, 2);
  assert.deepEqual(
    rows[0],
    { key: 'glm-5:0', id: 'glm-5', title: 'GLM-5 Flagship', contextWindowTokens: 1048576, contextFrom: 'endpoint', maxOutputTokens: 32768, outputFrom: 'catalog', loaded: false },
  );
  assert.equal(rows[1].contextWindowTokens, null);
  assert.equal(rows[1].maxOutputTokens, null);
  assert.equal(rows[1].contextFrom, '');
  assert.equal(rows[1].outputFrom, '');
  assert.equal(rows[1].loaded, true);
});
test('normalizeDiscoveredRows: tolerates missing listing and legacy string entries', () => {
  assert.deepEqual(toHost(normalizeDiscoveredRows(null)), []);
  assert.deepEqual(toHost(normalizeDiscoveredRows({ status: 'listed' })), []);
  const rows = toHost(normalizeDiscoveredRows({ models: ['bare-id', { id: '  ' }, { id: 'kept' }] }));
  assert.deepEqual(rows.map(row => row.id), ['bare-id', 'kept']);
});

// --- filterModelRows(>15 条过滤框逻辑) ---
test('filterModelRows: empty query returns all rows, blank spaces ignored', () => {
  const rows = [{ id: 'glm-5', title: '' }, { id: 'k3', title: 'K3 Long Context' }];
  assert.deepEqual(toHost(filterModelRows(rows, '')), rows);
  assert.deepEqual(toHost(filterModelRows(rows, '   ')), rows);
  assert.deepEqual(toHost(filterModelRows(null, '')), []);
});
test('filterModelRows: case-insensitive substring over id and title', () => {
  const rows = [{ id: 'glm-5', title: '' }, { id: 'k3', title: 'K3 Long Context' }];
  assert.deepEqual(toHost(filterModelRows(rows, 'GLM')).map(r => r.id), ['glm-5']);
  assert.deepEqual(toHost(filterModelRows(rows, 'long context')).map(r => r.id), ['k3']);
  assert.deepEqual(toHost(filterModelRows(rows, 'zzz')), []);
});

// --- splitBatchAdd(批量「全部添加」:去重 + 截断到 100) ---
test('splitBatchAdd: dedupes against saved models and within the batch', () => {
  const baseUrl = 'https://api.example.com/v1';
  const saved = savedModelKeys([{ model: 'dup-a', base_url: baseUrl }]);
  const rows = [
    { id: 'dup-a' },
    { id: 'fresh-1' },
    { id: 'fresh-2' },
    { id: 'fresh-1' }, // 批内重复
  ];
  const result = splitBatchAdd(rows, saved, baseUrl);
  assert.deepEqual(toHost(result.addable).map(row => row.id), ['fresh-1', 'fresh-2']);
  assert.equal(result.truncated, false);
  assert.equal(result.duplicates, 2);
});
test('splitBatchAdd: caps the batch at the limit and reports truncation', () => {
  const rows = Array.from({ length: ADD_ALL_BATCH_LIMIT + 37 }, (_, i) => ({ id: `m-${i}` }));
  const result = splitBatchAdd(rows, new Set(), 'https://x/v1');
  assert.equal(toHost(result.addable).length, ADD_ALL_BATCH_LIMIT);
  assert.equal(toHost(result.addable)[0].id, 'm-0');
  assert.equal(result.truncated, true);
});
test('splitBatchAdd: the truncation flag flips exactly past the limit (round-5 m1: the >= mutant survives without this boundary)', () => {
  const atLimit = splitBatchAdd(Array.from({ length: ADD_ALL_BATCH_LIMIT }, (_, i) => ({ id: `m-${i}` })), new Set(), 'https://x/v1');
  assert.equal(toHost(atLimit.addable).length, ADD_ALL_BATCH_LIMIT);
  assert.equal(atLimit.truncated, false, 'exactly at the limit the list is complete, not truncated');
  const onePast = splitBatchAdd(Array.from({ length: ADD_ALL_BATCH_LIMIT + 1 }, (_, i) => ({ id: `m-${i}` })), new Set(), 'https://x/v1');
  assert.equal(toHost(onePast.addable).length, ADD_ALL_BATCH_LIMIT);
  assert.equal(onePast.truncated === true, true, 'one valid entry past the limit must set truncated');
});
test('splitBatchAdd: everything already saved yields an empty batch', () => {
  const baseUrl = 'https://x/v1';
  const saved = savedModelKeys([{ model: 'a', base_url: baseUrl }]);
  const result = splitBatchAdd([{ id: 'a' }], saved, baseUrl);
  assert.deepEqual(toHost(result.addable), []);
  assert.equal(result.truncated, false);
});
test('splitBatchAdd: tolerates non-set saved keys and junk rows', () => {
  const result = splitBatchAdd([null, { id: 'a' }], undefined, 'https://x/v1');
  assert.deepEqual(toHost(result.addable).map(row => row.id), ['a']);
});

// --- 常量冻结(规格 §2.6:>15 条过滤、>100 截断) ---
test('picker thresholds stay pinned', () => {
  assert.equal(FILTER_VISIBLE_ROW_LIMIT, 15);
  assert.equal(ADD_ALL_BATCH_LIMIT, 100);
});

// --- ACP 线复用(规格 §2.7):组件缺省 props 的「无已保存」语义 ---
// 组件 JSX 无法在 vm 里求值,这里按源码钉死缺省分支:savedKeys 非 Set(ACP 线
// 不传)→ savedSet=null → 行恒可添加、无「已保存」标记;onAddAll 缺省(ACP 线
// 不传)→ 头部不渲染批量按钮。聊天线(传 savedKeys/onAddAll)行为不受影响。
test('component treats non-Set savedKeys as "nothing saved" and onAddAll as optional', () => {
  const componentSource = readUtf8Lf(
    path.join(root, 'src', 'features', 'settings', 'endpoint-model-picker.jsx'),
    'utf8',
  );
  assert.match(
    componentSource,
    /savedKeys instanceof Set \? savedKeys : null/,
    'non-Set savedKeys (ACP line omits the prop) must degrade to "no saved models", not crash',
  );
  assert.match(
    componentSource,
    /splitBatchAdd\(rows, savedSet \|\| new Set\(\),/,
    'with no saved set the count must plan against an EMPTY saved set, so every unique row stays addable (ACP line has no saved-model dedup)',
  );
  assert.deepEqual(
    toHost(splitBatchAdd([{ id: 'a' }, { id: 'b' }, { id: 'a' }], savedModelKeys([]), 'https://x/v1').addable).map(row => row.id),
    ['a', 'b'],
    'an empty saved set must leave every unique row addable (the plan the count now derives from)',
  );
  assert.match(
    componentSource,
    /\{onAddAll && \(\s*<button type="button" data-testid="endpoint-model-add-all"/,
    'the batch add-all button must render only when onAddAll is provided (ACP line omits it)',
  );
});

// --- 复审 M7:行管线 memo 化 + 渲染上限(200 行)---
test('rows pipeline is memoized and the render is capped with an "N more" footer', () => {
  const componentSource = readUtf8Lf(
    path.join(root, 'src', 'features', 'settings', 'endpoint-model-picker.jsx'),
    'utf8',
  );
  assert.match(
    componentSource,
    /const PICKER_RENDER_CAP = 200;/,
    'the render cap constant must stay pinned at 200 rows',
  );
  assert.match(
    componentSource,
    /useMemo\(\(\) => normalizeDiscoveredRows\(listing\), \[listing\]\)/,
    'normalizeDiscoveredRows must run in a useMemo keyed on the listing (not per keystroke render)',
  );
  assert.match(
    componentSource,
    /useMemo\(\s*\(\) => \(showFilter \? filterModelRows\(rows, filterDraft\) : rows\),\s*\[rows, showFilter, filterDraft\],\s*\)/,
    'filterModelRows must run in a useMemo keyed on [rows, showFilter, filterDraft]',
  );
  assert.match(
    componentSource,
    /visibleRows\.slice\(0, PICKER_RENDER_CAP\)/,
    'the DOM render must cap at PICKER_RENDER_CAP rows',
  );
  assert.match(
    componentSource,
    /const addableCount = useMemo\(\(\) => \{[\s\S]*?return splitBatchAdd\(rows, savedSet \|\| new Set\(\), baseUrl, endpointMode, preset, ADD_ALL_BATCH_LIMIT, vendor\)\.addable\.length;\s*\n\s*\}, \[rows, savedSet, baseUrl, endpointMode, preset, vendor\]\);/,
    'the addable count must be memoized on [rows, savedSet, baseUrl, endpointMode, preset, vendor] and derived from splitBatchAdd — the same function the parent plans the confirmed batch with, so the count and the plan cannot disagree (review follow-up: the old inline walk registered saved-hitting rows into its seen-set while splitBatchAdd does not, so a row sharing keys with a saved row read as a duplicate here and as addable there, disabling Add All for a row the plan would actually save). The behavioural count-equals-plan pin lives in tests/settings_race.test.mjs.',
  );
  assert.match(
    componentSource,
    /settingsCopy\.modelListMoreCount\(hiddenRowCount\)/,
    'a filtered footer must surface as the localized "N more — refine the filter" line',
  );
  assert.match(
    componentSource,
    /settingsCopy\.modelListMoreCountPlain\(hiddenRowCount\)/,
    'an untouched filter must get the plain "N more" footer (the refine advice presupposes a filter in use, round-3 review minor)',
  );
  assert.match(
    componentSource,
    /settingsCopy\.modelListFilterEmpty/,
    'the filtered-empty branch must use the dedicated "no models match this filter" copy (not noModelsFound)',
  );
  assert.match(
    componentSource,
    /settingsCopy\.modelListTruncated/,
    'the listing truncated flag must surface as a localized notice line',
  );
  // round-4 FE polish: the dialog labels itself with its visible title so
  // screen readers announce the heading instead of an anonymous dialog.
  assert.match(
    componentSource,
    /data-testid="endpoint-model-picker-dialog" role="dialog" aria-modal="true" aria-labelledby="endpoint-model-picker-title"/,
    'the picker dialog must reference its title heading via aria-labelledby',
  );
  assert.match(
    componentSource,
    /<h2 id="endpoint-model-picker-title"/,
    'the title heading must carry the id the dialog labels itself with',
  );
  assert.match(
    componentSource,
    /disabled=\{loading \|\| pickBusy \|\| addableCount === 0\}/,
    'the batch Add All button must also disable while a single-row save is in flight (a batch snapshot taken then would double-save that row, round-4 review M4)',
  );
});

// --- 复审 minor-8:错误状态嗓音映射(3xx/tls/network 复用连接测试文案) ---
test('error status maps 3xx redirects and tls/network transports onto the connectionMessages voices', () => {
  const componentSource = readUtf8Lf(
    path.join(root, 'src', 'features', 'settings', 'endpoint-model-picker.jsx'),
    'utf8',
  );
  assert.match(
    componentSource,
    /httpStatus >= 300 && httpStatus < 400\s*\?\s*connectionCopy\.redirect/,
    'a 3xx error listing must reuse the connection-test redirect voice (服务地址发生跳转), not the http_error fallback',
  );
  assert.match(
    componentSource,
    /network: connectionCopy\.unknown/,
    'generic/mid-stream network failures must stop reading as the HTTP-error voice (http_status is null there)',
  );
  assert.match(
    componentSource,
    /tls: connectionCopy\.tls_error/,
    'the Rust core tls transport must map onto the tls_error voice',
  );
  assert.match(
    componentSource,
    /connect: connectionCopy\.connection_refused/,
    'the existing timeout/dns/connect arms stay pinned alongside the new ones',
  );
});

// --- 复审 minor-15/M4:徽章 key 带 role 前缀 + addNotice 横幅 ---
test('fact badges key with a role prefix and the picker renders the addNotice banner', () => {
  const componentSource = readUtf8Lf(
    path.join(root, 'src', 'features', 'settings', 'endpoint-model-picker.jsx'),
    'utf8',
  );
  assert.match(
    componentSource,
    /renderFactBadge\(row\.contextWindowTokens, row\.contextFrom, 'ctx'\)/,
    'the context badge must key with the ctx role prefix',
  );
  assert.match(
    componentSource,
    /renderFactBadge\(row\.maxOutputTokens, row\.outputFrom, 'out'\)/,
    'the output badge must key with the out role prefix (identical source+value pairs must not collide)',
  );
  assert.match(
    componentSource,
    /key=\{`\$\{role\}-\$\{source\}-\$\{text\}`\}/,
    'the badge React key must combine role + source + text',
  );
  assert.match(
    componentSource,
    /data-testid="endpoint-model-add-notice"/,
    'a passed addNotice must render as an in-panel banner between the filter and the rows',
  );
  assert.match(
    componentSource,
    /\{addNotice && \(\s*(?:\/\/[^\n]*\n\s*)*<div data-testid="endpoint-model-add-notice"/,
    'the banner renders only when the parent passes a non-null notice (optional prop, ACP line omits it)',
  );
  assert.match(
    componentSource,
    /data-testid="endpoint-model-add-notice" role="status" aria-live="polite"/,
    'the async add result must be announced politely by screen readers without stealing focus (round-4 FE polish)',
  );
});

// --- 复审 minor-17:Ollama 裸名 :latest 折叠,作用域化到本地家族(review P2:
// custom/云网关对精确 ID 定义各自语义——注册表代理可同时服务 `x` 与
// `x:latest`;别名折叠只属于定义了该等价关系的 local_vllm 探测丰富器) ---
test('modelDuplicationKey folds exactly one trailing :latest for the local family (saved llama3 vs discovery llama3:latest)', () => {
  assert.equal(
    modelDuplicationKey('llama3', 'https://x/v1', '', 'local_vllm'),
    modelDuplicationKey('llama3:latest', 'https://x/v1', '', 'local_vllm'),
    'a saved local bare name and its Ollama-canonical :latest form must dedup as one model',
  );
  assert.equal(
    modelDuplicationKey('LLAMA3', 'https://x/v1', '', 'local_vllm'),
    modelDuplicationKey('llama3:latest', 'https://x/v1', '', 'local_vllm'),
    'the fold composes with the existing case-insensitive id fold',
  );
  // custom/云保持精确 ID:同一网关的 `x` 与 `x:latest` 是两条配置。
  assert.notEqual(
    modelDuplicationKey('llama3', 'https://x/v1', '', 'openai_compatible'),
    modelDuplicationKey('llama3:latest', 'https://x/v1', '', 'openai_compatible'),
    'custom gateways keep exact ids distinct from their :latest literal',
  );
  // round-34 review P2 (case): exact-match gateways (FastChat) register
  // `Foo` and `foo` as distinct ids and validate exact — custom presets
  // keep case bytes; only the local family folds case.
  assert.notEqual(
    modelDuplicationKey('Foo', 'https://x/v1', '', 'openai_compatible'),
    modelDuplicationKey('foo', 'https://x/v1', '', 'openai_compatible'),
    'custom gateways keep case-distinct ids distinct',
  );
  assert.equal(
    modelDuplicationKey('Foo ', 'https://x/v1', '', 'openai_compatible'),
    modelDuplicationKey('Foo', 'https://x/v1', '', 'openai_compatible'),
    'trim still applies to custom ids (no other folding)',
  );
  // 只折一层 :latest:其余 tag 是不同模型,绝不折叠。
  assert.notEqual(
    modelDuplicationKey('llama3:latest:latest', 'https://x/v1', '', 'local_vllm'),
    modelDuplicationKey('llama3:latest', 'https://x/v1', '', 'local_vllm'),
  );
  assert.notEqual(
    modelDuplicationKey('llama3:v1', 'https://x/v1', '', 'local_vllm'),
    modelDuplicationKey('llama3', 'https://x/v1', '', 'local_vllm'),
    'a different tag is a different model; only :latest folds',
  );
  assert.notEqual(
    modelDuplicationKey('foo:latest', 'https://x/v1', '', 'local_vllm'),
    modelDuplicationKey('bar:latest', 'https://x/v1', '', 'local_vllm'),
    'the fold must not collapse distinct ids that both carry :latest',
  );
});

// --- round-35 review P2 (zhuowp/J, cross-form exact identity): the SAME
// wire id spelled identically is ONE configuration even across forms —
// Local `MiXeD` folds canonically to `mixed`, custom `MiXeD` stays exact,
// and the shared EXACT key is what collides them; custom case variants and
// local aliases keep their scoped folds. ---
test('modelDuplicationKeys collide across forms on exact bytes, scoped folds preserved', () => {
  const localKeys = modelDuplicationKeys('MiXeD', 'https://x/v1', '', 'local_vllm');
  const customKeys = modelDuplicationKeys('MiXeD', 'https://x/v1', '', 'openai_compatible');
  assert.ok(
    keysHit(localKeys, customKeys),
    'byte-equal ids across forms share the exact key and must collide',
  );
  const fooKeys = modelDuplicationKeys('Foo', 'https://x/v1', '', 'openai_compatible');
  const fooLowerKeys = modelDuplicationKeys('foo', 'https://x/v1', '', 'openai_compatible');
  assert.ok(
    !keysHit(fooKeys, fooLowerKeys),
    'custom case twins stay two configurations (round-34 contract)',
  );
  const llamaKeys = modelDuplicationKeys('llama3', 'https://x/v1', '', 'local_vllm');
  const llamaLatestKeys = modelDuplicationKeys('llama3:latest', 'https://x/v1', '', 'local_vllm');
  assert.ok(
    keysHit(llamaKeys, llamaLatestKeys),
    'local lane aliases still fold through the canonical key',
  );
  assert.ok(
    !keysHit(modelDuplicationKeys('MiXeD', 'https://x/v1', '', 'local_vllm'), modelDuplicationKeys('MiXeD', 'https://y/v1', '', 'openai_compatible')),
    'a different endpoint never collides',
  );
  assert.ok(
    exactModelKey('MiXeD ', 'https://x/v1', '') === exactModelKey('MiXeD', 'https://x/v1', ''),
    'trim still applies to the exact line',
  );
});

test('savedModelKeys carries both lane-tagged keys per record', () => {
  const keys = savedModelKeys([
    { id: 'm1', model: 'MiXeD', base_url: 'https://x/v1', preset: 'local_vllm' },
  ]);
  assert.ok(keys.has(exactModelKey('MiXeD', 'https://x/v1', '')), 'exact key present');
  assert.ok(
    keys.has(`L:${modelDuplicationKey('MiXeD', 'https://x/v1', '', 'local_vllm')}`),
    'lane-tagged canonical key present',
  );
  assert.equal(keys.size, 2, 'a local mixed-case record contributes two tagged keys');
});

test('round-36 zhuowp witnesses: lane-tag separation holds for alias and stacked-tag pairs', () => {
  // saved Local MiXeD must NOT block custom mixed (canonical slot only
  // exists on the local side).
  const savedMixed = savedModelKeys([
    { id: 'm1', model: 'MiXeD', base_url: 'https://x/v1', preset: 'local_vllm' },
  ]);
  assert.ok(
    !keysHit(modelDuplicationKeys('mixed', 'https://x/v1', '', 'openai_compatible'), savedMixed),
    'custom mixed stays addable next to saved Local MiXeD',
  );
  // saved Local mixer:latest must NOT block custom mixer.
  const savedLatest = savedModelKeys([
    { id: 'm1', model: 'mixer:latest', base_url: 'https://x/v1', preset: 'local_vllm' },
  ]);
  assert.ok(
    !keysHit(modelDuplicationKeys('mixer', 'https://x/v1', '', 'openai_compatible'), savedLatest),
    'custom mixer stays addable next to saved Local mixer:latest',
  );
  // two distinct Local ids, mixer:latest vs mixer:latest:latest, stay distinct.
  assert.ok(
    !keysHit(modelDuplicationKeys('mixer:latest:latest', 'https://x/v1', '', 'local_vllm'), savedLatest),
    'a stacked :latest tag is a different local id (one strip, not two)',
  );
  assert.ok(
    keysHit(modelDuplicationKeys('MiXeD', 'https://x/v1', '', 'openai_compatible'), savedMixed),
    'the byte-equal cross-form duplicate still collides',
  );
  // Round-36 review (J inline): a custom id literally named `L:foo` shares
  // raw bytes with the local lane tag — the E: prefix on the exact channel
  // must keep them separate.
  const literalTag = modelDuplicationKeys('L:foo', 'https://x/v1', '', 'openai_compatible');
  const savedLocalFoo = savedModelKeys([
    { id: 'm1', model: 'Foo', base_url: 'https://x/v1', preset: 'local_vllm' },
  ]);
  assert.ok(
    !keysHit(literalTag, savedLocalFoo),
    'a custom literal L:foo must not collide with the saved local Foo lane tag',
  );
});

test('saved Local Foo does not block custom foo (round-35 J P2 false-collision witness)', () => {
  const saved = savedModelKeys([
    { id: 'm1', model: 'Foo', base_url: 'https://x/v1', preset: 'local_vllm' },
  ]);
  const customFoo = modelDuplicationKeys('foo', 'https://x/v1', '', 'openai_compatible');
  assert.ok(
    !keysHit(customFoo, saved),
    'one side is not local: the lane fold must not apply — two legal configurations',
  );
  const customFooExact = modelDuplicationKeys('Foo', 'https://x/v1', '', 'openai_compatible');
  assert.ok(
    keysHit(customFooExact, saved),
    'the byte-equal custom Foo still collides across forms',
  );
  const localFooLatest = modelDuplicationKeys('foo:latest', 'https://x/v1', '', 'local_vllm');
  assert.ok(
    keysHit(localFooLatest, saved),
    'the local lane still folds its own alias into the saved record',
  );
});
// URL canonical fold (review P2: full-URL → canonical list → delete → re-add):
// the Rust persistence arm (strip_chat_completions_suffix, prefs/model.rs)
// rewrites a /chat/completions-suffixed URL to its base before the record is
// ever listed, so the dedup key must fold the same suffix — a booking made
// from the raw form URL has to hash to the same identity as its own canonical
// listed record, or the settled-book retirement and the saved-keys guard
// never match and the identity stays blocked for the whole session.
test('modelDuplicationKey folds default ports but preserves userinfo case', () => {
  assert.equal(
    modelDuplicationKey('demo', 'http://127.0.0.1/v1'),
    modelDuplicationKey('demo', 'http://127.0.0.1:80/v1'),
  );
  assert.equal(
    modelDuplicationKey('demo', 'https://gateway.test/v1'),
    modelDuplicationKey('demo', 'https://gateway.test:443/v1'),
  );
  assert.equal(
    modelDuplicationKey('demo', 'http://[::1]/v1'),
    modelDuplicationKey('demo', 'http://[::1]:80/v1'),
  );
  assert.notEqual(
    modelDuplicationKey('demo', 'https://User@gateway.test/v1'),
    modelDuplicationKey('demo', 'https://user@gateway.test/v1'),
    'userinfo remains case-sensitive even though the host folds',
  );
  assert.notEqual(
    modelDuplicationKey('demo', 'http://gateway.test/v1'),
    modelDuplicationKey('demo', 'http://gateway.test:8080/v1'),
    'a non-default port remains a distinct endpoint',
  );
});

test('normalizeBaseUrlKey keeps an unclosed-bracket IPv6 spelling verbatim (982 pin gap)', () => {
  // strip_default_port's bracket guard (prefs/model.rs): a host_port that
  // starts with '[' but carries no ']' is returned UNCHANGED — no default
  // port strip on a malformed bracket authority. The JS default-port arm
  // mirrors the same guard (the host length stops at the unclosed bracket
  // and validAuthority requires the closing bracket), so the raw spelling
  // must persist as its own key: stripping the port here would rewrite a
  // spelling no URL parser treated as (host]:port in the first place.
  assert.equal(
    normalizeBaseUrlKey('https://[::1:443/v1'),
    'https://[::1:443/v1',
    'no closing bracket → the bracket guard keeps :443 verbatim (strip_default_port parity)',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://[::1:443/v1'),
    normalizeBaseUrlKey('https://[::1]/v1'),
    'the malformed spelling stays distinct from the parsed bracket host',
  );
  assert.equal(
    normalizeBaseUrlKey('https://[::1]:443/v1'),
    normalizeBaseUrlKey('https://[::1]/v1'),
    'control: the closed-bracket default port still strips (the guard is the bracket, not the port)',
  );
});

test('modelDuplicationKey strips the /chat/completions suffix exactly like the Rust persistence arm', () => {
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'the raw form URL and its canonical persisted record must share one key',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions/'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'trailing slash before the suffix folds first, mirroring trim_url_tail',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions///'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'all trailing slashes fold before the suffix check (trim_end_matches)',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions/chat/completions/chat/completions'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'IDEMPOTENT fold (r9 review P2, triple-suffix witness): N stacked suffixes collapse to the bare identity — the native pipeline strips at several stages and lands at the bare /v1, so a single-strip key judged an intermediate url',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/Chat/Completions'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'the suffix matches case-insensitively (to_ascii_lowercase probe)',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://host/chat/completions'),
    modelDuplicationKey('glm-5', 'https://host'),
    'a suffix that is the whole path collapses to the origin',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions'),
    modelDuplicationKey('glm-5', 'https://API.example.COM/v1/'),
    'the suffix fold composes with the URL case/slash folds (id case stays exact — round-34 scoped it to the local family)',
  );
  assert.equal(
    modelDuplicationKey('GLM-5', 'https://api.example.com/v1/chat/completions', '', 'local_vllm'),
    modelDuplicationKey('glm-5', 'https://API.example.COM/v1/', '', 'local_vllm'),
    'the suffix fold composes with the id-case fold on the local family',
  );
  assert.notEqual(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v2'),
    'the strip must not collapse genuinely different endpoints',
  );
  assert.notEqual(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions/x'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions'),
    'only a trailing suffix strips; a deeper path is a different endpoint',
  );
  {
    // Round-36 review J P2: the cross-channel probe now runs on the
    // lane-tagged key space (candidate canonical against a saved record's
    // tagged keys) instead of a raw string membership test.
    const savedKeys = savedModelKeys([{ model: 'glm-5', base_url: 'https://api.example.com/v1', preset: 'local_vllm' }]);
    const candidate = `L:${modelDuplicationKey('glm-5', 'https://api.example.com/v1/chat/completions', '', 'local_vllm')}`;
    assert.equal(
      savedKeys.has(candidate),
      true,
      'savedModelKeys hashes canonical records into the same lane-tagged key space as raw form input',
    );
    assert.equal(
      savedKeys.has(exactModelKey('glm-5', 'https://api.example.com/v1/chat/completions', '')),
      true,
      'the raw-form URL also folds onto the saved record exact line',
    );
  }
});

test('modelDuplicationKey folds the slash the suffix strip exposes (repeated separator, review P2)', () => {
  // "/v1//chat/completions": the first trailing-strip runs before the suffix
  // fold, so the strip exposes a fresh trailing slash; the native save pass
  // re-normalizes the whole list (trim-tail) and lists the key as "/v1" —
  // the booking key must fold the same way or the successful refresh
  // appears to omit the submitted key and a later save can book a second
  // record for the same stored endpoint.
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1//chat/completions'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'the exposed trailing slash folds after the suffix strip',
  );
  assert.equal(
    modelDuplicationKey('glm-5', 'https://api.example.com/v1//chat/completions//'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'trailing slashes composing with the suffix fold to one canonical key',
  );
  assert.notEqual(
    modelDuplicationKey('glm-5', 'https://api.example.com//v1'),
    modelDuplicationKey('glm-5', 'https://api.example.com/v1'),
    'a mid-path double separator is a different endpoint (no fold; native keeps it too)',
  );
});
test('splitBatchAdd treats saved llama3 vs discovery llama3:latest as already saved (local family)', () => {
  const baseUrl = 'https://x/v1';
  const saved = savedModelKeys([{ model: 'llama3', base_url: baseUrl, preset: 'local_vllm' }]);
  const result = splitBatchAdd([{ id: 'llama3:latest' }, { id: 'llama3' }], saved, baseUrl, '', 'local_vllm');
  assert.deepEqual(toHost(result.addable), [], 'both spellings must dedup against the saved bare name (the local lane defines the alias)');
  assert.equal(result.duplicates, 2);
});
test('splitBatchAdd keeps exact ids distinct from the :latest literal for custom gateways', () => {
  const baseUrl = 'https://x/v1';
  const saved = savedModelKeys([{ model: 'llama3', base_url: baseUrl, preset: 'openai_compatible' }]);
  const result = splitBatchAdd([{ id: 'llama3:latest' }, { id: 'llama3' }], saved, baseUrl, '', 'openai_compatible');
  assert.deepEqual(toHost(result.addable), [{ id: 'llama3:latest' }], 'the :latest literal is addable next to the saved bare id');
  assert.equal(result.duplicates, 1, 'the exact id itself is already saved');
});

// --- Ollama endpoint alias (mirror of the native identity_ids_conflict third arm) ---
test('isOllamaEndpoint: only an explicit :11434 matches', () => {
  assert.equal(isOllamaEndpoint('http://127.0.0.1:11434/v1'), true);
  assert.equal(isOllamaEndpoint('http://localhost:11434'), true);
  assert.equal(isOllamaEndpoint('http://[::1]:11434/v1'), true);
  assert.equal(isOllamaEndpoint('http://user@127.0.0.1:11434/v1'), true);
  assert.equal(isOllamaEndpoint('http://127.0.0.1:8000/v1'), false);
  assert.equal(isOllamaEndpoint('https://gateway.test/v1'), false);
  assert.equal(isOllamaEndpoint('http://127.0.0.1/v1'), false, 'no spelled-out port is the scheme default, never 11434');
  // Round-3 review: the numeric compare exists for leading zeros (the url
  // crate parses :011434 as 11434) — pin it, a string compare must go red.
  assert.equal(isOllamaEndpoint('http://127.0.0.1:011434/v1'), true, 'leading zeros parse numerically to 11434 (url-crate parity)');
  // The authority ends at /, ? and # (WHATWG, like the url crate).
  assert.equal(isOllamaEndpoint('http://127.0.0.1:11434?q=1'), true, 'a query ends the authority');
  assert.equal(isOllamaEndpoint('http://127.0.0.1:11434#f'), true, 'a fragment ends the authority');
  assert.equal(isOllamaEndpoint('not a url'), false);
  assert.equal(isOllamaEndpoint(''), false);
  assert.equal(isOllamaEndpoint(null), false);
  // Empty/invalid schemes fail url-crate parsing; the JS gate validates the
  // scheme before accepting `://` instead of admitting them as Ollama.
  assert.equal(isOllamaEndpoint('://localhost:11434'), false, 'empty scheme fails url-crate parsing');
  assert.equal(isOllamaEndpoint('http ://localhost:11434'), false, 'invalid scheme fails url-crate parsing');
  assert.equal(isOllamaEndpoint('1http://localhost:11434'), false, 'scheme must start with a letter');
  // Round-5 review: the url crate FAILS to parse an authority with an empty
  // host or whitespace, so `is_ollama_endpoint` answers false there — the
  // JS gate must not admit those spellings either, or it books an `O:`
  // channel the backend never has (over-blocking a save the backend admits).
  assert.equal(isOllamaEndpoint('http://:11434'), false, 'an empty host fails url-crate parsing');
  assert.equal(isOllamaEndpoint('http://user@:11434/v1'), false, 'empty host behind a userinfo too');
  assert.equal(isOllamaEndpoint('http://host :11434'), false, 'whitespace fails url-crate parsing');
  // Round-6 review: the url crate strips ASCII tab/LF/CR from the input
  // BEFORE parsing (WHATWG input preprocessing), so `is_ollama_endpoint`
  // answers TRUE for an interior tab/newline spelling — the JS gate used to
  // answer false (under-blocking: the route folded what the gate kept
  // apart). A `\s` strip must not widen to the space, which still fails
  // url-crate parsing in both layers.
  assert.equal(isOllamaEndpoint('http://localhost:\t11434'), true, 'interior tab is stripped before parsing (url-crate parity)');
  assert.equal(isOllamaEndpoint('http://localhost:\n11434'), true, 'interior LF is stripped too');
  assert.equal(isOllamaEndpoint('http://local\thost:11434'), true, 'a tab inside the host strips as well');
  assert.equal(isOllamaEndpoint('http://127.0.0.1:11434'), true, 'positive control stays green');
  // Round-7 review: the MALFORMED-authority cells where this hand-parser
  // answers TRUE while the WHATWG url crate answers false — a disclosed
  // cross-layer drift family (see this function's JSDoc and #992): each
  // over-blocks a save the backend would admit. Pinning the JS side's
  // chosen answers here; the Rust side's cells are pinned by
  // `ollama_gate_rejects_malformed_authorities` in model_endpoint.rs.
  assert.equal(isOllamaEndpoint('http://a:b:11434'), true, 'port is taken from the LAST colon (drift: Rust parses the first)');
  assert.equal(isOllamaEndpoint('http://localhost:11434:11434'), true, 'a repeated port text still ends in :11434 (drift)');
  assert.equal(isOllamaEndpoint('http://local<host:11434'), true, '< is only rejected by the url crate (drift)');
  assert.equal(isOllamaEndpoint('http://local|host:11434'), true, '| is only rejected by the url crate (drift)');
  assert.equal(isOllamaEndpoint('http://user%40localhost:11434'), true, '%40 stays encoded here; the crate decodes it to a forbidden @ (drift)');
  assert.equal(isOllamaEndpoint('http://[fe80::1%25eth0]:11434'), true, 'IPv6 zone ids parse here, not in the crate (drift)');
  // The INVERSE cell: WHATWG treats a backslash as an authority separator
  // for special schemes, so Rust answers TRUE while this parser (which
  // requires ://) answers false — a missed pre-block whose backend refusal
  // still surfaces.
  assert.equal(isOllamaEndpoint('http:\\localhost:11434'), false, 'backslash separator: Rust answers true (disclosed drift)');
});

test('isOllamaEndpoint pins EVERY cell the JSDoc enumerates, in the stated direction (round-38 finding 6d)', () => {
  // The JSDoc's drift families were re-derived against the WHATWG oracle
  // (the url crate is WHATWG — node:URL answers the same for these cells)
  // and the misclassified entries dropped: `userinfo spaces` and `trailing
  // C0 controls` were listed as over-blocks but actually answer FALSE here
  // (the crate parses both) / agree, and `11434:11434` agrees too (the
  // crate reads the first colon's port on the numeric host). Every cell
  // below is one the JSDoc names; dropping the gate behavior behind any of
  // them must go red.
  // Over-block family (TRUE here, false in the crate).
  assert.equal(isOllamaEndpoint('http://a:b:11434'), true, 'over-block: the non-numeric a:b host fails the crate, the last-colon port reads 11434 here');
  assert.equal(isOllamaEndpoint('http://local<host:11434'), true, 'over-block: < is a forbidden host code point in the crate');
  assert.equal(isOllamaEndpoint('http://local|host:11434'), true, 'over-block: | likewise');
  assert.equal(isOllamaEndpoint('http://local%40host:11434'), true, 'over-block: %40 stays encoded here; the crate decodes it to a forbidden @');
  assert.equal(isOllamaEndpoint('http://[fe80::1%25eth0]:11434'), true, 'over-block: IPv6 zone ids parse here, not in the crate');
  assert.equal(isOllamaEndpoint('http://host%20:11434'), true, 'over-block: host%20 is a forbidden domain code point in the crate');
  // Agreement cell the JSDoc names to keep it out of the drift families.
  assert.equal(isOllamaEndpoint('http://11434:11434'), true, 'agreement: the crate reads the FIRST colon port on the numeric host — both answer true');
  // Inverse family (FALSE here, true in the crate).
  assert.equal(isOllamaEndpoint('http:\\localhost:11434'), false, 'inverse: WHATWG special-authority-slashes state admits the backslash form');
  assert.equal(isOllamaEndpoint('http://localhost:11434\\path'), false, 'inverse: the backslash path parses in the crate, the port text here carries it');
  assert.equal(isOllamaEndpoint('http:///localhost:11434'), false, 'inverse: the extra-slash form parses in the crate, the empty authority fails the host check here');
  assert.equal(isOllamaEndpoint('http:localhost:11434'), false, 'inverse: the bare no-slash form parses in the crate');
  assert.equal(isOllamaEndpoint('http:/localhost:11434'), false, 'inverse: the single-slash form parses in the crate');
  assert.equal(isOllamaEndpoint('http://user name@localhost:11434'), false, 'inverse: the crate percent-encodes userinfo spaces and parses port 11434; the whitespace guard answers false here');
  assert.equal(isOllamaEndpoint('http://loc\uFEFFalhost:11434'), false, 'inverse: the crate IDNA strips an interior U+FEFF inside domains; the whitespace guard answers false here');
  // Trim-set agreement (round-38 finding 6c: the sequential edge strip
  // mirrors base_url.trim() + the crate preprocessing exactly).
  assert.equal(isOllamaEndpoint('\u0085http://localhost:11434'), true, 'agreement: Rust str::trim strips the leading NEL edge; the JS strip does too (JS .trim() used to keep it and answer false)');
  assert.equal(isOllamaEndpoint('\uFEFFhttp://localhost:11434'), false, 'agreement: neither str::trim nor the JS strip removes U+FEFF — the scheme check fails in both layers (JS .trim() used to strip it and answer true)');
  assert.equal(isOllamaEndpoint('http://localhost:11434\u0001'), true, 'agreement: str::trim keeps the trailing C0, the crate preprocessing strips it; the JS strip now does the same');
  assert.equal(isOllamaEndpoint('\u0000\u0085http://localhost:11434'), false, 'agreement: the NUL-then-NEL edge stops after the NUL in BOTH layers (str::trim does not cross the NUL; the C0 strip does not cross the NEL) — a union-set strip would answer true');
});

test('normalizeBaseUrlKey trims URL edges with the exact Rust str::trim set (round-38 finding 6c)', () => {
  // str::trim strips U+0085 (NEL) but not U+FEFF (BOM); JS .trim() was the
  // reverse. The key chain must fold NEL edges like trim_url_tail does.
  assert.equal(
    normalizeBaseUrlKey('\u0085https://a.com/v1'),
    normalizeBaseUrlKey('https://a.com/v1'),
    'a NEL edge folds like Rust str::trim',
  );
  assert.equal(
    normalizeBaseUrlKey('https://a.com/v1\u0085'),
    normalizeBaseUrlKey('https://a.com/v1'),
    'a trailing NEL edge folds too',
  );
  assert.notEqual(
    normalizeBaseUrlKey('\uFEFFhttps://a.com/v1'),
    normalizeBaseUrlKey('https://a.com/v1'),
    'a BOM edge stays in the key like Rust (str::trim does not strip U+FEFF)',
  );
  // Interior whitespace is not an edge and stays in both layers.
  assert.notEqual(
    normalizeBaseUrlKey('https://a\u0085.com/v1'),
    normalizeBaseUrlKey('https://a.com/v1'),
    'an interior NEL is not an edge in either layer',
  );
});

test('normalizeBaseUrlKey folds the coding-plan canonical rewrite like normalize_provider_metadata (round-38 finding 6a)', () => {
  // identify_coding_plan_endpoint ASCII-lowercases the suffix-stripped URL,
  // matches the canonical literal exactly, and normalize_provider_metadata
  // REPLACES the stored base_url with it — so a mixed-case path spelling
  // persists as the canonical lowercase row in Rust. The form key must fold
  // the same rewrite or the second mixed-case save passes the guard and the
  // native writer lands both at one canonical identity.
  assert.equal(
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/CODING/paas/v4'),
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/coding/paas/v4'),
    'a mixed-case coding-plan path folds onto the canonical key',
  );
  assert.equal(
    normalizeBaseUrlKey('https://API.KIMI.AI/CODING/V1'),
    normalizeBaseUrlKey('https://api.kimi.ai/coding/v1'),
    'the overseas Kimi coding path folds case-insensitively like the Rust probe',
  );
  assert.equal(
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/CODING/paas/v4/chat/completions/'),
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/coding/paas/v4'),
    'a completion-suffixed mixed-case spelling folds after the suffix strip (the Rust identifier sees the stripped shape)',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/CODING/other'),
    normalizeBaseUrlKey('https://open.bigmodel.cn/api/coding/paas/v4'),
    'a non-canonical path never matches the identifier (exact-equality arms)',
  );
  assert.notEqual(
    normalizeBaseUrlKey('https://gw.example.com/api/CODING/paas/v4'),
    normalizeBaseUrlKey('https://gw.example.com/api/coding/paas/v4'),
    'a non-listed host keeps its path case — the fold is scoped to the coding-plan hosts',
  );
});

test('CODING_PLAN_CANONICAL_URLS stays mechanically equal to the Rust identify arms (round-38 finding 6a)', () => {
  // Same mechanical-pin pattern as the vendor table above: a coding-plan
  // endpoint added on one side would silently drift on the other, and the
  // layers would disagree about which mixed-case spellings fold.
  const rustSrc = readUtf8Lf(
    path.join(root, 'src-tauri', 'src', 'platform', 'prefs', 'model.rs'),
    'utf8',
  );
  const fnStart = rustSrc.indexOf('pub(super) fn identify_coding_plan_endpoint(');
  assert.notStrictEqual(fnStart, -1, 'prefs/model.rs identify_coding_plan_endpoint moved — update this guard');
  const fnBody = rustSrc.slice(fnStart, rustSrc.indexOf('\n}', fnStart));
  const rustUrls = [];
  for (const match of fnBody.matchAll(/"(https:\/\/[^"]+)"/g)) rustUrls.push(match[1]);
  const jsSource = readUtf8Lf(srcPath, 'utf8');
  const setStart = jsSource.indexOf('const CODING_PLAN_CANONICAL_URLS = new Set([');
  assert.notStrictEqual(setStart, -1, 'CODING_PLAN_CANONICAL_URLS moved — update this guard');
  const setEnd = jsSource.indexOf(']);', setStart);
  const jsUrls = [];
  for (const match of jsSource.slice(setStart, setEnd).matchAll(/'(https:\/\/[^']+)'/g)) jsUrls.push(match[1]);
  assert.ok(rustUrls.length >= 10, `rust arms parsed: ${rustUrls.length}`);
  assert.deepStrictEqual(
    [...jsUrls].sort((a, b) => a.localeCompare(b)),
    [...new Set(rustUrls)].sort((a, b) => a.localeCompare(b)),
    'the coding-plan canonical set must match the Rust identify arms',
  );
});

test('exposed whitespace before trailing slash folds identically to clean official/custom URLs (round-12 finding 9)', () => {
  const wsForms = [' /', '\u00A0/', '\u0085/'];
  for (const tail of wsForms) {
    const openaiUrl = `https://api.openai.com${tail}`;
    const openaiDraftRoute = draftEffectiveRoute('', 'openai', 'gpt-6.1-sol', openaiUrl, '');
    assert.equal(isOfficialOpenaiBaseUrl(openaiUrl), true, `OpenAI official route gate must see ${JSON.stringify(openaiUrl)}`);
    assert.equal(normalizeBaseUrlKey(openaiUrl), 'https://api.openai.com', `OpenAI canonical key for ${JSON.stringify(openaiUrl)}`);
    assert.equal(openaiDraftRoute, 'openai_responses', `OpenAI draft route for ${JSON.stringify(openaiUrl)}`);

    const savedOpenai = { model: 'gpt-6.1-sol', base_url: 'https://api.openai.com', preset: 'openai', endpoint_mode: null, vendor: 'openai' };
    const savedRoute = savedModelEffectiveRoute(savedOpenai);
    assert.equal(
      pairConflict(identityPair('gpt-6.1-sol', openaiUrl, openaiDraftRoute, 'openai'), identityPair('gpt-6.1-sol', savedOpenai.base_url, savedRoute, 'openai')),
      true,
      `pairConflict must catch the existing OpenAI row for ${JSON.stringify(openaiUrl)}`,
    );
    assert.equal(
      [...modelDuplicationKeys('gpt-6.1-sol', openaiUrl, openaiDraftRoute, 'openai')].some(key =>
        new Set(modelDuplicationKeys('gpt-6.1-sol', savedOpenai.base_url, savedRoute, 'openai')).has(key)),
      true,
      `modelDuplicationKeys must hit the existing OpenAI row keys for ${JSON.stringify(openaiUrl)}`,
    );

    const dsUrl = `https://api.deepseek.com${tail}`;
    const dsDraftRoute = draftEffectiveRoute('', 'deepseek', 'deepseek-flash', dsUrl, '');
    assert.equal(isOfficialDeepSeekBaseUrl(dsUrl), true, `DeepSeek surface for ${JSON.stringify(dsUrl)}`);
    assert.equal(isOfficialDeepSeekBetaBaseUrl(dsUrl), false, `non-beta DeepSeek spelling must not hit beta for ${JSON.stringify(dsUrl)}`);
    assert.equal(normalizeBaseUrlKey(dsUrl), 'https://api.deepseek.com', `DeepSeek canonical key for ${JSON.stringify(dsUrl)}`);
    assert.equal(dsDraftRoute, '', `DeepSeek draft route for ${JSON.stringify(dsUrl)}`);

    const dsBetaUrl = `https://api.deepseek.com/beta${tail}`;
    assert.equal(isOfficialDeepSeekBetaBaseUrl(dsBetaUrl), true, `DeepSeek beta surface for ${JSON.stringify(dsBetaUrl)}`);
    assert.equal(normalizeBaseUrlKey(dsBetaUrl), 'https://api.deepseek.com/beta', `DeepSeek beta key stays distinct from origin for ${JSON.stringify(dsBetaUrl)}`);
    assert.equal(draftEffectiveRoute('', 'deepseek', 'deepseek-flash', dsBetaUrl, ''), '', `DeepSeek beta chat route for ${JSON.stringify(dsBetaUrl)}`);

    const customUrl = `https://gateway.example.com/custom${tail}`;
    assert.equal(normalizeBaseUrlKey(customUrl), 'https://gateway.example.com/custom', `custom gateway key must not keep exposed tail whitespace for ${JSON.stringify(customUrl)}`);
    assert.equal(draftEffectiveRoute('', 'openai_compatible', 'custom-model', customUrl, ''), '', `custom gateway draft route for ${JSON.stringify(customUrl)}`);
  }
});

test('normalizeBaseUrlKey folds host case ASCII-only, like to_ascii_lowercase', () => {
  // Round-6 review: the Rust key folds scheme+host with
  // `to_ascii_lowercase`, so a non-ASCII (IDN) host keeps its case in the
  // identity key in BOTH layers — a Unicode `toLowerCase` folded
  // `MÜNCHEN`/`münchen` to one key in the JS mirror only and refused a save
  // the backend contract admits (the residual that non-ASCII spellings of
  // one punycode host stay two rows is disclosed in `canonical_url_key`).
  assert.notEqual(
    normalizeBaseUrlKey('http://MÜNCHEN.example/v1'),
    normalizeBaseUrlKey('http://münchen.example/v1'),
    'IDN host case stays distinct in the key, matching to_ascii_lowercase',
  );
  assert.equal(
    normalizeBaseUrlKey('http://MÜNCHEN.example/v1'),
    'http://mÜnchen.example/v1',
    'ASCII letters in the host still fold; only non-ASCII bytes pass through (to_ascii_lowercase parity)',
  );
  assert.equal(
    normalizeBaseUrlKey('HTTP://EXAMPLE.COM/v1'),
    normalizeBaseUrlKey('http://example.com/v1'),
    'ASCII scheme/host case still folds; the path is preserved (positive control)',
  );
  assert.equal(
    normalizeBaseUrlKey('http://USER:PASS@EXAMPLE.COM/v1'),
    normalizeBaseUrlKey('http://USER:PASS@example.com/v1'),
    'host case folds while identical userinfo stays verbatim',
  );
  assert.notEqual(
    normalizeBaseUrlKey('http://USER:PASS@EXAMPLE.COM/v1'),
    normalizeBaseUrlKey('http://user:pass@example.com/v1'),
    'userinfo case is preserved (not case-folded with the host)',
  );
});

test('normalizeBaseUrlKey keeps the no-scheme arm Unicode, like to_lowercase (982 pin gap)', () => {
  // canonical_url_key_raw (prefs/model.rs): a spelling WITHOUT `://` folds
  // with Unicode `to_lowercase` (`return trimmed.to_lowercase();`), and the
  // JS mirror deliberately matches — the ASCII-only fold above starts at
  // the SCHEME-bearing arm only. İ (U+0130) is the sharp cell: its Unicode
  // fold is `i` + combining dot above (U+0307, length-shifting), while an
  // ASCII-only fold would keep İ verbatim — pin the Unicode outcome so an
  // ASCII-only revert of the no-scheme arm goes red.
  assert.equal(
    normalizeBaseUrlKey('İ.example'),
    'i\u0307.example',
    'the schemeless key folds with Unicode toLowerCase: İ → i + combining dot above',
  );
  assert.notEqual(
    normalizeBaseUrlKey('İ.example'),
    'İ.example',
    'control: the ASCII-only fold outcome stays distinct — this pin fails if the no-scheme arm folds ASCII-only',
  );
});

test('normalizeBaseUrlKey keeps the residual family cells distinct', () => {
  // Round-7 review: the residual family's KEY-layer cells were
  // disclosure-only — pin them so "all layers agree on every cell" stays
  // execution-checked on the JS side too (the Rust side is pinned by
  // `canonical_url_key_keeps_the_residual_family_cells_distinct` in
  // prefs/mod.rs). These assert the DOCUMENTED agreement, not a desired
  // fold: each spelling stays a distinct key in BOTH layers.
  const base = normalizeBaseUrlKey('https://api.example.com/v1');
  assert.notEqual(normalizeBaseUrlKey('https://api.example.com/v1?x=1'), base, '?query stays a distinct key (residual family)');
  assert.notEqual(normalizeBaseUrlKey('https://api.example.com/v1#frag'), base, '#fragment stays a distinct key (residual family)');
  assert.notEqual(normalizeBaseUrlKey('https://api.example.com:0443/v1'), base, ':0443 is not the literal :443 strip (residual family)');
  assert.notEqual(
    normalizeBaseUrlKey('https://api.example.com:0443/v1'),
    normalizeBaseUrlKey('https://api.example.com:443/v1'),
    ':0443 and :443 spellings stay distinct (residual family)',
  );
  // Query/fragment case is preserved (the authority scan stops at ?/# and
  // lowercases only scheme+host), and the default-port strip still applies
  // when the query follows the port.
  assert.notEqual(
    normalizeBaseUrlKey('https://api.example.com/v1?Token=ABC'),
    normalizeBaseUrlKey('https://api.example.com/v1?token=abc'),
    'query case stays case-sensitive',
  );
  assert.equal(
    normalizeBaseUrlKey('https://api.example.com:443?x=1'),
    normalizeBaseUrlKey('https://api.example.com?x=1'),
    'default port folds before a query tail',
  );
});

test('ollamaCanonicalName mirrors the Rust tagless fold and preserves case', () => {
  assert.equal(ollamaCanonicalName('llama3'), 'llama3:latest');
  assert.equal(ollamaCanonicalName('llama3:latest'), 'llama3:latest');
  assert.equal(ollamaCanonicalName('ns/llama3'), 'ns/llama3:latest');
  assert.equal(ollamaCanonicalName('host:5000/ns/model'), 'host:5000/ns/model:latest');
  assert.equal(ollamaCanonicalName('LLAMA3'), 'LLAMA3:latest', 'case is preserved — the server canonical form does not fold it');
});

test('a custom-preset record at an Ollama endpoint collides on the tagless alias', () => {
  const baseUrl = 'http://127.0.0.1:11434/v1';
  const saved = savedModelKeys([{ model: 'llama3', base_url: baseUrl, preset: 'openai_compatible' }]);
  assert.equal(
    keysHit(modelDuplicationKeys('llama3:latest', baseUrl, '', 'openai_compatible'), saved),
    true,
    'one served Ollama model must not be addable as a second row',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('LLAMA3:latest', baseUrl, '', 'openai_compatible'), saved),
    false,
    'case stays exact — folding it would invent an alias the server does not honour',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('llama3', baseUrl, '', 'openai_compatible'), saved),
    true,
    'the exact spelling still collides through the E: channel',
  );
});

test('a non-Ollama gateway keeps the :latest literal distinct', () => {
  const baseUrl = 'https://gateway.test/v1';
  const saved = savedModelKeys([{ model: 'llama3', base_url: baseUrl, preset: 'openai_compatible' }]);
  assert.equal(
    keysHit(modelDuplicationKeys('llama3:latest', baseUrl, '', 'openai_compatible'), saved),
    false,
    'the endpoint alias must stay scoped to Ollama endpoints',
  );
});

test('pairConflict mirrors the native three-arm predicate', () => {
  const bare = identityPair('llama3', 'http://127.0.0.1:11434/v1', '', 'openai_compatible');
  const tagged = identityPair('llama3:latest', 'http://127.0.0.1:11434/v1', '', 'openai_compatible');
  const gateway = identityPair('llama3:latest', 'https://gateway.test/v1', '', 'openai_compatible');
  assert.equal(pairConflict(bare, tagged), true);
  assert.equal(pairConflict(bare, gateway), false);
  assert.equal(ollamaModelKey('llama3', 'http://127.0.0.1:11434/v1', ''), ollamaModelKey('llama3:latest', 'http://127.0.0.1:11434/v1', ''));
});

test('official endpoint paths fold to one identity (bare / /v1; /beta keeps its own key)', () => {
  const saved = savedModelKeys([{ model: 'deepseek-chat', base_url: 'https://api.deepseek.com', preset: 'deepseek' }]);
  // Non-beta fold (round-11 finding 5): the origin and /v1 spellings are
  // ONE booking key in both layers.
  for (const url of ['https://api.deepseek.com/v1', 'https://api.deepseek.com/v1/']) {
    assert.equal(
      keysHit(modelDuplicationKeys('deepseek-chat', url, '', 'deepseek'), saved),
      true,
      `${url} must fold onto the bare official endpoint`,
    );
  }
  // Beta is its OWN booking key (round-11 finding 5): the beta surface is a
  // distinct wire (beta/chat/completions with function.strict kept), so the
  // former fold onto the origin merged two API surfaces into one selectable
  // row. Regression direction: dropping the beta arm from
  // normalizeBaseUrlKey lets the union predicate fold /beta onto the origin
  // key and turns BOTH asserts below red.
  const savedBeta = savedModelKeys([{ model: 'deepseek-chat', base_url: 'https://api.deepseek.com/beta', preset: 'deepseek' }]);
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/beta', '', 'deepseek'), saved),
    false,
    '/beta must NOT fold onto the origin key — two selectable rows for two official surfaces',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/beta/', '', 'deepseek'), savedBeta),
    true,
    'the beta surface books its own canonical key (origin vs /beta = two rows, one Chat route)',
  );
  const tenant = savedModelKeys([{ model: 'deepseek-chat', base_url: 'https://gw.test/t-a/v1', preset: 'deepseek' }]);
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://gw.test/t-b/v1', '', 'deepseek'), tenant),
    false,
    'a non-official host keeps its path — a path segment may be a tenant id',
  );
  // OpenAI boundary pins (option B kept for that host): the openai
  // predicate still normalizes the explicit default port, so a :443
  // spelling IS the official openai endpoint in BOTH layers.
  const openaiSaved = savedModelKeys([{ model: 'm', base_url: 'https://api.openai.com/v1', preset: 'openai_compatible' }]);
  assert.equal(
    keysHit(modelDuplicationKeys('m', 'https://api.openai.com', '', 'openai_compatible'), openaiSaved),
    true,
    'the openai origin and /v1 spellings fold to one identity',
  );
  for (const url of ['https://api.openai.com:443/v1', 'https://api.openai.com:443']) {
    assert.equal(
      keysHit(modelDuplicationKeys('m', url, '', 'openai_compatible'), openaiSaved),
      true,
      `${url} folds onto the official openai identity — same transport endpoint, same route`,
    );
  }
  assert.equal(
    keysHit(modelDuplicationKeys('m', 'https://api.openai.com:8443/v1', '', 'openai_compatible'), openaiSaved),
    false,
    'a non-default port keeps its distinct identity in both layers',
  );
  // DeepSeek residual family (round-11 finding 5; tracked in #992): the
  // predicates no longer strip :443, but the raw key above still omits the
  // default port — so a bare `:443` folds onto the origin KEY and
  // `:443/beta` onto the beta KEY even though the predicates answer false
  // and dispatch for those spellings falls to the record's preset arm.
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com:443', '', 'deepseek'), saved),
    true,
    'a bare :443 still folds onto the origin key via the raw key default-port omission',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com:443/beta', '', 'deepseek'), savedBeta),
    true,
    ':443/beta folds onto the beta key via the same raw-key port omission',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com:443/v1', '', 'deepseek'), saved),
    false,
    ':443/v1 keeps a path-bearing key — the port strip cannot remove the /v1 path',
  );
  // ASCII case: /V1 folds onto the origin (the surface predicate folds
  // case); /BETA reads the beta surface and books the BETA key, not the
  // origin. A strip-then-lowercase revert must go red here.
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/V1', '', 'deepseek'), saved),
    true,
    '/V1 must fold onto the bare official endpoint (ASCII case fold)',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/BETA', '', 'deepseek'), saved),
    false,
    '/BETA must NOT fold onto the origin key (the beta surface is distinct)',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/BETA', '', 'deepseek'), savedBeta),
    true,
    '/BETA books the beta key (ASCII case fold reads the beta surface)',
  );
  // REVIEW round-7: the fold is ASCII-only (Rust to_ascii_lowercase) — a
  // U+212A KELVIN homoglyph in the host must NOT fold onto the official
  // endpoint (Unicode toLowerCase used to fold it and over-merge here).
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepsee\u212A.com/v1', '', 'deepseek'), saved),
    false,
    'a U+212A homoglyph host stays distinct — the fold is ASCII-only',
  );
  // REVIEW round-8: same ASCII-only cell for the OpenAI twin — the
  // Responses remap must not fire for a homoglyph spelling of the official
  // host (a site-level Unicode revert of isOfficialOpenaiBaseUrl turns
  // this into openai_responses and goes red here).
  assert.equal(
    effectiveRouteKey(null, 'openai', 'gpt-6.1-sol', 'https://api.opena\u212Ai.com/v1'),
    '',
    'a U+212A homoglyph host stays off the official OpenAI arm — the Responses remap must not fire',
  );
  // RESCINDED compositions (round-11 finding 5; tracked in #992): the
  // former /beta+/v1 fixpoint folded every composition onto the origin
  // while the foundation's canonical tables never covered them. The
  // aligned predicates leave ALL of these outside the official family, so
  // each keeps a path-bearing key. Restoring the fixpoint loop (or the
  // in-loop exposed-separator re-trim it needed) turns these red.
  for (const url of [
    'https://api.deepseek.com/v1/beta',
    'https://api.deepseek.com/beta/v1',
    'https://api.deepseek.com:443/beta/v1',
    'https://api.deepseek.com/beta///v1',
    'https://api.deepseek.com/v1//beta',
    'https://api.deepseek.com/beta//v1',
    'https://api.deepseek.com:443//beta/v1',
  ]) {
    assert.equal(
      keysHit(modelDuplicationKeys('deepseek-chat', url, '', 'deepseek'), saved),
      false,
      `${url} keeps a path-bearing key — the fixpoint strips are rescinded with the foundation alignment`,
    );
  }
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com/tenant/v1', '', 'deepseek'), saved),
    false,
    'a tenant path under the official host keeps its distinct identity',
  );
  assert.equal(
    keysHit(modelDuplicationKeys('deepseek-chat', 'https://api.deepseek.com:8443/beta/v1', '', 'deepseek'), saved),
    false,
    'a non-default port keeps its distinct identity outside the official family',
  );
});

// REVIEW round-8 (review MAJOR follow-up): the vendor route folds are
// ASCII-only in BOTH route lanes, like the Rust vendor fold
// (`to_ascii_lowercase`) — Unicode toLowerCase folds a U+212A KELVIN
// homoglyph onto a recognized vendor ('ʞimi' → 'kimi', 'groʞ' → 'grok')
// and booked the vendor route while the backend kept the vendor
// unrecognized and rode the preset fallback. Each lane carries its own
// leg: a site-level Unicode revert of either fold (or of the shared
// helper) turns its homoglyph leg red; the ASCII companions prove the
// recognized path still answers.
test('vendor route folds are ASCII-only in both route lanes (round-8 review MAJOR follow-up)', () => {
  // savedModelEffectiveRoute lane (the record fold the identity keys book):
  // an anthropic-preset record with a homoglyph kimi stamp must ride the
  // preset's Messages wire, not the vendor's Chat route.
  assert.equal(
    savedModelEffectiveRoute({ preset: 'anthropic', vendor: '\u212Aimi', model: 'kimi-k2', base_url: 'https://relay.example.com/v1' }),
    'anthropic_messages',
    'a U+212A homoglyph vendor stays unrecognized — the anthropic preset fallback answers',
  );
  assert.equal(
    savedModelEffectiveRoute({ preset: 'anthropic', vendor: 'kimi', model: 'kimi-k2', base_url: 'https://relay.example.com/v1' }),
    '',
    'the real kimi vendor still books the Chat route (positive control)',
  );
  // effectiveRouteKey explicit-arm lane (the declaration→vendor fold):
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', '', '', '\u212Aimi'),
    'anthropic_messages',
    'the explicit-arm vendor fold is ASCII-only — the homoglyph falls through to the preset',
  );
  assert.equal(
    effectiveRouteKey('chat', 'anthropic', '', '', 'kimi'),
    '',
    'the explicit arm still recognizes the real vendor (positive control)',
  );
});

test('suffix strip reaches the tail fixpoint in one pass and books spaced DeepSeek URLs consistently', () => {
  const { stripChatCompletionsSuffixOnce, stripChatCompletionsSuffixProbe } = ctx;
  const battery = [
    'https://api.deepseek.com / /',
    'https://api.deepseek.com /chat/completions /chat/completions',
    'https://relay.example/v1 /chat/completions / /chat/completions',
    'https://api.openai.com/v1\u00A0/\u0085/',
    ' /',
    '',
    'https://api.deepseek.com/v1/chat/completions\u{FEFF}/chat/completions',
  ];
  for (const input of battery) {
    const once = stripChatCompletionsSuffixOnce(input);
    assert.equal(stripChatCompletionsSuffixOnce(once), once, `Once idempotent on ${JSON.stringify(input)}`);
    assert.equal(stripChatCompletionsSuffixProbe(input), once, `Probe equals Once on ${JSON.stringify(input)}`);
    assert.equal(stripChatCompletionsSuffixProbe(once), once, `Probe idempotent on ${JSON.stringify(input)}`);
  }
  assert.equal(stripChatCompletionsSuffixOnce('https://api.deepseek.com / /'), 'https://api.deepseek.com');
  assert.equal(stripChatCompletionsSuffixOnce('https://api.deepseek.com /chat/completions /chat/completions'), 'https://api.deepseek.com');
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com / /'), true, 'trailing-space slash paste hits official DeepSeek surface');
  assert.equal(isOfficialDeepSeekBaseUrl('https://api.deepseek.com /chat/completions /chat/completions'), true, 'wrapped multi-suffix paste hits official DeepSeek surface');
  assert.equal(normalizeBaseUrlKey('https://api.deepseek.com / /'), 'https://api.deepseek.com', 'booking key lands on clean origin, not a trailing-space key');
  assert.equal(normalizeBaseUrlKey('https://api.deepseek.com /chat/completions /chat/completions'), 'https://api.deepseek.com');
  assert.equal(isOfficialOpenaiBaseUrl('https://api.openai.com / /'), true, 'OpenAI official gate agrees on trailing slash-whitespace paste');
});
