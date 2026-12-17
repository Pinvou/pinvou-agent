//! 模型预设（ModelPreset）与其模板/端点事实，自 prefs 模块抽离。
//!
//! `ModelPreset` 决定 provider 路由 + 添加模型模板；默认 base_url/model、
//! Coding Plan 端点识别、直连 chat/completions 的能力校验与上下文窗口兜底
//! 都收敛在这一处，bridge / monitor / memory / review 不再各自抄一份。

use serde::{Deserialize, Serialize};

use super::is_bare_https_authority_base_url;
use crate::core::model_endpoint::{is_ollama_endpoint, ollama_canonical_name};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelPreset {
    /// 默认本地 vLLM：qwen36_35b_256k @ 127.0.0.1:8000/v1
    LocalVllm,
    /// DeepSeek 官方 API
    Deepseek,
    /// Kimi (Moonshot)
    Kimi,
    /// OpenAI 兼容 API（自托管 / 代理 / 其他 OpenAI 兼容厂商；OpenAI 官方请用 Openai）
    OpenaiCompatible,
    /// 通义千问 (Qwen)
    Qwen,
    /// 豆包 (火山方舟)
    Doubao,
    /// MiniMax
    Minimax,
    /// 智谱 GLM
    Glm,
    /// 小米 MiMo
    Mimo,
    /// OpenAI 官方 API
    Openai,
    /// Custom OpenAI Responses endpoints (the `/v1/responses` protocol).
    /// Rides the foundation's named-custom route with
    /// `wire = "responses"` (see the bridge's `engine_route_provider`) — the
    /// third custom protocol surface beside "OpenAI Compatible" (Chat
    /// Completions) and "Anthropic" (Messages).
    OpenaiResponses,
    /// Anthropic Claude（Messages 原生协议，底座内建 anthropic provider）
    Anthropic,
    /// Google Gemini（OpenAI 兼容端点）
    Gemini,
    /// xAI Grok
    Xai,
}

pub const MODEL_PROVIDER_KIND_CODING_PLAN: &str = "coding_plan";
pub const MODEL_PROVIDER_KIND_OFFICIAL_API: &str = "official_api";
pub const MODEL_PROVIDER_KIND_CUSTOM: &str = "custom";

pub(super) fn trim_url_tail(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

/// 身份键的模型规范线（review P2，作用域化别名）：trim；仅当 preset 属于
/// 本地家族（`local_vllm`）时再小写并剥一个尾 `:latest`。这是 preset 作用
/// 域的折叠：Ollama 端点上的 `{name}`/`{name}:latest` 端点别名由
/// [`identity_ids_conflict`] 第 3 支按端点作用域单独处理，与本函数无关。
/// custom/云网关对精确 ID 定义各自语义——精确匹配网关（如 FastChat 可同
/// 时注册 `Foo` 与 `foo` 两个不同 ID 并按精确匹配校验）要求保留精确大小
/// 写，不做任何别名折叠——同一网关的精确 ID 与带 `:latest` 字面量后缀
/// 的 ID 是两条合法配置。
pub(crate) fn canonical_model_id(model: &str, preset: ModelPreset) -> String {
    let trimmed = model.trim();
    if preset == ModelPreset::LocalVllm {
        let id = trimmed.to_lowercase();
        return id.strip_suffix(":latest").map(str::to_owned).unwrap_or(id);
    }
    trimmed.to_owned()
}

/// Three-line identity comparison (review P2 round-35, cross-form exact
/// identity). Callers have already established that endpoint and route
/// match; this decides whether the two ids denote one configuration.
///
/// 1. Exact bytes across forms — a local `MiXeD` and a custom `MiXeD` at the
///    same URL and route are one wire id and one destination.
/// 2. The local-family lane fold (case + one trailing `:latest`) when BOTH
///    sides carry the `local_vllm` preset.
/// 3. The Ollama endpoint alias when BOTH sides point at an Ollama endpoint:
///    a tagless name and its `{name}:latest` canonical form are one served
///    model. This is deliberately endpoint-scoped, not preset-scoped —
///    [`crate::core::model_endpoint::ollama_canonical_name`] is applied by
///    the probe/adoption gates (`app::commands::settings`,
///    `features::monitor::model_probe`) with NO preset parameter, so a
///    custom-preset record aimed at an Ollama endpoint resolves the same way
///    and must not persist a second row for one served model at the same
///    canonical endpoint key (path-differing spellings, e.g. `/v1` versus
///    the bare endpoint, remain the disclosed residual below). Case is
///    preserved here because `ollama_canonical_name` preserves it — folding
///    case here would fold identities the ADJOINING layers treat as
///    distinct. (REVIEW round-7 wording, round-8 symbol correction, round-8
///    count correction: the former "an alias the server does not honour"
///    asserted an external fact this codebase itself does not uniformly
///    rely on — of the canonicalizer's usage sites, only
///    `model_probe::native_display_window_adoptable` pairs the
///    canonicalizer's OUTPUT with `eq_ignore_ascii_case` against the
///    server's reported ids; `model_probe::parse_models_response` and the
///    `settings` match ladder apply `eq_ignore_ascii_case` to the RAW name
///    and compare the canonical form exactly (the former "three of the six
///    sites" miscounted), so a case-variant pair can both adopt the same
///    served model's facts through that one gate.
///    That one-served-model-two-rows survivor through the case dimension is
///    pinned and deliberate (exact-match-gateway doctrine); state the
///    tension instead of asserting the server fact.)
///
/// Custom/cloud ids outside those two lanes keep exact bytes: exact-match
/// gateways register `Foo` and `foo` as distinct ids.
///
/// The relation is deliberately NOT transitive: at one Ollama endpoint,
/// `llama3`/local ~ `LLAMA3`/local (lane 2) and `LLAMA3`/local ~
/// `LLAMA3:latest`/custom (lane 3), while `llama3`/local ≁
/// `LLAMA3:latest`/custom (lane 3 is endpoint-scoped, lane 2 is
/// local-only). Admission only ever tests PAIRS, so nothing composes the
/// arms transitively — but an editor adding a lane must not assume `~` is
/// an equivalence (the concrete triple is registered in #992).
pub(crate) fn identity_ids_conflict(
    a_model: &str,
    a_preset: ModelPreset,
    a_base_url: &str,
    b_model: &str,
    b_preset: ModelPreset,
    b_base_url: &str,
) -> bool {
    if a_model.trim() == b_model.trim() {
        return true;
    }
    if a_preset == ModelPreset::LocalVllm
        && b_preset == ModelPreset::LocalVllm
        && canonical_model_id(a_model, a_preset) == canonical_model_id(b_model, b_preset)
    {
        return true;
    }
    is_ollama_endpoint(a_base_url)
        && is_ollama_endpoint(b_base_url)
        && ollama_canonical_name(a_model.trim()) == ollama_canonical_name(b_model.trim())
}

/// The cheap identity dimensions of one configuration: the wire id, the
/// preset lane and the endpoint (canonicalized by [`canonical_url_key`]).
/// The fourth slot dimension - the effective WIRE route - is NOT carried
/// here: it is the most expensive dimension to produce (it re-runs the
/// vendor/preset ladder), so [`same_identity_slot`] takes each side's
/// route as a deferred computation and never runs it once the cheap id
/// gate has already failed. Borrowed, so the record-less gate
/// (resolve_model_identity, which receives an incoming edit as loose
/// fields) compares against stored records through the same definition as
/// the record-shaped gates.
pub(super) struct IdentityKey<'a> {
    pub(super) model: &'a str,
    pub(super) preset: ModelPreset,
    pub(super) base_url: &'a str,
}

/// ONE definition of "these two configurations occupy the same identity
/// slot" - the admission rule every duplicate-save gate shares
/// (upsert_model, resolve_model_identity, identity_occupied,
/// destination_conflicts). A gate that needs more than the slot relation
/// (which row it excludes, whether an edit INTRODUCES a conflict) layers
/// that on top of this predicate instead of re-spelling the three
/// dimensions - re-spelling them is what let the copies drift apart.
///
/// The conjuncts are evaluated cheapest-first and every expensive
/// computation is deferred until the cheap id gate passes:
/// destination_conflicts runs this relation for the old AND the proposed
/// record against every stored row, so an N-model list of unrelated ids
/// must not pay N canonicalizations and 2N route evaluations per edit.
/// All three conjuncts are pure functions of the records' fields
/// (identity fold, canonical endpoint key, effective route), so the
/// evaluation order changes cost, never the result.
///
/// The route is part of the slot: a gateway can serve one model at one base
/// URL under Chat and Responses wires, and both rows are legitimate.
pub(super) fn same_identity_slot(
    a: &IdentityKey<'_>,
    b: &IdentityKey<'_>,
    a_route: impl FnOnce() -> String,
    b_route: impl FnOnce() -> String,
) -> bool {
    if !identity_ids_conflict(a.model, a.preset, a.base_url, b.model, b.preset, b.base_url) {
        return false;
    }
    let a_route = a_route();
    let b_route = b_route();
    a_route == b_route && canonical_url_key(a.base_url) == canonical_url_key(b.base_url)
}

pub(crate) fn strip_chat_completions_suffix(value: &str) -> String {
    // 幂等折叠（review P2，三重后缀证人）：归一化在多个阶段各跑一次
    // （save_model_inner 的 normalize_model_record、upsert_model 的记录
    // 三连、save_unlocked 的整列表 normalize_saved_model_metadata）——单条
    // strip 让每阶段只剥一个后缀，`destination_conflicts` 用同一规范线比较
    // 的是中间态 URL（`/v1/chat/completions`），漏判会在持久化终点与既有
    // `/v1` 身份相撞的编辑。循环剥到无后缀为止（每轮剥后重trim 尾斜杠，
    // 与多阶段持久化的实际折叠结果逐字节一致），身份在任一阶段都取终态。
    //
    // Linearized (round-11 finding 7): the loop used to lowercase the whole
    // remaining string EVERY iteration — O(N²) on repeated suffixes
    // (measured seconds on an 850KB spelling). One lowercase snapshot now
    // drives every iteration: each strip only removes a suffix (and the
    // re-trim only trims the tail), so the current `trimmed` is always a
    // prefix of the snapshot's source and ASCII lowercasing maps bytes 1:1
    // — `lower[..end]` stays byte-identical to
    // `trimmed[..end].to_ascii_lowercase()`, outcomes unchanged.
    let mut trimmed = trim_url_tail(value);
    let lower = trimmed.to_ascii_lowercase();
    const SUFFIX: &[u8] = b"/chat/completions";
    let lower_bytes = lower.as_bytes();
    let mut end = lower_bytes.len();
    loop {
        if end < SUFFIX.len() || &lower_bytes[end - SUFFIX.len()..end] != SUFFIX {
            break;
        }
        end -= SUFFIX.len();
        // Same re-trim the per-iteration `trim_url_tail` call applied to the
        // truncated string: a stripped suffix can expose trailing whitespace
        // of the original (`trim()` first, then trailing slashes).
        let rest = trimmed[..end].trim();
        end = rest.trim_end_matches('/').len();
    }
    trimmed.truncate(end);
    trimmed
}

/// Endpoint canonical line for the identity key: strip `/chat/completions`
/// suffixes → drop the trailing slash → lowercase scheme+host and omit the
/// default port. userinfo, path, query and fragment keep their original
/// case: userinfo may be a case-sensitive credential and path/query/fragment
/// may carry tenant/resource ids. The authority scan stops at `/`, `?` or
/// `#` so query/fragment text is never swept into the lowercased host.
/// Same contract as the frontend `normalizeBaseUrlKey` FOR
/// POST-NORMALIZATION INPUTS (REVIEW round-7 scoping): the JS form-side key
/// additionally folds the deprecated `api.minimax.chat` origin, which never
/// reaches this Rust line because every Rust key computation runs after
/// `normalize_provider_metadata` has already migrated the stored URL — a
/// future caller passing a raw legacy-origin URL would silently diverge
/// from the JS form-side booking.
fn canonical_url_key_raw(value: &str) -> String {
    // Contract: `value` is ALREADY suffix-stripped and tail-trimmed — the
    // only caller (`canonical_url_key`) passes its route probe straight
    // through. The strip used to run a second time here (round-11 finding
    // 7): every identity comparison paid the O(suffix) fold twice per key.
    let trimmed = value;
    let Some(scheme_end) = trimmed.find("://") else {
        return trimmed.to_lowercase();
    };
    let scheme = trimmed[..scheme_end].to_ascii_lowercase();
    let authority_start = scheme_end + "://".len();
    let authority_len = trimmed[authority_start..]
        .find(['/', '?', '#'])
        .unwrap_or(trimmed.len() - authority_start);
    let authority_end = authority_start + authority_len;
    let authority = &trimmed[authority_start..authority_end];
    let host_start = authority.rfind('@').map(|index| index + 1).unwrap_or(0);
    let host_port = authority[host_start..].to_ascii_lowercase();
    let host_port = strip_default_port(&host_port, &scheme);
    let mut key = String::with_capacity(trimmed.len());
    key.push_str(&scheme);
    key.push_str("://");
    key.push_str(&authority[..host_start]);
    key.push_str(host_port);
    key.push_str(&trimmed[authority_end..]);
    key
}

/// Identity endpoint key. The raw canonical line above is path-preserving,
/// which is right for arbitrary hosts (a path segment may be a tenant id)
/// but wrong for the OFFICIAL endpoint spellings whose route predicate
/// already folds their path: the official DeepSeek NON-BETA spellings
/// (`https://api.deepseek.com`, `…/v1`) fold to the canonical origin, the
/// official DeepSeek `/beta` spelling folds to its own canonical key — it
/// is a DISTINCT wire surface (`beta/chat/completions`, `function.strict`
/// kept; the foundation's `DEEPSEEK_CANONICAL_BETA_URLS` vs
/// `NON_BETA_URLS`), so folding it onto the origin merged two API surfaces
/// into one row (round-11 finding 5) — and [`is_official_openai_base_url`]
/// treats `https://api.openai.com` and `…/v1` the same way (`/beta` keeps
/// a path-bearing key on the OpenAI host — that predicate strips `/v1`
/// only), with [`crate::platform::prefs::SavedModel::effective_route`]
/// folding the official-host spellings to their routes (`""` Chat for
/// DeepSeek — both halves, since the beta surface is still the Deepseek
/// Chat provider; GPT/OpenAI records at `api.openai.com` ride
/// `openai_responses`). Keeping the path in the identity key made the
/// non-beta spellings persist as separate rows that all ride one runtime
/// route — the "two rows, one route" shape this identity contract exists
/// to prevent. Official non-beta spellings therefore collapse to the
/// canonical origin, `/beta` collapses to its own canonical key, and every
/// other host or spelling keeps its path.
///
/// Known residual family (most cells are agreed by both layers; the
/// residual is only INTERIOR shapes — the edge trim set AGREES, see
/// below; malformed Ollama-gate cells are disclosed at
/// `is_ollama_endpoint` and its JS twin, and the URL-parser-side key
/// remedy is tracked in #992): spellings that defeat the suffix/port
/// strips keep a path-bearing key while a preset-matching record still
/// rides the same provider wire — `?query` / `#fragment` tails, embedded
/// userinfo, leading-zero port spellings (`:0443`, `:011434`; the JS mirror
/// compares the predicate port numerically, but this key layer strips only
/// the literal `:443`/`:80`), dot-segment/percent-dot paths (`/v1/.`),
/// empty explicit ports (`host:/v1`), IPv4/IPv6 shorthand spellings
/// (`127.1`/`[0:0::1]` at `:11434`), trailing-dot hosts (`localhost.`), and
/// interior tabs in paths away from the strip boundary (whitespace exposed
/// AT the suffix-strip boundary is re-trimmed in both layers — see the
/// WHATWG note below). The edge trim set AGREES now (the JS-side
/// alignment landed: the form-side folds strip the exact Rust `str::trim`
/// White_Space set — `rustTrimText` — and re-trim strip-exposed tails
/// with `rustTrimEndText`, not ECMAScript `.trim()`/`\s`): both layers
/// strip a padded U+0085 NEL edge and keep a U+FEFF BOM edge, and the
/// edge cells are pinned as agreement in endpoint_model_picker.test.mjs
/// (round-11 finding 5 doc true-up — settled by the JS trim-set
/// alignment; the residual is only the interior shapes).
/// Two more disclosed shapes: the ASCII-only host case fold keeps
/// `MÜNCHEN`/`münchen` spellings of one punycode host as two rows in BOTH
/// layers (a Unicode JS `toLowerCase` used to fold them and refuse a save
/// this contract admits — round-6 review), and the JS-side WHATWG tab/newline
/// input strip maps an interior-tab authority to its own distinct key in BOTH
/// layers (a tab AWAY from the suffix-strip boundary is KEPT in both key
/// layers; whitespace EXPOSED AT the strip boundary is re-trimmed in both —
/// the Rust identity loop re-runs `trim()` after every suffix strip
/// (`strip_chat_completions_suffix`) and the JS mirrors re-trim each
/// iteration (`rustTrimEndText`), same order: whitespace first, then the
/// exposed slashes; only the Ollama gates fold the tab away before
/// parsing — round-7 wording, re-scoped once both layers re-trimmed the
/// boundary). A backslash authority
/// (`https:\api.deepseek.com`, `http:\localhost:11434`) is parsed by the url
/// crate as host+port (WHATWG special-authority-slashes state — see
/// `is_ollama_endpoint`'s doc) while both key layers keep the raw spelling,
/// so a `\`-spelled record keeps a distinct key from its `/`-spelled twin
/// while riding the same physical endpoint (a persistent duplicate row /
/// provider-split, in both layers consistently). Reachable via hand-edit/CLI
/// only. The Ollama alias arm is scoped to PATHLESS equality:
/// `is_ollama_endpoint` ignores the path entirely, but this key keeps it —
/// a tagless record at `http://127.0.0.1:11434/v1` and its tagged `:latest`
/// twin at `http://127.0.0.1:11434` adopt the SAME served model (the alias
/// arm fires on both) yet persist as two rows. Port scope and malformed
/// authorities are disclosed at the gate; a URL-parser-side key would close
/// the port/dot-segment/malformed families but NOT this path-blindness (it
/// needs path folding or a probe-shaped key — registered in #992 alongside).
/// The JS `isOllamaEndpoint` gate requires a literal `://` followed by
/// authority text, so `http:localhost:11434`, `http:/…`, `http:\…`,
/// trailing-`\`, extra-slash (`http:///…`) and C0-control forms answer false
/// in JS while the url crate (WHATWG special-authority-slashes state) parses
/// them with port 11434 — the `O:` channel is under-booked and the backend
/// refuses instead of the form; conversely malformed-host/authority cells
/// (`a:b:11434`, forbidden host code points, `%40`, IPv6 zones, `host%20`,
/// userinfo spaces) are over-blocked in JS. Closing any of these means
/// reimplementing WHATWG authority parsing in JS; the honest state is the
/// disclosure. (`is_ollama_endpoint` is the port-only predicate: it matches
/// any scheme carrying an explicit `:11434`, including `ftp://api.deepseek.com:11434`;
/// `is_official_deepseek_base_url` itself only matches the foundation's
/// three canonical spellings — see its doc.)
/// Closing the family needs a URL-parser-side
/// key — a deliberate change tracked in #992, not a fixwave smuggle.
///
/// The fold decision probes the form `effective_route`'s predicates actually
/// see — the persistence-normalized stored `base_url` (suffix stripped,
/// explicit default port KEPT), not the port-stripped canonical key. Probing
/// the key merged spellings the route predicates did not treat as one
/// endpoint (REVIEW fixwave REQUIRED). The deepseek predicate mirrors the
/// foundation's normalization (round-11 finding 5): no whitespace trim, no
/// `:443` strip, no suffix fixpoint — so `:443` and path-composed
/// spellings are OUTSIDE the official family in both layers now, and the
/// route for them falls to the preset arm. Residuals disclosed at
/// [`deepseek_official_surface`]: the raw key still omits the default
/// port (JS parity), so a bare `:443` spelling folds onto the origin KEY
/// while `:443/v1` keeps a path-bearing key; the former option-B
/// `:443`-folding rationale is rescinded with the alignment (the
/// foundation never treated those spellings as official — the reopened
/// duplicate-row cells are tracked in #992). Post-alignment boundaries
/// (pinned in the prefs tests): the deepseek NON-BETA official spellings
/// (origin, `/v1`, trailing-slash and case variants) fold to the canonical
/// origin; `/beta` (case/trailing-slash variants included) folds to its
/// own canonical key and never merges with the origin; `:443`, `/beta/v1`,
/// `/v1/beta` and `:443/beta/v1` keep path-bearing keys (a bare `:443` and
/// `:443/beta` still fold through the raw key's default-port omission —
/// onto the origin and beta keys respectively); the OpenAI host folds
/// origin/`:443`/`/v1` (case variants included) and keeps `/beta` and
/// non-default ports (`:8443`) distinct.
///
/// The moonshot platform hosts join the fold (round-10, 982 P2-3): the
/// bare official hosts (`https://api.moonshot.ai` /
/// `https://api.moonshot.cn` — whitespace-edge, trailing-slash and
/// ASCII-case variants) and their `/v1` spellings fold to ONE key
/// (`…/v1`) because the transport appends `/v1` to a version-less base
/// (foundation `tui/client.rs` + `app-server/chat_completions.rs`) — the
/// same bare≡`/v1` family the K3.1 gate's `is_bare_https_authority`
/// arms pin, so one wire cannot persist as two rows. The comparison is
/// the gate's fail-closed bare helper: an explicit port (`:443` — only
/// the raw key's default-port omission still folds it onto the bare-host
/// KEY, the residual class shared with every official host above), any
/// other path, and an HTTP downgrade keep their key.
pub(crate) fn canonical_url_key(value: &str) -> String {
    let route_probe = strip_chat_completions_suffix(value);
    if is_official_openai_base_url(&route_probe) {
        return "https://api.openai.com".to_string();
    }
    if is_official_deepseek_beta_base_url(&route_probe) {
        // The beta surface is official but NOT the origin's wire: the
        // foundation routes `beta/chat/completions` and keeps
        // `function.strict` there, so it keeps its own identity key
        // (round-11 finding 5 — folding it onto the origin merged two
        // distinct API surfaces into one selectable row).
        return "https://api.deepseek.com/beta".to_string();
    }
    if is_official_deepseek_base_url(&route_probe) {
        return "https://api.deepseek.com".to_string();
    }
    // The official moonshot platform hosts are the same first-party wire in
    // their bare-host and `/v1` spellings: the transport appends `/v1` to a
    // version-less base (foundation tui/client.rs +
    // app-server/chat_completions.rs) and the K3.1 gate's bare arms
    // (`is_bare_https_authority_base_url`, prefs/mod.rs) already treat the
    // pair as one official family — the identity key must fold the same
    // pair or a bare-host record and its `/v1` twin persist as two rows
    // riding one runtime route. Fail-closed like the gate: an explicit
    // port (`:443` — only the raw key's default-port omission applies),
    // any other path, and an HTTP downgrade keep their key.
    if is_bare_https_authority_base_url(&route_probe, "api.moonshot.ai") {
        return "https://api.moonshot.ai/v1".to_string();
    }
    if is_bare_https_authority_base_url(&route_probe, "api.moonshot.cn") {
        return "https://api.moonshot.cn/v1".to_string();
    }
    // MiniMax official hosts have the same bare-host ≡ /v1 wire the
    // foundation's `is_exact_minimax_chat_route` treats as one first-party
    // route (client appends /v1 to a version-less base). Fold the identity
    // the same way; explicit ports/other paths/HTTP stay fail-closed.
    if is_bare_https_authority_base_url(&route_probe, "api.minimax.io") {
        return "https://api.minimax.io/v1".to_string();
    }
    if is_bare_https_authority_base_url(&route_probe, "api.minimaxi.com") {
        return "https://api.minimaxi.com/v1".to_string();
    }
    canonical_url_key_raw(&route_probe)
}

fn strip_default_port<'a>(host_port: &'a str, scheme: &str) -> &'a str {
    let default_port = match scheme {
        "http" => "80",
        "https" => "443",
        _ => return host_port,
    };
    let host_len = if host_port.starts_with('[') {
        let Some(bracket) = host_port.find(']') else {
            return host_port;
        };
        bracket + 1
    } else {
        if host_port.matches(':').count() != 1 {
            return host_port;
        }
        host_port.rfind(':').unwrap_or(host_port.len())
    };
    if host_port[host_len..].strip_prefix(':') == Some(default_port) {
        &host_port[..host_len]
    } else {
        host_port
    }
}

/// Official-OpenAI endpoint check for the identity's route dimension
/// (round-16, zhuowp P2). The remap must not silently switch a hand-edited
/// `preset = "openai"` (or vendor-stamped) record pointed at an aggregator
/// or private host: those keep the Chat wire today, and a
/// strictly-Responses-only feature set is exactly what the
/// `openai_responses` preset group is the explicit opt-in for. Moved here
/// from bridge.rs (2026-12-06) so `SavedModel::effective_route` and the
/// engine's `uses_responses_wire` share one definition — features→platform
/// 依赖方向允许 prefs 定义、bridge 消费。
pub(crate) fn is_official_openai_base_url(base_url: &str) -> bool {
    // Lowercase before stripping the `/v1` suffix: the strip is
    // case-sensitive, so `https://api.openai.com/V1` (an odd-but-legitimate
    // spelling of the official host) must normalize to the official form
    // rather than silently keep the Chat wire for a GPT id.
    let lowered = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    let normalized = lowered.trim_end_matches("/v1");
    // REVIEW round-2 (option B): fold the explicit default port where the
    // transport already does — `https://api.openai.com:443` IS
    // `https://api.openai.com` on the wire. The route OUTCOME must not
    // depend on a redundant port spelling, because the identity key follows
    // the route outcome: without this strip the key cannot match dispatch
    // in every cell (a `:443` spelling of a GPT entry kept a distinct
    // identity while riding the same wire, and an `openai_compatible` one
    // could not be saved next to an official-preset origin record even
    // though dispatch genuinely differs between the two record classes).
    // A non-default port (`:8443`) is a different service and stays
    // distinct; the strip only fires on an exact trailing `:443`, so a host
    // whose userinfo happens to end in 443 or a port like `:4431` never
    // matches by accident.
    let normalized = normalized.strip_suffix(":443").unwrap_or(normalized);
    matches!(normalized, "https://api.openai.com")
}

/// Official-DeepSeek endpoint check — the provider-selection FIRST arm
/// (`bridge::provider` returns `deepseek` before any vendor metadata is
/// read, and the Responses remap stays suppressed there). Moved here from
/// bridge.rs (2026-12-09) so the identity fold
/// (`SavedModel::effective_route`) and the dispatch share one definition,
/// the same single-source pattern as [`is_official_openai_base_url`] —
/// otherwise an `openai_compatible` record carrying a retained
/// `vendor = claude` stamp and a Deepseek-preset record for the same
/// official base fold to DIFFERENT identities while the dispatch sends
/// both down the same DeepSeek Chat wire (two selectable rows for one
/// runtime route).
pub(crate) fn is_official_deepseek_base_url(base_url: &str) -> bool {
    deepseek_official_surface(base_url).is_some()
}

/// The `/beta` half of the official DeepSeek family — the surface the
/// foundation treats as a DISTINCT wire (`beta/chat/completions` with
/// `function.strict` kept, `DEEPSEEK_CANONICAL_BETA_URLS`), so identity
/// must never fold it onto the non-beta origin.
pub(crate) fn is_official_deepseek_beta_base_url(base_url: &str) -> bool {
    deepseek_official_surface(base_url) == Some(DeepseekSurface::Beta)
}

/// The official DeepSeek surface a base URL belongs to — consumes the
/// foundation's canonical tables DIRECTLY (`CodeWhale/crates/config`):
/// `deepseek_base_url_is_canonical_beta` reads
/// `DEEPSEEK_CANONICAL_BETA_URLS` and
/// `deepseek_base_url_is_canonical_non_beta` reads
/// `DEEPSEEK_CANONICAL_NON_BETA_URLS`, the same tables
/// `provider_base_url_is_official`'s Deepseek arm and the TUI's strict-host
/// gate consume, so a foundation list edit reaches app dispatch and
/// identity automatically and the halves cannot drift from officialness by
/// hand-listing URLs. Round-11 finding 5: the former app predicate folded
/// `/beta` onto the origin and accepted `:443`/interior-double-slash
/// fixpoint spellings the foundation rejects, so app dispatch and identity
/// disagreed with foundation routing/strict-tool classification.
///
/// Normalization is EXACTLY the foundation helpers': trailing `/` trimmed,
/// ASCII case folded — no whitespace trim, no explicit-default-port strip,
/// no suffix fixpoint — and membership is exactly three spellings in total
/// (the non-beta half holds two, the beta half one):
///
/// - non-beta: `https://api.deepseek.com`, `https://api.deepseek.com/v1`
/// - beta: `https://api.deepseek.com/beta`
///
/// Everything else — `:443` spellings, `/beta/v1`, `/v1/beta`, padded
/// URLs, query/fragment tails, other paths — is outside the official
/// family, like the foundation. The one residual the KEY layer still folds
/// (disclosed, JS-parity): `canonical_url_key_raw` omits the default port,
/// so a bare `:443` spelling keeps the origin's identity KEY even though
/// this predicate answers false (its route falls to the preset arm, which
/// for a Deepseek preset is the same Chat route).
///
/// Host-list history: `api.deepseeki.com` used to be in this list; removed
/// on 2026-09-11 — the official documentation never listed the domain, and
/// the community reported it as a non-resolvable unofficial domain
/// (deepseek-ai/awesome-deepseek-agent#311), so it must not trigger the
/// official DeepSeek provider/model-name rewriting.
fn deepseek_official_surface(base_url: &str) -> Option<DeepseekSurface> {
    if codewhale_config::deepseek_base_url_is_canonical_beta(base_url) {
        Some(DeepseekSurface::Beta)
    } else if codewhale_config::deepseek_base_url_is_canonical_non_beta(base_url) {
        Some(DeepseekSurface::NonBeta)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeepseekSurface {
    NonBeta,
    Beta,
}

/// Maps a recognized explicit mode to the wire selected by the engine.
/// `openai_responses` selects Responses. Chat and Messages declarations only
/// suppress Responses; the final provider is still resolved vendor-before-
/// preset, so `anthropic` and `anthropic_messages` select Messages only when
/// the provider actually is Anthropic. Unknown metadata returns `None`, and
/// the caller uses the same derived route as the engine's compatibility path.
/// Frontend mirror: `effectiveRouteKey` in endpoint-model-picker-logic.js.
pub(crate) fn canonical_route_key(
    mode: &str,
    preset: ModelPreset,
    vendor: Option<&str>,
) -> Option<String> {
    match mode {
        "openai_responses" => Some("openai_responses".to_string()),
        "chat" | "full_chat_completions" | "anthropic" | "anthropic_messages" => {
            Some(vendor_first_route_key(preset, vendor))
        }
        _ => None,
    }
}

/// Preset-owned route of the dispatch's final fallback (the wire a record
/// rides when no recognized vendor claims it).
fn preset_route_key(preset: ModelPreset) -> String {
    if preset == ModelPreset::Anthropic {
        "anthropic_messages".to_string()
    } else {
        String::new()
    }
}

/// ONE definition of the vendor-before-preset tail of the route ladder,
/// shared by the explicit-mode arm ([`canonical_route_key`]) and the
/// implicit arm (SavedModel::effective_route): a recognized vendor claims
/// the wire (`anthropic` -> Messages, every other mapped vendor -> Chat), and
/// an empty/unrecognized vendor falls back to the preset's own route. Both
/// arms previously wrote this ladder out separately.
pub(super) fn vendor_first_route_key(preset: ModelPreset, vendor: Option<&str>) -> String {
    let lowered = vendor
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase());
    match lowered.as_deref().and_then(vendor_provider) {
        Some("anthropic") => "anthropic_messages".to_string(),
        Some(_) => String::new(),
        None => preset_route_key(preset),
    }
}

/// Single source of the vendor→provider table the engine dispatch resolves
/// BEFORE the preset match (`bridge.rs Bridge::provider`). `None` = the
/// vendor is not recognized and the dispatch continues to the preset — the
/// identity fold (`canonical_route_key`) must treat it the same way. The
/// siliconflow CN fork is resolved by the caller (it needs the base URL);
/// both spellings ride the Chat wire either way.
/// Mechanical cross-language pin: endpoint_model_picker.test.mjs extracts
/// the match-arm spellings below and compares them with the JS map.
pub(crate) fn vendor_provider(vendor_lowered: &str) -> Option<&'static str> {
    match vendor_lowered {
        "deepseek" => Some("deepseek"),
        "kimi" | "moonshot" => Some("moonshot"),
        "glm" | "zai" | "zhipu" => Some("zai"),
        "minimax" => Some("minimax"),
        // Aggregators have dedicated foundation routes
        // (reasoning_content replay, thinking toggle at off, and
        // OpenRouter's effort passthrough); routing by the saved
        // vendor keeps those semantics instead of degrading to the
        // generic openai wire (catalog groups added 2026-09-28).
        "openrouter" => Some("openrouter"),
        "siliconflow" => Some("siliconflow"),
        "mimo" | "xiaomi" | "xiaomi-mimo" => Some("xiaomi-mimo"),
        "doubao" | "volcengine" => Some("volcengine"),
        // Anthropic uses the foundation's built-in anthropic provider
        // (native Messages protocol, x-api-key auth) and must not fall
        // into the OpenAI Chat Completions route.
        "anthropic" | "claude" => Some("anthropic"),
        "xai" | "grok" => Some("xai"),
        // DashScope, Tencent Coding Plan, and Gemini have no
        // corresponding built-in provider yet; keep the OpenAI Chat
        // Completions wire route (Gemini officially offers an
        // OpenAI-compatible endpoint), with the explicit
        // reasoning_stream_style below preserving the separate
        // thinking field.
        "qwen" | "tencent" | "openai" | "gemini" | "google" => Some("openai"),
        _ => None,
    }
}

/// GPT-model predicate for "the Responses API supports function calling"
/// under OpenAI's official wording (whether the OpenAI preset switches to
/// the Responses wire for a model id).
///
/// Scope = Pinvou catalog ∩ official OpenAI Responses support (verified
/// 2026-09-29 against the per-model pages,
/// developers.openai.com/api/docs/models/*: every model's endpoint table
/// lists `v1/responses` Supported with supported features including
/// function_calling):
/// - gpt-6 family (sol/luna/astra and later gpt-6* names): astra's tool
///   calling is Responses-only, and sol/luna support function calling on the
///   Chat protocol only at effort=none;
/// - gpt-5.6 family (sol/terra/luna and date snapshots), gpt-5.5 family
///   (incl. -pro and date snapshots, matching the base
///   `is_openai_gpt_55_api_model` snapshot rule), and gpt-5.4-mini.
/// Hand-typed ids outside the catalog (possibly Chat-only legacy models) do
/// not match and keep the Chat wire; endpoints that must force Responses
/// should use the dedicated `openai_responses` preset.
/// Frontend mirrors: model-catalog.js `isOpenaiResponsesWireModel` (the
/// tier UI depends on it) and endpoint-model-picker-logic.js
/// `isOpenaiResponsesWireModelId` (the identity fold depends on it;
/// endpoint_model_picker.test.mjs pins the prefix sets equal mechanically).
/// Moved here from bridge.rs (2026-12-06) alongside
/// [`is_official_openai_base_url`] — one definition shared by
/// `SavedModel::effective_route` and the engine's `uses_responses_wire`.
pub(crate) fn openai_responses_wire_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("gpt-6")
        || lower.starts_with("gpt-5.6")
        || lower.starts_with("gpt-5.5")
        || lower.starts_with("gpt-5.4-mini")
}

pub(super) fn migrated_minimax_base_url(value: &str) -> Option<String> {
    const LEGACY_ORIGIN: &str = "https://api.minimax.chat";
    const CURRENT_ORIGIN: &str = "https://api.minimaxi.com";

    let trimmed = value.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if lower == LEGACY_ORIGIN {
        return Some(CURRENT_ORIGIN.to_string());
    }
    lower.strip_prefix(LEGACY_ORIGIN).and_then(|suffix| {
        suffix
            .starts_with('/')
            .then(|| format!("{CURRENT_ORIGIN}{}", &trimmed[LEGACY_ORIGIN.len()..]))
    })
}

/// Identifies known Coding Plan/Token Plan endpoints as (vendor, canonical
/// base_url). The two Tencent Cloud subscription tiers (re-checked against
/// the official docs 2026-11-03; previously 2026-08):
/// - Coding Plan /coding/v3: overview 1823/130092 (updated 2026-10-15),
///   OpenAI-compatible on api.lkeap.cloud.tencent.com; the same page also
///   offers an Anthropic-compatible /coding/anthropic endpoint (not used by
///   this repo);
/// - Token Plan /plan/v3: docs 1823/130119 + 130060 (both updated
///   2026-10-22) — the platform migrated off the lkeap domain per announce
///   101147 and now documents only https://tokenhub.tencentmaas.com/plan/v3
///   (plus Anthropic /plan/anthropic and Responses /plan/v3/responses
///   surfaces, unused by this repo). The tokenhub host is the canonical
///   identity for new saves; the legacy lkeap URL keeps its own arm so
///   stored configs classify unchanged on reload (whether the old host
///   still serves is unannounced). A different subscription from Coding
///   Plan with a different model lineup.
/// Both tiers go through the generic OpenAI route: identify only backfills
/// vendor/coding_plan metadata and does not take part in wire routing;
/// dropping either arm makes stored configs lose separate reasoning-field
/// parsing.
/// The Volcengine Ark Coding Plan (coding-plan-personal-get-started,
/// re-checked 2026-11-03) and the Alibaba Model Studio Coding Plan
/// (help.aliyun.com/zh/model-studio/coding-plan) are modeled the
/// same way; both have dedicated /api/coding hosts distinct from their
/// pay-as-you-go endpoints. The China Alibaba host is canonical; the intl
/// host (coding-intl) and the overseas Kimi host (api.kimi.ai) are separate
/// subscriptions and are identified as their own canonical URLs — never
/// rewritten to the China hosts, so saved configs keep coding_plan
/// classification on reload instead of being re-derived to
/// official_api/custom.
pub(super) fn identify_coding_plan_endpoint(
    base_url: &str,
) -> Option<(&'static str, &'static str)> {
    let base = strip_chat_completions_suffix(base_url);
    let normalized = base.to_ascii_lowercase();
    match normalized.as_str() {
        "https://open.bigmodel.cn/api/coding/paas/v4" => {
            Some(("glm", "https://open.bigmodel.cn/api/coding/paas/v4"))
        }
        "https://api.z.ai/api/coding/paas/v4" => {
            Some(("glm", "https://api.z.ai/api/coding/paas/v4"))
        }
        "https://api.kimi.com/coding/v1" => Some(("kimi", "https://api.kimi.com/coding/v1")),
        "https://api.lkeap.cloud.tencent.com/coding/v3" => {
            Some(("tencent", "https://api.lkeap.cloud.tencent.com/coding/v3"))
        }
        // Token Plan canonical host since the 2026-10 platform migration
        // (announce 101147); see the doc comment above for the legacy arm.
        "https://tokenhub.tencentmaas.com/plan/v3" => {
            Some(("tencent", "https://tokenhub.tencentmaas.com/plan/v3"))
        }
        // Legacy Token Plan host (kept for stored configs saved before the
        // migration; the frontend registers it as an endpoint alias).
        "https://api.lkeap.cloud.tencent.com/plan/v3" => {
            Some(("tencent", "https://api.lkeap.cloud.tencent.com/plan/v3"))
        }
        "https://ark.cn-beijing.volces.com/api/coding/v3" => {
            Some(("doubao", "https://ark.cn-beijing.volces.com/api/coding/v3"))
        }
        "https://coding.dashscope.aliyuncs.com/v1" => {
            Some(("qwen", "https://coding.dashscope.aliyuncs.com/v1"))
        }
        // Separate-subscription hosts registered as frontend endpointAliases:
        // identity-canonical, so the kind survives normalize_provider_metadata
        // on reload.
        "https://api.kimi.ai/coding/v1" => Some(("kimi", "https://api.kimi.ai/coding/v1")),
        "https://coding-intl.dashscope.aliyuncs.com/v1" => {
            Some(("qwen", "https://coding-intl.dashscope.aliyuncs.com/v1"))
        }
        _ => None,
    }
}

impl Default for ModelPreset {
    /// 平台感知默认预设:macOS/Windows 无本地 vLLM 支持(相关后端命令已 cfg 掉),
    /// 默认到 DeepSeek 远程 API,否则新用户首启即落在 127.0.0.1:8000 永远连不上。
    /// Linux 保持 LocalVllm(麒麟环境默认有本地大模型)。
    fn default() -> Self {
        #[cfg(target_os = "linux")]
        {
            ModelPreset::LocalVllm
        }
        #[cfg(not(target_os = "linux"))]
        {
            ModelPreset::Deepseek
        }
    }
}
impl ModelPreset {
    /// 与前端 preset key、settings.json 序列化值一致的稳定串(snake_case)。
    pub fn as_str(&self) -> &'static str {
        match self {
            ModelPreset::LocalVllm => "local_vllm",
            ModelPreset::Deepseek => "deepseek",
            ModelPreset::Kimi => "kimi",
            ModelPreset::OpenaiCompatible => "openai_compatible",
            ModelPreset::Qwen => "qwen",
            ModelPreset::Doubao => "doubao",
            ModelPreset::Minimax => "minimax",
            ModelPreset::Glm => "glm",
            ModelPreset::Mimo => "mimo",
            ModelPreset::Openai => "openai",
            ModelPreset::OpenaiResponses => "openai_responses",
            ModelPreset::Anthropic => "anthropic",
            ModelPreset::Gemini => "gemini",
            ModelPreset::Xai => "xai",
        }
    }
    /// 各预设默认 base_url(bridge `default_base_url_for_preset` 委托到这里;迁移/添加模型模板兜底)。
    /// LocalVllm 用 127.0.0.1 让 .deb 装到任何机器都默认连本机 vLLM(全量包 install.sh
    /// 起 systemd 容器 --network host 绑 0.0.0.0:8000);vLLM 与应用同机,
    /// 用 loopback 免疫 DHCP 换 IP,别再写具体内网 IP。
    pub fn default_base_url(&self) -> &'static str {
        match self {
            ModelPreset::LocalVllm => "http://127.0.0.1:8000/v1",
            ModelPreset::Deepseek => "https://api.deepseek.com",
            ModelPreset::Kimi => "https://api.moonshot.cn/v1",
            ModelPreset::OpenaiCompatible => "https://api.openai.com/v1",
            ModelPreset::Qwen => "https://dashscope.aliyuncs.com/compatible-mode/v1",
            ModelPreset::Doubao => "https://ark.cn-beijing.volces.com/api/v3",
            ModelPreset::Minimax => "https://api.minimaxi.com/v1",
            ModelPreset::Glm => "https://open.bigmodel.cn/api/paas/v4",
            ModelPreset::Mimo => "https://api.xiaomimimo.com/v1",
            ModelPreset::Openai => "https://api.openai.com/v1",
            ModelPreset::OpenaiResponses => "https://api.openai.com/v1",
            ModelPreset::Anthropic => "https://api.anthropic.com/v1",
            ModelPreset::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
            ModelPreset::Xai => "https://api.x.ai/v1",
        }
    }
    /// 各预设默认模型名(bridge `default_model_for_preset` 委托到这里)。
    /// LocalVllm 的 `qwen36_35b_256k` 在 vLLM 里是 passthrough 字符串(不走 alias):
    /// 后缀 `_256k` 由 fork B1 (`context_window_for_model` 的 `_Nk` hint) 识别,
    /// 让底座为本地 Qwen 派生 256K 窗口 → context_input_budget / capacity ratio /
    /// compaction 派生路径全部能算对。若改名为无后缀,底座立刻退化到 `None`,
    /// preflight + emergency recovery 默认不生效。回归测试
    /// `bridge::tests::default_model_window_recognized` 锁住这个不变量。
    /// ⚠️ ops 同步要求:vLLM 启动也要带 `--served-model-name qwen36_35b_256k`,
    /// 否则 OpenAI-compat API 报 `model_not_found`。
    ///
    /// Checked against the official docs on 2026-10-13 (previous full check
    /// 2026-09-28; the 2026-11-03 catalog refresh re-verified every value
    /// and kept them all — including kimi, which deliberately stays
    /// kimi-k3: the K3.1 rows carry no tier control, so the historical
    /// ladder/400 blocker no longer applies and the default flip was a
    /// deliberate product decision deferred to a re-verified change; the
    /// base has since flipped its Moonshot default and aliases to kimi-k3
    /// (CodeWhale #188, 2026-12-15 pin), matching this preset row; synced
    /// in the same batch as the frontend model-catalog.js
    /// MODEL_PRESET_DEFS). This table is the only hand-written Rust-side
    /// mirror, locked by `default_model_matches_vendor_docs_2026_10_13`.
    pub fn default_model(&self) -> &'static str {
        match self {
            ModelPreset::LocalVllm => "qwen36_35b_256k",
            // V4.1-Flash is still the mainline; the 09-10 v4-pro phase-out
            // news was superseded the same day by the changelog decision to
            // keep serving v4-pro with unchanged billing (re-verified
            // 2026-09-28).
            ModelPreset::Deepseek => "deepseek-flash",
            ModelPreset::Kimi => "kimi-k3",
            ModelPreset::OpenaiCompatible => "gpt-5.6-terra",
            ModelPreset::Qwen => "qwen3.8-max",
            ModelPreset::Doubao => "doubao-seed-evolving",
            ModelPreset::Minimax => "MiniMax-M3",
            // API enum default shared by both Zhipu endpoints.
            ModelPreset::Glm => "glm-5.3",
            // The V2.6 series (2026-09-22) replaces the default: from
            // 2026-10-14 18:00 (UTC+8) v2.5 requests auto-route to their
            // v2.6 successors (v2.5-pro → v2.6-pro, v2.5 → v2.6-flash), and
            // the old ids hard-fail from 2026-10-21 10:00 (UTC+8)
            // (mimo.mi.com deprecation page, re-checked 2026-10-13).
            ModelPreset::Mimo => "mimo-v2.6-pro",
            // gpt-6.1-sol is the default (model data 2026-09-29, announced
            // in OpenAI's "Introducing GPT-6.1 Sol" DevDay post the same
            // day): the whole
            // preset still rides the OpenAI Responses wire (see bridge
            // `engine_route_provider`), and the id keeps the existing
            // `gpt-6` prefix of `openai_responses_wire_model`. Per the Azure
            // Foundry capability table (learn.microsoft.com Azure OpenAI
            // models page, ms.date 2026-09-21 / updated 2026-10-29 — the
            // round-8 drift fix reached the other mirrors but missed this
            // one; corrected round-9) it serves 1,050,000 context /
            // 128,000 max output with function calling on the Responses API
            // only, and OpenAI's latest-model reference ranks it
            // "Near-Astra performance for complex work at a lower cost" — the
            // balanced-flagship slot moves up from gpt-6-sol. Before
            // changing the default again, confirm the new id
            // supports function calling on the Responses wire and is
            // recognized by the core::model_context resolution chain (see the
            // monitor `preset_default_models_resolve_engine_context_window`
            // test).
            ModelPreset::Openai => "gpt-6.1-sol",
            // Migration fallback for custom Responses endpoints: prefills the
            // official default like the frontend template (the protocol
            // matches the official endpoint, so prefilling the official
            // flagship works out of the box, and users aiming at an
            // aggregator change the model together with the base_url anyway).
            ModelPreset::OpenaiResponses => "gpt-6.1-sol",
            // claude-opus-5-5 (2026-09-22) per the official models overview
            // "start with Claude Opus 5.5 for most workloads".
            ModelPreset::Anthropic => "claude-opus-5-5",
            // Released 2026-09-02.
            ModelPreset::Gemini => "gemini-3.8-flash",
            // xAI's official coding/agent recommended slot since September
            // 2026 ("For everything else, including code, use Grok 4.7");
            // grok-4.6 demotes to previous generation.
            ModelPreset::Xai => "grok-4.7",
        }
    }
}

impl ModelPreset {
    /// 底座 catalog 与 pinvou 补充表（core::model_context）都无法识别模型时的
    /// 供应商预设上下文窗口兜底（自 monitor `infer_context_window` 归位）。
    pub fn context_window_fallback(self, model: Option<&str>) -> Option<u32> {
        match self {
            ModelPreset::LocalVllm => Some(262_144),
            ModelPreset::Deepseek => Some(131_072),
            ModelPreset::Kimi => Some(262_144),
            ModelPreset::OpenaiCompatible => Some(131_072),
            ModelPreset::Qwen => Some(131_072),
            ModelPreset::Doubao => Some(262_144),
            ModelPreset::Minimax => Some(204_800),
            ModelPreset::Glm => Some(131_072),
            ModelPreset::Mimo => Some(1_000_000),
            // OpenAI 官方口径：gpt-5.4-mini / gpt-5.3-codex 为 400K，其余现役旗舰 1.05M。
            ModelPreset::Openai => match model.map(str::to_ascii_lowercase) {
                Some(m) if m.contains("gpt-5.4-mini") || m.contains("gpt-5.3-codex") => {
                    Some(400_000)
                }
                _ => Some(1_050_000),
            },
            // Custom Responses endpoints: the endpoint identity is unknown,
            // so take the same conservative 131072 as OpenaiCompatible
            // (known models on official endpoints resolve earlier via the
            // base catalog / core::model_context; this fallback only catches
            // what they miss).
            ModelPreset::OpenaiResponses => Some(131_072),
            // Anthropic 官方口径：4.x 代 haiku 200K，opus/sonnet/fable 1M
            // （5.5 代全系——含 claude-haiku-5-5——官方 1M，由 model_context 的
            // PINVOU_OVERRIDES 先行钉住；此处兜底只承接底座不认识的旧命名）。
            ModelPreset::Anthropic => match model.map(str::to_ascii_lowercase) {
                Some(m) if m.contains("haiku") => Some(200_000),
                _ => Some(1_000_000),
            },
            // Gemini 全系标称 1M。
            ModelPreset::Gemini => Some(1_048_576),
            // xAI official figures (re-checked 2026-09-28): the grok-4.20
            // family is 1M (grok-4.20-0309-* is corrected first by the
            // core::model_context override table; this fallback only carries
            // other 4.20 spellings the base does not know), grok-4.3 is 1M,
            // grok-4.7 / grok-4.6 / grok-4.5 are 500K, grok-build-0.1 is
            // 256K (the base known table has a separate stale 512K row for
            // bare "grok-build"; the actual wire id grok-build-0.1 resolves
            // before this fallback via the core::model_context override at
            // the same 256K, so this arm only carries ids the resolution
            // chain misses).
            ModelPreset::Xai => match model.map(str::to_ascii_lowercase) {
                Some(m) if m.contains("grok-4.20") => Some(1_000_000),
                Some(m) if m.contains("grok-4.3") => Some(1_000_000),
                Some(m)
                    if m.contains("grok-4.7")
                        || m.contains("grok-4.6")
                        || m.contains("grok-4.5") =>
                {
                    Some(500_000)
                }
                Some(m) if m.contains("grok-build") => Some(256_000),
                _ => Some(256_000),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-11 finding 7: the suffix fold must stay linear (one lowercase
    /// snapshot, not a full re-lowercase per iteration) AND byte-identical
    /// to the per-iteration trim semantics — a stripped suffix can expose
    /// trailing whitespace of the original, and repeated suffixes fold to
    /// the same terminal form.
    #[test]
    fn strip_chat_completions_suffix_folds_repeated_suffixes_and_exposed_whitespace() {
        assert_eq!(
            strip_chat_completions_suffix("https://x/v1/chat/completions"),
            "https://x/v1"
        );
        assert_eq!(
            strip_chat_completions_suffix("https://x/v1/chat/completions/chat/completions"),
            "https://x/v1",
            "repeated suffixes fold to the same terminal form"
        );
        assert_eq!(
            strip_chat_completions_suffix("https://x/v1\n/chat/completions"),
            "https://x/v1",
            "a stripped suffix exposes the original's trailing whitespace and it is re-trimmed"
        );
        assert_eq!(
            strip_chat_completions_suffix("https://x/v1/chat/completions///"),
            "https://x/v1",
            "trailing slashes between suffix runs keep folding"
        );
        assert_eq!(
            strip_chat_completions_suffix("https://x/v1"),
            "https://x/v1"
        );
        assert_eq!(
            strip_chat_completions_suffix("/chat/completions"),
            "",
            "a bare suffix strips to the empty line (and cannot underflow)"
        );
    }

    /// Per-preset default model assertions: this table is mirrored by the
    /// frontend model-catalog.js / main.jsx, so any change on either side must
    /// explicitly pass through here, preventing another long-lived drift of
    /// the qwen default.
    #[test]
    fn default_model_matches_vendor_docs_2026_10_13() {
        let cases: &[(ModelPreset, &str)] = &[
            (ModelPreset::LocalVllm, "qwen36_35b_256k"),
            (ModelPreset::Deepseek, "deepseek-flash"),
            (ModelPreset::Kimi, "kimi-k3"),
            (ModelPreset::OpenaiCompatible, "gpt-5.6-terra"),
            (ModelPreset::Qwen, "qwen3.8-max"),
            (ModelPreset::Doubao, "doubao-seed-evolving"),
            (ModelPreset::Minimax, "MiniMax-M3"),
            (ModelPreset::Glm, "glm-5.3"),
            (ModelPreset::Mimo, "mimo-v2.6-pro"),
            (ModelPreset::Openai, "gpt-6.1-sol"),
            (ModelPreset::OpenaiResponses, "gpt-6.1-sol"),
            (ModelPreset::Anthropic, "claude-opus-5-5"),
            (ModelPreset::Gemini, "gemini-3.8-flash"),
            (ModelPreset::Xai, "grok-4.7"),
        ];
        for (preset, expected) in cases {
            assert_eq!(
                preset.default_model(),
                *expected,
                "{preset:?} default model drift"
            );
        }
    }

    /// Round-trip serialization against stored settings.json: every variant
    /// must serialize to the exact `as_str()` spelling and parse back
    /// unchanged. rename_all=snake_case is an implicit contract — one
    /// misspelled letter and tiers written by older versions would be
    /// silently dropped at load.
    #[test]
    fn model_preset_serialization_round_trips_through_settings_json() {
        for preset in [
            ModelPreset::LocalVllm,
            ModelPreset::Deepseek,
            ModelPreset::Kimi,
            ModelPreset::OpenaiCompatible,
            ModelPreset::Qwen,
            ModelPreset::Doubao,
            ModelPreset::Minimax,
            ModelPreset::Glm,
            ModelPreset::Mimo,
            ModelPreset::Openai,
            ModelPreset::OpenaiResponses,
            ModelPreset::Anthropic,
            ModelPreset::Gemini,
            ModelPreset::Xai,
        ] {
            let serialized = serde_json::to_string(&preset).unwrap();
            assert_eq!(serialized, format!("\"{}\"", preset.as_str()));
            let parsed: ModelPreset = serde_json::from_str(&serialized).unwrap();
            assert_eq!(parsed, preset);
        }
        // The JS-side cross-checks parse as_str() tables for defaults; this
        // pins the serde spelling itself for the variant this PR introduces.
        let openai_responses_json =
            r#"{"preset":"openai_responses","model":"my-aggregator-model"}"#;
        #[derive(serde::Deserialize)]
        struct SavedPresetProbe {
            preset: ModelPreset,
        }
        let probe: SavedPresetProbe = serde_json::from_str(openai_responses_json).unwrap();
        assert_eq!(probe.preset, ModelPreset::OpenaiResponses);
    }

    /// 预设上下文窗口兜底：各厂商官方口径与未知型号的缺省值。
    #[test]
    fn context_window_fallback_matches_vendor_defaults() {
        let cases: &[(ModelPreset, Option<&str>, u32)] = &[
            // OpenAI 预设兜底：gpt-5.4-mini / gpt-5.3-codex 400K，其余 1.05M
            (ModelPreset::Openai, Some("gpt-5.4-mini"), 400_000),
            (ModelPreset::Openai, Some("gpt-5.3-codex"), 400_000),
            (ModelPreset::Openai, Some("gpt-5.6-sol"), 1_050_000),
            (ModelPreset::Openai, None, 1_050_000),
            // Custom Responses endpoints take the same 131072 fallback as
            // OpenaiCompatible (sample id deliberately uncatalogued)
            (ModelPreset::OpenaiResponses, Some("gpt-6.2"), 131_072),
            (ModelPreset::OpenaiResponses, None, 131_072),
            // Anthropic：haiku 200K；底座不认识的非 claude 命名模型兜底 1M
            (
                ModelPreset::Anthropic,
                Some("anthropic-future-model"),
                1_000_000,
            ),
            (ModelPreset::Anthropic, None, 1_000_000),
            // Gemini 全系标称 1M
            (ModelPreset::Gemini, Some("gemini-3.6-flash"), 1_048_576),
            // xAI preset fallback: grok-4.20 family 1M, grok-4.3 1M,
            // grok-4.7 / grok-4.5 / grok-4.6 500K, grok-build 256K
            (
                ModelPreset::Xai,
                Some("grok-4.20-0309-reasoning"),
                1_000_000,
            ),
            (ModelPreset::Xai, Some("grok-4.3"), 1_000_000),
            (ModelPreset::Xai, Some("grok-4.7"), 500_000),
            (ModelPreset::Xai, Some("grok-4.5"), 500_000),
            (ModelPreset::Xai, Some("grok-4.6"), 500_000),
            (ModelPreset::Xai, Some("grok-build-0.1"), 256_000),
            (ModelPreset::Xai, Some("grok-future-x"), 256_000),
            (ModelPreset::Xai, None, 256_000),
            // 其余预设的固定兜底
            (ModelPreset::Deepseek, Some("my-custom-finetune"), 131_072),
            (ModelPreset::Minimax, Some("minimax-future-x"), 204_800),
            (ModelPreset::Mimo, Some("mimo-future-x"), 1_000_000),
            (ModelPreset::Kimi, None, 262_144),
        ];
        for (preset, model, expected) in cases {
            assert_eq!(
                preset.context_window_fallback(*model),
                Some(*expected),
                "{preset:?}/{model:?} 上下文窗口兜底错误"
            );
        }
    }

    /// Coding-plan endpoint identification regression: every catalog endpoint
    /// (including both Tencent tiers) must resolve to (vendor, canonical
    /// base_url); off-catalog compatible endpoints must return None. Losing an
    /// identification makes stored configs lose coding_plan metadata and
    /// separate reasoning-field parsing in normalize_provider_metadata
    /// (see the PR #155 review).
    #[test]
    fn identify_coding_plan_endpoint_matches_catalog() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "https://open.bigmodel.cn/api/coding/paas/v4",
                "glm",
                "https://open.bigmodel.cn/api/coding/paas/v4",
            ),
            (
                "https://api.z.ai/api/coding/paas/v4",
                "glm",
                "https://api.z.ai/api/coding/paas/v4",
            ),
            (
                "https://api.kimi.com/coding/v1",
                "kimi",
                "https://api.kimi.com/coding/v1",
            ),
            (
                "https://api.lkeap.cloud.tencent.com/coding/v3",
                "tencent",
                "https://api.lkeap.cloud.tencent.com/coding/v3",
            ),
            (
                "https://api.lkeap.cloud.tencent.com/plan/v3",
                "tencent",
                "https://api.lkeap.cloud.tencent.com/plan/v3",
            ),
            // Token Plan canonical host since the 2026-10 platform migration
            // (announce 101147): identified as its own canonical URL so new
            // saves persist the tokenhub identity while legacy lkeap configs
            // keep classifying through the arm above.
            (
                "https://tokenhub.tencentmaas.com/plan/v3",
                "tencent",
                "https://tokenhub.tencentmaas.com/plan/v3",
            ),
            (
                "https://ark.cn-beijing.volces.com/api/coding/v3",
                "doubao",
                "https://ark.cn-beijing.volces.com/api/coding/v3",
            ),
            (
                "https://coding.dashscope.aliyuncs.com/v1",
                "qwen",
                "https://coding.dashscope.aliyuncs.com/v1",
            ),
        ];
        for (input, expected_vendor, expected_base) in cases {
            let (vendor, base) = identify_coding_plan_endpoint(input)
                .unwrap_or_else(|| panic!("{input} must be identified as a coding-plan endpoint"));
            assert_eq!(vendor, *expected_vendor, "{input}");
            assert_eq!(base, *expected_base, "{input}");
        }
        assert_eq!(
            identify_coding_plan_endpoint("https://api.deepseek.com"),
            None
        );
        // The intl Alibaba / overseas Kimi coding hosts are separate
        // subscriptions: identified as their own canonical URLs (kind kept
        // on reload) and never rewritten to the China endpoints.
        assert_eq!(
            identify_coding_plan_endpoint("https://coding-intl.dashscope.aliyuncs.com/v1"),
            Some(("qwen", "https://coding-intl.dashscope.aliyuncs.com/v1")),
        );
        assert_eq!(
            identify_coding_plan_endpoint("https://api.kimi.ai/coding/v1"),
            Some(("kimi", "https://api.kimi.ai/coding/v1")),
        );
        assert_eq!(
            identify_coding_plan_endpoint("https://coding-intl.dashscope.aliyuncs.com/other"),
            None,
            "only the exact intl coding path is identified"
        );
        assert_eq!(
            identify_coding_plan_endpoint("https://api.lkeap.cloud.tencent.com/other/v3"),
            None,
            "unlisted lkeap path must not be identified"
        );
        // The tokenhub arm is exact-match, so look-alike hosts and paths
        // must not classify (structural spoof-host pins for the newest
        // arm, 2026-11-04 fix pass).
        assert_eq!(
            identify_coding_plan_endpoint("https://tokenhub.tencentmaas.com.evil.example/plan/v3"),
            None,
            "spoofed host suffix must not classify as the tokenhub host"
        );
        assert_eq!(
            identify_coding_plan_endpoint("https://tokenhub.tencentmaas.com/plan/v2"),
            None,
            "a different path on the tokenhub host must not classify"
        );
        assert_eq!(
            identify_coding_plan_endpoint("https://tokenhub.tencentmaas.com/plan/v3/extra"),
            None,
            "a trailing path segment must not classify"
        );
        // Host case is folded before matching (to_ascii_lowercase), the
        // same rule the frontend endpoint lookup applies since the
        // 2026-11-04 fix pass; the canonical identity stays lowercase.
        assert_eq!(
            identify_coding_plan_endpoint("https://TOKENHUB.TencentMaas.com/plan/v3"),
            Some(("tencent", "https://tokenhub.tencentmaas.com/plan/v3")),
            "uppercase-host input must fold to the canonical lowercase identity"
        );
    }

    /// When a user pastes a full chat/completions URL or variants with a
    /// trailing slash/uppercase/outer whitespace, normalization must run
    /// before identification; the canonical base_url is what gets persisted
    /// and read back.
    #[test]
    fn identify_coding_plan_endpoint_normalizes_user_input() {
        let (vendor, base) = identify_coding_plan_endpoint(
            " HTTPS://API.LKEAP.CLOUD.TENCENT.COM/coding/v3/chat/completions/ ",
        )
        .expect("normalized tencent coding-plan endpoint must be identified");
        assert_eq!(vendor, "tencent");
        assert_eq!(base, "https://api.lkeap.cloud.tencent.com/coding/v3");
    }
}
