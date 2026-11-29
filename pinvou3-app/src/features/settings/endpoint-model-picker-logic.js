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

const normalizeBaseUrlKey = baseUrl => {
  // while + endsWith instead of a /\/+$/ regex: sonarjs/super-linear-regex
  // flags the trailing-slash strip and the loop is just as clear. The
  // scheme+authority lowercases at the end of this function (hosts are
  // case-insensitive); the path keeps its case — see the fold at the
  // bottom for the RFC 3986 contract.
  let text = String(baseUrl || '').trim();
  while (text.endsWith('/')) text = text.slice(0, -1);
  // Mirror the Rust persistence normalization (strip_chat_completions_suffix,
  // src-tauri/src/platform/prefs/model.rs): upsert_model rewrites a
  // /chat/completions-suffixed URL to its base before the record is ever
  // listed, so the dedup key must fold the same suffix or a booking made from
  // the raw form URL can never match its own canonical listed record — the
  // false already-exists guard would then survive the record's deletion for
  // the whole session (review P2: full-URL → canonical list → delete →
  // re-add). The suffix matches case-insensitively on a folded copy with the
  // prefix case preserved, then the whole text lowercases as before — the
  // same single strip, not a loop, byte-identical to the Rust arm.
  if (text.toLowerCase().endsWith('/chat/completions')) {
    text = text.slice(0, -'/chat/completions'.length);
  }
  // The native store keeps normalizing across passes: a repeated separator
  // immediately before the completion path ("/v1//chat/completions")
  // exposes a fresh trailing slash after the suffix strip, and the save
  // pass re-normalizes the whole list (normalize_saved_model_metadata →
  // strip_chat_completions_suffix's trim-tail) so the listed key is "/v1"
  // while an unstripped form key would stay "/v1/" — the successful refresh
  // then appears to omit the submitted key and a later save can book a
  // second record for the same endpoint. Strip again after the suffix fold
  // so the booking key matches the canonical listed identity (review P2).
  while (text.endsWith('/')) text = text.slice(0, -1);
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
  const minimaxLegacyOrigin = 'https://api.minimax.chat';
  if (text.length >= minimaxLegacyOrigin.length) {
    const probe = text.slice(0, minimaxLegacyOrigin.length).toLowerCase();
    if (probe === minimaxLegacyOrigin
      && (text.length === minimaxLegacyOrigin.length || text.charAt(minimaxLegacyOrigin.length) === '/')) {
      text = 'https://api.minimaxi.com' + text.slice(minimaxLegacyOrigin.length);
    }
  }
  // Hosts are case-insensitive (DNS), but paths are case-sensitive
  // (RFC 3986 §6.2.2.1 / §3.3): a gateway path segment can be a
  // tenant/resource id, so two case-variant paths are two distinct
  // endpoints. Fold the scheme+authority only and keep the path's case —
  // the same contract as the Rust canonical_url_key identity line
  // (review P2: a path-casing difference must not merge two endpoints).
  const schemeEnd = text.indexOf('://');
  if (schemeEnd === -1) return text.toLowerCase();
  const authorityStart = schemeEnd + 3;
  const slash = text.indexOf('/', authorityStart);
  const authorityEnd = slash === -1 ? text.length : slash;
  return text.slice(0, authorityEnd).toLowerCase() + text.slice(authorityEnd);
};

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
 * Ollama fold (round-2 review minor-17): the Rust enrichment matcher resolves
 * a bare name to its canonical `{name}:latest` (ollama_canonical_name), so a
 * saved `llama3` and a discovery row `llama3:latest` are the SAME model and
 * must dedup as one — exactly one trailing `:latest` is stripped on BOTH
 * sides (this same function hashes saved keys and row keys, so the fold is
 * symmetric). Tradeoff: a literal non-Ollama pair `x` vs `x:latest` now
 * over-dedupes into one entry — accepted, mirroring the Rust matcher; any
 * other tag (`x:v1`) or a deeper `:latest` never folds (a different tag is a
 * different model).
 * @param {string} modelId Wire model id.
 * @param {string} baseUrl Endpoint base URL the model was found on / saved with.
 * @param {string} [endpointMode] Effective endpoint protocol ('' = default Chat
 *   Completions; e.g. 'full_chat_completions' for the Responses-style route).
 *   A gateway can serve the same model at the same base URL under both
 *   protocols, so the route is part of the persisted identity (review P2).
 */
export function modelDuplicationKey(modelId, baseUrl, endpointMode) {
  let id = (modelId || '').trim().toLowerCase();
  if (id.endsWith(':latest')) id = id.slice(0, -':latest'.length);
  const route = (endpointMode || '').trim().toLowerCase();
  return `${id}\n${normalizeBaseUrlKey(baseUrl)}\n${route}`;
}

/**
 * Key set of already-saved models, used to tag/disable picker rows and to
 * dedupe the "add all" batch.
 * @param {Array<{model?: string, id?: string, base_url?: string}>} savedModels SavedModel records.
 * @returns {Set<string>} Keys as produced by modelDuplicationKey.
 */
export function savedModelKeys(savedModels) {
  const keys = new Set();
  for (const model of Array.isArray(savedModels) ? savedModels : []) {
    if (!model) continue;
    const wireId = model.model || model.id;
    if (!wireId) continue;
    keys.add(modelDuplicationKey(wireId, model.base_url, model.endpoint_mode));
  }
  return keys;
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
 * rows already saved (same model id + base_url) are skipped, duplicate ids
 * inside one listing collapse to the first occurrence, and the batch caps at
 * `limit` entries with a `truncated` flag for the confirm copy (spec §2.6).
 * @param {Array<{id: string}>} rows - Normalized picker rows.
 * @param {Set<string>} savedKeys - Keys from savedModelKeys.
 * @param {string} baseUrl - The base URL the batch would be saved with.
 * @param {number} [limit] - Batch cap (default ADD_ALL_BATCH_LIMIT).
 * @returns {{addable: Array, truncated: boolean, duplicates: number}} Batch plan; duplicates counts skipped rows.
 */
export function splitBatchAdd(rows, savedKeys, baseUrl, limit = ADD_ALL_BATCH_LIMIT) {
  const all = Array.isArray(rows) ? rows : [];
  const saved = savedKeys instanceof Set ? savedKeys : new Set();
  const seenInBatch = new Set();
  const unique = [];
  let duplicates = 0;
  for (const row of all) {
    if (!row || !row.id) continue;
    const key = modelDuplicationKey(row.id, baseUrl);
    if (saved.has(key) || seenInBatch.has(key)) {
      duplicates += 1;
      continue;
    }
    seenInBatch.add(key);
    unique.push(row);
  }
  return {
    addable: unique.slice(0, limit),
    truncated: unique.length > limit,
    duplicates,
  };
}
