//! Shared neutral wire-model and token-limit helpers for auxiliary one-shot
//! Chat Completions requests (review, memory review, voice postprocess, and
//! the image-capability probe).
//!
//! These lanes apply a deliberate
//! aux-only canonicalization policy: the token-limit field swap mirrors the
//! foundation's `apply_provider_token_limit`, and the canonical model tables
//! mirror the foundation's `wire_model_for_provider_route` arm-for-arm for
//! the Zai/Minimax/Mimo/DeepSeek/Siliconflow(-CN)/Together families, but the
//! Moonshot arm deliberately canonicalizes retired aliases to current ids
//! where the engine does not. Engine chat passes model ids through verbatim
//! for the whole Moonshot provider (`provider_passes_model_through`
//! short-circuits before the canonical table, CodeWhale
//! crates/tui/src/config.rs:10190-10213), so hand-typed aliases such as
//! `kimi-k2-6` reach the API raw there while this mirror sends the current
//! id (`kimi-k2.6`). The divergence is disclosed here and in the
//! `canonical_wire_model` notes; unifying the aux lanes onto the foundation
//! `wire_model_for_provider_route` shape remains a follow-up.
//!
//! One route class needs explicit reclassification: the official OpenAI
//! picker's Responses route (`pinvou_responses`) has no foundation
//! `ApiProvider` identity, so the provider-string helpers reclassify it to
//! `Openai` for reasoning-family models the same way review does
//! (`features::review` `review_chat_wire_api`), keeping the
//! `max_completion_tokens` + effort shaping on the identical route instead of
//! silently degrading to `max_tokens`.

use deepseek_tui::config::ApiProvider;
use serde_json::{Value, json};

/// Foundation exact Moonshot direct-platform route (bare authority or `/v1`
/// on `api.moonshot.ai` / `api.moonshot.cn`).
pub(crate) fn is_exact_moonshot_platform_route(base_url: &str) -> bool {
    codewhale_config::provider::is_exact_moonshot_platform_route(
        codewhale_config::ProviderKind::Moonshot,
        base_url,
    )
}

/// Foundation exact Kimi Code membership route (`api.kimi.com|ai/coding/v1`).
pub(crate) fn is_exact_kimi_code_route(base_url: &str) -> bool {
    codewhale_config::provider::is_exact_kimi_code_route(
        codewhale_config::ProviderKind::Moonshot,
        base_url,
    )
}

/// Foundation exact first-party MiniMax Chat Completions route (bare or
/// `/v1` on `api.minimax.io` / `api.minimaxi.com`).
pub(crate) fn is_exact_minimax_chat_route(base_url: &str) -> bool {
    codewhale_config::provider::is_exact_minimax_chat_route(
        codewhale_config::ProviderKind::Minimax,
        base_url,
    )
}

/// Exact first-party MiniMax-M3 route on the already-canonicalized wire model.
pub(crate) fn is_exact_minimax_m3(api: ApiProvider, base_url: &str, model: &str) -> bool {
    api == ApiProvider::Minimax
        && is_exact_minimax_chat_route(base_url)
        && model.trim().eq_ignore_ascii_case("MiniMax-M3")
}

/// K3.1 model spellings paired per route. Shared with the frontend
/// `isMoonshotK31ModelName` cross-language guard;
/// foundation's K3.1 route shapers match these exact ids (no `[1m]`).
pub(crate) const KIMI_CODE_K31_MODELS: [&str; 2] = ["k3.1-pro", "k3.1-pro-highspeed"];
pub(crate) const MOONSHOT_K31_MODELS: [&str; 2] = ["kimi-k3.1-pro", "kimi-k3.1-pro-highspeed"];

/// Exact Kimi Code membership K3.1 pair: membership route + one of the two
/// membership K3.1 spellings (no `[1m]` declaration tolerance).
pub(crate) fn is_exact_kimi_code_k31_route(base_url: &str, model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    is_exact_kimi_code_route(base_url) && KIMI_CODE_K31_MODELS.contains(&normalized.as_str())
}

/// Exact Moonshot direct-platform K3.1 pair: direct route + one of the two
/// direct K3.1 spellings (no `[1m]` declaration tolerance).
pub(crate) fn is_exact_direct_moonshot_k31_route(base_url: &str, model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    is_exact_moonshot_platform_route(base_url) && MOONSHOT_K31_MODELS.contains(&normalized.as_str())
}

/// Exact paired K3.1 route+model predicate used by prefs canonicalization:
/// membership spellings attach only on the membership route and direct
/// spellings only on the direct route. Cross-pairs, relays, and `[1m]`
/// declaration spellings stay outside the ladder/shapers.
pub(crate) fn is_exact_kimi_k31_route(base_url: &str, model: &str) -> bool {
    is_exact_kimi_code_k31_route(base_url, model)
        || is_exact_direct_moonshot_k31_route(base_url, model)
}

/// Apply the foundation's lowest K3/K3.1 tier (`low`) when the route and model
/// form an exact paired route the foundation shapers cover:
/// - Kimi Code membership exact route x `k3` / `k3-256k` / `k3.1-pro` /
///   `k3.1-pro-highspeed` → nested `thinking:{enabled, effort:"low"}` (and no
///   top-level `reasoning_effort`);
/// - direct Moonshot exact route x `kimi-k3` / `kimi-k3.1-pro` /
///   `kimi-k3.1-pro-highspeed` → top-level `reasoning_effort:"low"` (and no
///   `thinking`).
///
/// Returns `true` when it shaped the body; callers keep their generic fallback
/// for non-exact routes, cross-pairs, and `[1m]` declaration spellings.
pub(crate) fn apply_exact_kimi_k3_or_k31_low_effort(
    body: &mut Value,
    base_url: &str,
    model: &str,
) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if is_exact_kimi_code_route(base_url)
        && (matches!(normalized.as_str(), "k3" | "k3-256k")
            || KIMI_CODE_K31_MODELS.contains(&normalized.as_str()))
    {
        if let Some(object) = body.as_object_mut() {
            object.remove("reasoning_effort");
        }
        body["thinking"] = json!({ "type": "enabled", "effort": "low" });
        return true;
    }
    if is_exact_moonshot_platform_route(base_url)
        && (normalized == "kimi-k3" || MOONSHOT_K31_MODELS.contains(&normalized.as_str()))
    {
        if let Some(object) = body.as_object_mut() {
            object.remove("thinking");
        }
        body["reasoning_effort"] = json!("low");
        return true;
    }
    false
}

/// The official OpenAI picker's Responses-route provider slug — the same
/// string `features::assistant::platform::bridge::RESPONSES_ROUTE_PROVIDER`
/// stamps on resolved sessions (`[providers.pinvou_responses]`). Restated
/// here because `core` must not depend on `features`; the review-lane test
/// (`review_chat_wire_api_reclassifies_the_responses_route_for_chat_controls`,
/// the one feature that already legitimately names bridge's const) pins the
/// two spellings equal.
pub(crate) const RESPONSES_ROUTE_PROVIDER: &str = "pinvou_responses";

/// Parse a provider identity string the way the engine classifies it. Unknown
/// or custom names fall back to `Custom` so callers preserve raw model ids and
/// the plain token field instead of guessing foundation canonical tables.
///
/// One deliberate exception mirrors review's chat-dialect reclassification
/// (`features::review` `review_chat_wire_api`): the official OpenAI picker's
/// route carries the Responses-route slug, which foundation
/// `ApiProvider::parse` does not resolve, yet the one-shot Chat request there
/// targets OpenAI itself and a gpt-5.x reasoning-family model swaps the token
/// field to `max_completion_tokens` (`chat_token_limit_field`). Leaving the
/// slug as `Custom` sent `max_tokens` and failed against OpenAI-style
/// backends while review on the same record worked. Non-family models on the
/// slug keep the `Custom` shape (raw model + `max_tokens`).
pub(crate) fn api_provider_for_provider_string(provider: &str, model: &str) -> ApiProvider {
    let api = ApiProvider::parse(provider).unwrap_or(ApiProvider::Custom);
    if api == ApiProvider::Custom
        && provider == RESPONSES_ROUTE_PROVIDER
        && openai_reasoning_family_model(&model.trim().to_ascii_lowercase())
    {
        ApiProvider::Openai
    } else {
        api
    }
}

/// Canonical wire model for a provider identity string.
pub(crate) fn canonical_wire_model_for_provider_string(
    provider: &str,
    base_url: &str,
    model: &str,
) -> String {
    canonical_wire_model(
        api_provider_for_provider_string(provider, model),
        base_url,
        model,
    )
}

/// Token-limit field for a provider identity string.
pub(crate) fn chat_token_limit_field_for_provider_string(
    provider: &str,
    base_url: &str,
    model: &str,
) -> &'static str {
    chat_token_limit_field(
        api_provider_for_provider_string(provider, model),
        base_url,
        model,
    )
}

/// Infer a foundation provider identity from the route alone (used by the
/// image-capability probe, which receives only `model` + `base_url`). Only
/// exact first-party routes with a meaningful canonicalization/token-field arm
/// are inferred; custom and unknown routes return `None` (caller treats them
/// as `Custom`).
pub(crate) fn api_provider_for_base_url(base_url: &str) -> Option<ApiProvider> {
    if is_exact_kimi_code_route(base_url)
        || is_exact_moonshot_platform_route(base_url)
        // Foundation officialness also covers version-less Kimi Code spellings
        // such as `https://api.kimi.com/coding` (loose superset used by
        // `wire_model_for_provider_route`'s custom-endpoint gate).
        || codewhale_config::provider_base_url_is_official(
            codewhale_config::ProviderKind::Moonshot,
            base_url,
        )
    {
        return Some(ApiProvider::Moonshot);
    }
    if is_exact_minimax_chat_route(base_url) {
        return Some(ApiProvider::Minimax);
    }
    for (kind, api) in [
        (codewhale_config::ProviderKind::Openai, ApiProvider::Openai),
        (
            codewhale_config::ProviderKind::Deepseek,
            ApiProvider::Deepseek,
        ),
        (codewhale_config::ProviderKind::Zai, ApiProvider::Zai),
        (
            codewhale_config::ProviderKind::XiaomiMimo,
            ApiProvider::XiaomiMimo,
        ),
        (
            codewhale_config::ProviderKind::Together,
            ApiProvider::Together,
        ),
    ] {
        if codewhale_config::provider_base_url_is_official(kind, base_url) {
            return Some(api);
        }
    }
    if codewhale_config::provider_base_url_is_official(
        codewhale_config::ProviderKind::Siliconflow,
        base_url,
    ) {
        let normalized = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
        return Some(if normalized.ends_with("api.siliconflow.cn/v1") {
            ApiProvider::SiliconflowCn
        } else {
            ApiProvider::Siliconflow
        });
    }
    None
}

/// Canonical wire model for a route inferred from `base_url` alone.
pub(crate) fn canonical_wire_model_for_base_url(base_url: &str, model: &str) -> String {
    let api = api_provider_for_base_url(base_url).unwrap_or(ApiProvider::Custom);
    canonical_wire_model(api, base_url, model)
}

/// Token-limit field for a route inferred from `base_url` alone.
pub(crate) fn chat_token_limit_field_for_base_url(base_url: &str, model: &str) -> &'static str {
    let api = api_provider_for_base_url(base_url).unwrap_or(ApiProvider::Custom);
    chat_token_limit_field(api, base_url, model)
}

/// Canonicalizes the wire model with the engine's own table shape
/// (`wire_model_for_provider_route`'s canonical/slug half-arms, CodeWhale
/// crates/tui/src/config.rs:1360-1470 + model_for_provider 10418-10475,
/// same-sourced with crates/config/src/lib.rs:4858-4927; canonical/slug
/// constants = provider_defaults.rs:33-42,84-85,114-115 +
/// config/models.rs:29-30). The engine's main chat canonicalizes before
/// sending (`glm-5-3` -> `GLM-5.3`, `minimax-m-3` -> `MiniMax-M3`, mimo
/// aliases -> canonical ids; each table only folds its own family's aliases,
/// uncited ids pass through raw), so a one-shot aux request sending the
/// stored name verbatim gets model_not_found - official endpoints reject
/// hand-typed aliases (2026-11-09 r5 review m1, hit independently by three
/// review lanes on the MiniMax shape); the decision endpoint eats canonical
/// ids too - GLM aliases previously did not even enter the forced-thinking
/// arm and their effort tier drifted to the API-doc default max (r5 review
/// m2). Folding rules are verbatim with the foundation (trim + lowercase +
/// `_`/space -> `-`; the DeepSeek gate is the exception: no such rewrite, a
/// separate charset gate and a compact alias table instead, see
/// `normalize_deepseek_model_name`).
///
/// **Moonshot arm is an aux-only policy, not engine parity.** The engine's
/// model passthrough covers the ENTIRE Moonshot provider:
/// `provider_passes_model_through` (crates/tui/src/config.rs:10190-10213)
/// short-circuits BEFORE the canonical table, so main chat sends hand-typed
/// ids (`kimi`, `kimi-k2-6`, `kimi-code`, `moonshot-kimi-k2.6`, ...) through
/// verbatim. This mirror instead canonicalizes the retired alias spellings to
/// current ids (the `canonical_moonshot_model_id` rows below) - a deliberate
/// aux-only divergence disclosed here and in the module header; unifying the
/// aux lanes onto the foundation passthrough shape is a follow-up. The gpt-*
/// half of the retired claim was passthrough for a different reason: the
/// whole `Openai` provider sits in the same passthrough set. Scope since the
/// round-16 review: the folds produce DIRECT platform ids (`kimi-k3` et al.,
/// which the foundation route facts pair with `api.moonshot.ai|cn` only), so
/// they apply on the direct platform routes alone - the Coding Plan
/// membership routes (`api.kimi.com|ai/coding/v1`) take the engine shape
/// instead and pass the configured id through verbatim, keeping every aux
/// lane (image probe, review, memory) on the same model ordinary chat sends.
///
/// **Mirrored arms (engine-verbatim)**: Zai/Minimax/Mimo family tables; the
/// DeepSeek direct gates (Deepseek/DeepseekCN/DeepseekAnthropic: retired
/// aliases `deepseek-chat`/`deepseek-reasoner` -> `deepseek-v4-flash`,
/// compact/`deepseek-ai/`-prefixed spellings fold to the bare canonical,
/// valid ids keep the caller's case, unknown/foreign ids pass raw - the
/// aliases carry retirement dates, engine main chat already rewrites them,
/// and review sending raw is the review-splits-from-engine residue on the
/// app's same-named routes, 2026-11-10 r7 review M1); Siliconflow(-CN) (the
/// canonical half-arm folds the 12 spellings to the bare canonical, then the
/// slug half-arm flips the `deepseek-ai/`-prefixed wire slug; both half-arms
/// keep the engine's combination order); the Together row (only reachable
/// with env `DEEPSEEK_PROVIDER=together`; the vendor table has no together;
/// the three inkling spellings fold to `thinkingmachines/inkling` - without
/// that, review's Inkling effort-only exception misses the alias spellings
/// and sends the engine-removed `thinking:{enabled}`, r7 review m).
///
/// **Deliberately not collected (narrower than the engine's full set; the
/// divergence is recorded here)**: Openrouter/Arcee's recent-model big table
/// (arcee/gemma/glm/kimi/minimax/nemotron/qwen canonical rows + deepseek
/// slug rows), the aggregator canonical half-arm for Volcengine/WanjieArk
/// (the engine canonicalizes then slugs bare deepseek aliases on Doubao
/// routes; the host vendor table can produce Volces/Openrouter identities
/// (bridge.rs:1285,1292), so these rows are NOT reachable only behind an env
/// pin, r9 review corrected the old note), and the NIM/Novita/Fireworks/
/// Sglang/Vllm/Deepinfra deepseek slug rows plus the OpencodeGo allow table -
/// all of these are private fns in the foundation (the public API only
/// exposes the custom gate; the public wrappers do not cover the model
/// tables; hand-copying them would rebuild a table that drifts with the
/// foundation). Fallback for reachable shapes: the official catalog/UI
/// stores vendor-prefixed stored forms and bare aliases only occur in
/// hand-written config - the engine folds them, and an aux request passing
/// them raw fails with a VISIBLE model_not_found (not silent corruption):
/// see the error first, then mirror. If the foundation later exposes the
/// model tables or the catalog starts accepting bare aliases, mirror them
/// first and delete this paragraph.
///
/// Engine-style custom-endpoint front gate (`wire_model_for_provider_route`'s
/// first arm, crates/tui/src/config.rs:1497; contract
/// crates/config/src/lib.rs:4921 - a custom endpoint must receive the user's
/// verbatim selector; only official endpoints may safely fold known
/// aliases): custom endpoints keep their model-id namespace and pass the
/// trimmed stored name through verbatim - on a gate-missing relay, main chat
/// sends raw successfully while an aux request sending canonical gets a 400
/// model_not_found (2026-11-10 r6 review M1). The gate math directly reuses
/// the codewhale_config public wrappers (no re-copying the official endpoint
/// table; when the foundation table moves, the gate moves with it).
pub(crate) fn canonical_wire_model(api: ApiProvider, base_url: &str, model: &str) -> String {
    let kind = api
        .kind()
        .unwrap_or(codewhale_config::ProviderKind::Deepseek);
    if codewhale_config::provider_preserves_custom_base_url_model(kind, base_url) {
        return model.trim().to_string();
    }
    // DeepSeek 直营 / Siliconflow(-CN) / Together 的镜像产出调用方大小写或
    // slug 常数（非 'static 表行），走独立的 String 半臂（各分支注详差异面）；
    // 其余家族维持 'static 别名表臂。
    match api {
        ApiProvider::Deepseek | ApiProvider::DeepseekCN | ApiProvider::DeepseekAnthropic => {
            return canonical_deepseek_direct_model(model);
        }
        ApiProvider::Siliconflow | ApiProvider::SiliconflowCn => {
            return canonical_siliconflow_model(model);
        }
        ApiProvider::Together => return canonical_together_model(model),
        _ => {}
    }
    let normalized = model.trim().to_ascii_lowercase();
    let normalized = normalized.replace(['_', ' '], "-");
    let canonical: Option<&'static str> = match api {
        ApiProvider::Zai => match normalized.as_str() {
            "glm-5.1" | "glm-5-1" | "zai-glm-5.1" | "zai-glm-5-1" => Some("GLM-5.1"),
            // 每个别名解析到自己的 id，绝不经过默认型号（同底座注：默认挪动
            // 不得静默改指显式 GLM-5.2 路由）。
            "glm-5.2" | "glm-5-2" | "zai-glm-5.2" | "zai-glm-5-2" => Some("GLM-5.2"),
            "glm-5.3-flash" | "glm-5-3-flash" | "zai-glm-5.3-flash" | "zai-glm-5-3-flash" => {
                Some("GLM-5.3-Flash")
            }
            "glm-5.3" | "glm-5-3" | "zai-glm-5.3" | "zai-glm-5-3" => Some("GLM-5.3"),
            "glm-5-turbo" | "glm-5turbo" | "zai-glm-5-turbo" => Some("GLM-5-Turbo"),
            _ => None,
        },
        ApiProvider::Moonshot => {
            // Round-16 review P2: the legacy-alias folds produce DIRECT
            // platform ids (`kimi-k3`, `kimi-k2.6`, `kimi-k2.7-code` — the
            // foundation route facts pair them with `api.moonshot.ai|cn`);
            // the Coding Plan membership routes (`api.kimi.com|ai/coding/v1`)
            // serve their own plan ids, and ordinary chat sends the
            // configured id verbatim there (`provider_passes_model_through`
            // short-circuits). Folding `kimi-code` to `kimi-k3` on a
            // membership route made the image probe (and every other aux
            // lane) test a different model than the one chat sends, with a
            // request pairing the foundation itself rejects. Membership
            // routes therefore keep the aux pass-through: the configured id
            // reaches the wire exactly as chat sends it; the folds stay a
            // direct-route policy.
            // Round-34 review P2: membership is a property of the EFFECTIVE
            // request path, not the configured spelling. The wire layers the
            // version-less base (`api.kimi.com|ai/coding` → `/coding/v1/…`,
            // the same `versioned_base_url` rule the send URL uses), so the
            // classification below resolves the versioned URL BEFORE the
            // alias table — the loose spelling must behave exactly like the
            // exact one, and a fold must fire only where the request really
            // lands on a direct platform route.
            if is_exact_kimi_code_route(base_url)
                || is_exact_kimi_code_route(&crate::core::model_endpoint::versioned_base_url(
                    base_url,
                ))
            {
                None
            } else {
                match normalized.as_str() {
                    // Rows mirror foundation `canonical_moonshot_model_id`:
                    // only the legacy aliases map; kimi-k3 / K3.1 ids (and
                    // `[1m]` declaration spellings, rejected by the
                    // validator) pass through verbatim. The engine never
                    // applies that fn to Moonshot routes
                    // (`provider_passes_model_through` short-circuits
                    // first), so this arm is the deliberate aux-only policy
                    // documented above.
                    "kimi" | "kimi-k2" | "kimi-code" => Some("kimi-k3"),
                    "kimi-k2.7"
                    | "kimi-k2-7"
                    | "kimi-k2.7-code"
                    | "kimi-k2-7-code"
                    | "moonshot-kimi-k2.7-code" => Some("kimi-k2.7-code"),
                    "kimi-k2.6" | "kimi-k2-6" | "moonshot-kimi-k2.6" => Some("kimi-k2.6"),
                    _ => None,
                }
            }
        }
        ApiProvider::Minimax | ApiProvider::MinimaxAnthropic => match normalized.as_str() {
            "minimax" | "minimax-m3" | "minimax-m-3" | "minimax-m-3-thinking" => Some("MiniMax-M3"),
            "minimax-m2.7" | "minimax-m2-7" | "minimax-m-2.7" | "minimax-m-2-7" => {
                Some("MiniMax-M2.7")
            }
            "minimax-m2.7-highspeed"
            | "minimax-m2-7-highspeed"
            | "minimax-m-2.7-highspeed"
            | "minimax-m-2-7-highspeed" => Some("MiniMax-M2.7-highspeed"),
            "minimax-m2.5" | "minimax-m2-5" | "minimax-m-2.5" | "minimax-m-2-5" => {
                Some("MiniMax-M2.5")
            }
            "minimax-m2.5-highspeed"
            | "minimax-m2-5-highspeed"
            | "minimax-m-2.5-highspeed"
            | "minimax-m-2-5-highspeed" => Some("MiniMax-M2.5-highspeed"),
            "minimax-m2.1" | "minimax-m2-1" | "minimax-m-2.1" | "minimax-m-2-1" => {
                Some("MiniMax-M2.1")
            }
            "minimax-m2.1-highspeed"
            | "minimax-m2-1-highspeed"
            | "minimax-m-2.1-highspeed"
            | "minimax-m-2-1-highspeed" => Some("MiniMax-M2.1-highspeed"),
            "minimax-m2" | "minimax-m-2" => Some("MiniMax-M2"),
            _ => None,
        },
        ApiProvider::XiaomiMimo => match normalized.as_str() {
            "mimo"
            | "mimo-v2.5-pro"
            | "mimo-v2-5-pro"
            | "xiaomi-mimo-v2.5-pro"
            | "xiaomi-mimo-v2-5-pro" => Some("mimo-v2.5-pro"),
            "mimo-v2.5-pro-ultraspeed"
            | "mimo-v2-5-pro-ultraspeed"
            | "xiaomi-mimo-v2.5-pro-ultraspeed"
            | "xiaomi-mimo-v2-5-pro-ultraspeed"
            | "ultraspeed"
            | "pro-ultraspeed" => Some("mimo-v2.5-pro-ultraspeed"),
            "omni"
            | "mimo-omni"
            | "v2.5-omni"
            | "v25-omni"
            | "mimo-v2.5"
            | "mimo-v25"
            | "mimo-v2-5"
            | "mimo-v2.5-omni"
            | "mimo-v25-omni"
            | "mimo-v2-5-omni"
            | "xiaomi-mimo-v2.5"
            | "xiaomi-mimo-v2-5"
            | "xiaomi-mimo-v2.5-omni"
            | "xiaomi-mimo-v2-5-omni" => Some("mimo-v2.5"),
            "asr" | "mimo-asr" | "mimo-v2.5-asr" | "speech-to-text" | "transcribe" => {
                Some("mimo-v2.5-asr")
            }
            "mimo-tts" | "mimo-v25-tts" | "mimo-v2.5-tts" | "tts" | "speech" => {
                Some("mimo-v2.5-tts")
            }
            "mimo-tts-voicedesign"
            | "mimo-voice-design"
            | "mimo-v25-tts-voicedesign"
            | "mimo-v2.5-tts-voicedesign"
            | "voicedesign"
            | "voice-design" => Some("mimo-v2.5-tts-voicedesign"),
            "mimo-tts-voiceclone"
            | "mimo-voice-clone"
            | "mimo-v25-tts-voiceclone"
            | "mimo-v2.5-tts-voiceclone"
            | "voiceclone"
            | "voice-clone" => Some("mimo-v2.5-tts-voiceclone"),
            "mimo-v2-tts" => Some("mimo-v2-tts"),
            _ => None,
        },
        _ => None,
    };
    canonical
        .map(str::to_string)
        .unwrap_or_else(|| model.trim().to_string())
}

/// 引擎 DeepSeek 直营门镜像（canonical_model_id_for_provider 的
/// Deepseek|DeepseekCN|DeepseekAnthropic 臂，CodeWhale crates/tui/src/config.rs:1406-1425）。
/// 归一（normalize_model_name，config.rs:927）失败=外语 id/字符集外 → 原样透传
/// （引擎 `?` 让 canonical 整体 None，wire_model_for_provider unwrap_or 回 raw
/// trimmed）；别名/紧凑/前缀拼写收敛 canonical；有效 id（含大小写变体）保调用
/// 方拼写（引擎 eq_ignore_ascii_case/小写相等双条件原样保留）。slug 半臂对
/// Deepseek 无行=恒等（model_for_provider 无 Deepseek 行）。
fn canonical_deepseek_direct_model(model: &str) -> String {
    let trimmed = model.trim();
    let Some(normalized) = normalize_deepseek_model_name(trimmed) else {
        return trimmed.to_string();
    };
    let lowered = normalized.to_ascii_lowercase();
    match direct_deepseek_canonical_id(&lowered) {
        Some(c) if c.eq_ignore_ascii_case(&normalized) || lowered == c => normalized,
        Some(c) => c.to_string(),
        None => normalized,
    }
}

/// 引擎 Siliconflow 半臂镜像：canonical 半臂 = aggregator 臂
/// （config.rs:1428-1446：`canonical_official_deepseek_model_id(
/// normalize_model_name(trimmed).unwrap_or(trimmed))`，None 落引擎尾
/// Some(trimmed)）；slug 半臂 = model_for_provider 的 Siliconflow 行
/// （10431-10440，小写匹配、常数大小写即线材大小写）。两半臂组合次序与引擎
/// 一致（先 canonical 再 slug；`pro`/`flash` 简写先经 normalize_model_name 的
/// 紧凑表成裸 canonical 再进 slug）。
fn canonical_siliconflow_model(model: &str) -> String {
    let trimmed = model.trim();
    let normalized = normalize_deepseek_model_name(trimmed).unwrap_or_else(|| trimmed.to_string());
    let canonical = official_deepseek_canonical_id(&normalized.to_ascii_lowercase())
        .map(str::to_string)
        .unwrap_or_else(|| trimmed.to_string());
    match canonical.to_ascii_lowercase().as_str() {
        "deepseek-v4-pro" | "deepseek-reasoner" | "deepseek-r1" => {
            "deepseek-ai/DeepSeek-V4-Pro".to_string()
        }
        "deepseek-v4-flash" | "deepseek-chat" | "deepseek-v3" => {
            "deepseek-ai/DeepSeek-V4-Flash".to_string()
        }
        _ => canonical,
    }
}

/// 引擎 Together slug 行镜像（model_for_provider 10455-10471）：canonical 半臂
/// 无行（恒 Some(trimmed)），slug 半臂小写匹配。env `DEEPSEEK_PROVIDER=together`
/// 才可达（vendor 表无 together）；inkling 三拼写收敛 canonical 后，审查的
/// Inkling effort-only 例外（thinking_controls 的 Together 臂）才与引擎一样
/// 对别名拼写命中。
fn canonical_together_model(model: &str) -> String {
    let trimmed = model.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "deepseek-v4-pro" | "deepseek-v4pro" => "deepseek-ai/DeepSeek-V4-Pro".to_string(),
        "deepseek-v4-flash" | "deepseek-v4flash" | "deepseek-chat" | "deepseek-reasoner" => {
            "deepseek-ai/DeepSeek-V4-Flash".to_string()
        }
        "inkling" | "together-inkling" | "thinkingmachines/inkling" => {
            "thinkingmachines/inkling".to_string()
        }
        _ => trimmed.to_string(),
    }
}

/// 引擎 `normalize_model_name` 镜像（config.rs:927）：紧凑别名表
/// （canonical_model_name，config.rs:911）→ deepseek 前缀判定 → 字符集门
/// （字母数字与 `-_.:/`）内保调用方拼写；门外/非 deepseek 返回 None。
pub(crate) fn normalize_deepseek_model_name(trimmed_model: &str) -> Option<String> {
    match trimmed_model.to_ascii_lowercase().as_str() {
        "pro" | "deepseek-v4pro" => return Some("deepseek-v4-pro".to_string()),
        "flash" | "deepseek-v4flash" => return Some("deepseek-v4-flash".to_string()),
        "flash-vision" | "deepseek-v4flashvisionexp" => {
            return Some("deepseek-v4-flash-vision-exp".to_string());
        }
        _ => {}
    }
    let lowered = trimmed_model.to_ascii_lowercase();
    if !lowered.starts_with("deepseek") && !lowered.contains("/deepseek") {
        return None;
    }
    if trimmed_model
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/'))
    {
        return Some(trimmed_model.to_string());
    }
    None
}

/// 引擎 `canonical_direct_deepseek_model_id` + `canonical_official_deepseek_model_id`
/// 镜像（config.rs:1081/1058）：输入为已小写化的归一名。
pub(crate) fn direct_deepseek_canonical_id(lowered: &str) -> Option<&'static str> {
    match lowered {
        "deepseek-chat" | "deepseek-reasoner" => Some("deepseek-v4-flash"),
        _ => official_deepseek_canonical_id(lowered),
    }
}

/// 引擎 `canonical_official_deepseek_model_id` 镜像（config.rs:1058）：12 拼写
/// （裸/紧凑/`deepseek-ai/`/`deepseek/` 前缀）→ 裸 canonical。
pub(crate) fn official_deepseek_canonical_id(lowered: &str) -> Option<&'static str> {
    match lowered {
        "deepseek-v4-pro"
        | "deepseek-v4pro"
        | "deepseek-ai/deepseek-v4-pro"
        | "deepseek-ai/deepseek-v4pro"
        | "deepseek/deepseek-v4-pro"
        | "deepseek/deepseek-v4pro" => Some("deepseek-v4-pro"),
        "deepseek-v4-flash"
        | "deepseek-v4flash"
        | "deepseek-ai/deepseek-v4-flash"
        | "deepseek-ai/deepseek-v4flash"
        | "deepseek/deepseek-v4-flash"
        | "deepseek/deepseek-v4flash" => Some("deepseek-v4-flash"),
        _ => None,
    }
}

/// 底座 `model_is_openai_reasoning_family`（config/models.rs）逐字镜像：
/// gpt-5.5[-pro]（含日期快照）、gpt-5.6 系、codex 名单。引擎的
/// `apply_openai_reasoning_effort` 恰好对这批型号在 OpenAI chat 线写
/// `reasoning_effort`。
pub(crate) fn openai_reasoning_family_model(model_lower: &str) -> bool {
    fn has_date_snapshot_suffix(model_lower: &str, prefix: &str) -> bool {
        let Some(rest) = model_lower.strip_prefix(prefix) else {
            return false;
        };
        let bytes = rest.as_bytes();
        bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(idx, byte)| idx == 4 || idx == 7 || byte.is_ascii_digit())
    }
    matches!(model_lower, "gpt-5.5" | "gpt-5.5-pro")
        || has_date_snapshot_suffix(model_lower, "gpt-5.5-")
        || has_date_snapshot_suffix(model_lower, "gpt-5.5-pro-")
        || matches!(
            model_lower,
            "gpt-5.6" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna"
        )
        || matches!(
            model_lower,
            "gpt-5-codex"
                | "gpt-5.1-codex"
                | "gpt-5.1-codex-mini"
                | "gpt-5.1-codex-max"
                | "gpt-5.2-codex"
                | "gpt-5.3-codex"
                | "codex-gpt-5.5"
                | "chatgpt-gpt-5.5"
                | "gpt-5.5-codex"
                | "gpt-5.5-codex-preview"
                | "codex-gpt-5.5-preview"
                | "chatgpt-gpt-5.5-preview"
        )
}

/// The direct Moonshot ids the engine's token-limit field swap covers
/// (foundation `is_exact_direct_moonshot_supported_route` chains the
/// `pub(crate)` `MOONSHOT_DIRECT_PLATFORM_MODELS` roster with the public
/// `MOONSHOT_KIMI_K31_MODELS`). Hoisted to module level so the
/// foundation-parity test can pin it element-wise against the public
/// per-id constants; the JS cross-language guard reads the K3.1 literals
/// from this file.
const DIRECT_MOONSHOT_SUPPORTED_MODELS: [&str; 6] = [
    "kimi-k3",
    "kimi-k2.6",
    "kimi-k2.7-code",
    "kimi-k2.7-code-highspeed",
    "kimi-k3.1-pro",
    "kimi-k3.1-pro-highspeed",
];

/// Mirrors the engine's Chat Completions token-limit field swap
/// (`apply_provider_token_limit`, CodeWhale client/chat.rs): four route classes
/// send `max_completion_tokens` instead of `max_tokens` — XiaomiMimo, the OpenAI
/// reasoning family, exact first-party MiniMax-M3, and the direct Moonshot
/// supported roster (`is_exact_direct_moonshot_supported_route`: kimi-k3,
/// kimi-k2.6, kimi-k2.7-code, kimi-k2.7-code-highspeed, kimi-k3.1-pro,
/// kimi-k3.1-pro-highspeed). Kimi Code membership (`api.kimi.com|ai/coding/v1`)
/// is **not** in the swap set: live wire checks on 2026-09-30 confirmed it uses
/// `max_tokens`. `model` must already be the caller's canonical wire model
/// (`canonical_wire_model`), matching engine
/// `wire_model_for_provider_route`: truly custom namespaces such as
/// `https://gateway.example/v1` keep raw model ids like `minimax-m-3`, which
/// foundation `is_exact_minimax_m3_route` (config.rs:10818-10829) does not swap.
/// All four official MiniMax spellings (`api.minimax.io` / `api.minimaxi.com`,
/// bare or `/v1`) are the official family: aliases canonicalize to `MiniMax-M3`
/// there and swap.
pub(crate) fn chat_token_limit_field(
    api: ApiProvider,
    base_url: &str,
    model: &str,
) -> &'static str {
    let model_lower = model.trim().to_ascii_lowercase();
    let direct_moonshot_supported = api == ApiProvider::Moonshot
        && is_exact_moonshot_platform_route(base_url)
        && DIRECT_MOONSHOT_SUPPORTED_MODELS.contains(&model_lower.as_str());
    // Foundation `is_exact_minimax_m3_route` (tui config.rs:10818-10829) on the
    // already-canonicalized `model`. DEFAULT_MINIMAX_MODEL is pub(crate) in
    // foundation provider_defaults.rs:156, so use its literal "MiniMax-M3".
    // Never re-fold aliases here: custom model namespaces keep raw aliases.
    let exact_minimax_m3 = is_exact_minimax_m3(api, base_url, model);
    if api == ApiProvider::XiaomiMimo
        || (api == ApiProvider::Openai && openai_reasoning_family_model(&model_lower))
        || direct_moonshot_supported
        || exact_minimax_m3
    {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

/// Apply the exact-route K3/K3.1 low-tier shaping only when the provider
/// identity resolves to Moonshot (vendor identity wins in the engine, so a
/// non-Moonshot provider on a Moonshot host does not run the shapers).
pub(crate) fn apply_exact_kimi_low_effort_for_provider(
    provider: &str,
    body: &mut Value,
    base_url: &str,
    model: &str,
) -> bool {
    if api_provider_for_provider_string(provider, model) != ApiProvider::Moonshot {
        return false;
    }
    apply_exact_kimi_k3_or_k31_low_effort(body, base_url, model)
}

/// Apply the exact-route K3/K3.1 low-tier shaping for route-inferred callers
/// (image-capability probe carries only model + base_url).
pub(crate) fn apply_exact_kimi_low_effort_for_base_url(
    body: &mut Value,
    base_url: &str,
    model: &str,
) -> bool {
    if api_provider_for_base_url(base_url) != Some(ApiProvider::Moonshot) {
        return false;
    }
    apply_exact_kimi_k3_or_k31_low_effort(body, base_url, model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Review round-16 P2: the Coding Plan membership routes serve their own
    /// plan ids, and ordinary chat sends the configured id verbatim there
    /// (engine `provider_passes_model_through`). The legacy-alias folds
    /// produce DIRECT platform ids (`kimi-k3` et al.) that the foundation's
    /// own route facts reject for membership — folding `kimi-code` to
    /// `kimi-k3` made the image probe test a different model from the
    /// selected Coding Plan model with a request pairing the foundation
    /// itself rejects. Both membership domains (and their exact-route
    /// spellings) must keep the configured id verbatim; the direct platform
    /// routes keep the folds.
    /// Review round-34 P2: membership is decided on the EFFECTIVE request
    /// path. `versioned_base_url` resolves the loose version-less spelling
    /// (`api.kimi.com|ai/coding`) onto the same `/coding/v1` route the wire
    /// actually dials, so the classification must treat it as the exact
    /// membership route — the round-16 note's "loose superset keeps the
    /// historical folds" premise was wrong: the fold sent `kimi-k3` where
    /// ordinary chat on the resolved path sends `kimi` verbatim, so the
    /// image probe tested a different model than chat.
    #[test]
    fn membership_coding_plan_routes_keep_the_configured_model_id_verbatim() {
        // Both spellings on both domains: the exact route and the loose
        // version-less superset that versions onto the same request path.
        for base in [
            "https://api.kimi.com/coding/v1",
            "https://api.kimi.ai/coding/v1",
            "https://api.kimi.com/coding",
            "https://api.kimi.ai/coding",
        ] {
            assert_eq!(
                canonical_wire_model(ApiProvider::Moonshot, base, "kimi-code"),
                "kimi-code",
                "{base}: kimi-code is the plan selector ordinary chat sends"
            );
            assert_eq!(
                canonical_wire_model(ApiProvider::Moonshot, base, "kimi"),
                "kimi",
                "{base}: the direct kimi-k3 replacement is not a membership id"
            );
            assert_eq!(
                canonical_wire_model_for_base_url(base, "kimi-k2-6"),
                "kimi-k2-6",
                "{base}: every aux lane rides the same verbatim selector"
            );
            assert_eq!(
                canonical_wire_model_for_base_url(base, "kimi"),
                "kimi",
                "{base}: the bare alias must not fold on the resolved membership path"
            );
        }
        // Trailing-slash membership spelling stays exact.
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.kimi.com/coding/v1/", "kimi-code"),
            "kimi-code"
        );
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.kimi.com/coding/", "kimi-code"),
            "kimi-code",
            "the loose spelling with a trailing slash versions onto the membership route too"
        );
        // Direct platform routes keep the retired-alias folds.
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.moonshot.cn/v1", "kimi-code"),
            "kimi-k3"
        );
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.moonshot.ai", "kimi"),
            "kimi-k3"
        );
        // A lookalike neighboring path on the membership host is NOT the
        // membership route even after versioning: the folds stay (fail-closed,
        // same caliber as `is_exact_https_route`'s neighboring-path guard).
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.kimi.com/coding/preview", "kimi"),
            "kimi-k3"
        );
    }

    /// Aux-only policy pin: the engine passes the whole Moonshot provider
    /// through verbatim (`provider_passes_model_through` short-circuits
    /// before the canonical table, CodeWhale crates/tui/src/config.rs:10190-
    /// 10213), so main chat sends these hand-typed aliases raw. This mirror
    /// deliberately canonicalizes retired aliases to current ids for the aux
    /// lanes (see the module header and the `canonical_wire_model` notes).
    /// This test pins that policy, NOT engine parity.
    #[test]
    fn aux_wire_canonicalizes_retired_moonshot_aliases_as_deliberate_policy() {
        assert_eq!(
            canonical_wire_model(
                ApiProvider::Moonshot,
                "https://api.moonshot.cn/v1",
                "kimi-k2-6"
            ),
            "kimi-k2.6"
        );
        assert_eq!(
            canonical_wire_model(ApiProvider::Moonshot, "https://api.moonshot.ai", "kimi"),
            "kimi-k3"
        );
        // Custom namespaces keep the raw selector.
        assert_eq!(
            canonical_wire_model(
                ApiProvider::Moonshot,
                "https://relay.example/v1",
                "kimi-k2-6"
            ),
            "kimi-k2-6"
        );
        // K3.1 declaration spellings pass through untouched.
        assert_eq!(
            canonical_wire_model(
                ApiProvider::Moonshot,
                "https://api.moonshot.ai/v1",
                "kimi-k3.1-pro[1m]"
            ),
            "kimi-k3.1-pro[1m]"
        );
    }

    #[test]
    fn k31_pairing_requires_exact_route_and_matching_spelling() {
        assert!(is_exact_kimi_code_k31_route(
            "https://api.kimi.com/coding/v1",
            "k3.1-pro"
        ));
        assert!(is_exact_direct_moonshot_k31_route(
            "https://api.moonshot.ai",
            "kimi-k3.1-pro-highspeed"
        ));
        for (base, model) in [
            ("https://api.moonshot.ai/v1", "k3.1-pro"),
            ("https://api.kimi.com/coding/v1", "kimi-k3.1-pro"),
            ("https://api.moonshot.ai/v1", "kimi-k3.1-pro[1m]"),
            ("https://api.kimi.com/coding/v1", "k3.1-pro[1m]"),
            ("https://relay.example/v1", "kimi-k3.1-pro"),
        ] {
            assert!(
                !is_exact_kimi_k31_route(base, model),
                "{model} @ {base} must not attach the K3.1 ladder"
            );
        }
        let mut body = json!({});
        assert!(apply_exact_kimi_k3_or_k31_low_effort(
            &mut body,
            "https://api.kimi.com/coding/v1",
            "k3.1-pro"
        ));
        assert_eq!(
            body,
            json!({ "thinking": { "type": "enabled", "effort": "low" } })
        );
        let mut body = json!({});
        assert!(apply_exact_kimi_k3_or_k31_low_effort(
            &mut body,
            "https://api.moonshot.ai",
            "kimi-k3.1-pro"
        ));
        assert_eq!(body, json!({ "reasoning_effort": "low" }));
    }

    #[test]
    fn base_url_provider_inference_covers_siliconflow_together_and_kimi_code() {
        assert_eq!(
            api_provider_for_base_url("https://api.siliconflow.com/v1"),
            Some(ApiProvider::Siliconflow)
        );
        assert_eq!(
            api_provider_for_base_url("https://api.siliconflow.cn/v1"),
            Some(ApiProvider::SiliconflowCn)
        );
        assert_eq!(
            api_provider_for_base_url("https://api.together.xyz/v1"),
            Some(ApiProvider::Together)
        );
        // Version-less official Kimi Code shape: foundation officialness treats
        // it as Moonshot even though the exact route predicate requires `/v1`.
        assert_eq!(
            api_provider_for_base_url("https://api.kimi.com/coding"),
            Some(ApiProvider::Moonshot)
        );
        assert_eq!(
            api_provider_for_base_url("https://api.kimi.ai/coding/"),
            Some(ApiProvider::Moonshot)
        );
        // Aux-only policy on official Moonshot routes: retired aliases fold to
        // current ids even under base-url inference (the engine passes the
        // whole Moonshot provider through verbatim; see the Moonshot arm note
        // on `canonical_wire_model`).
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.siliconflow.com/v1", "deepseek-chat"),
            "deepseek-ai/DeepSeek-V4-Flash"
        );
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.siliconflow.cn/v1", "deepseek-chat"),
            "deepseek-ai/DeepSeek-V4-Flash"
        );
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.together.xyz/v1", "deepseek-chat"),
            "deepseek-ai/DeepSeek-V4-Flash"
        );
        // Round-34 review P2: the loose spelling versions onto the exact
        // membership request path, so the effective-route classification
        // keeps the configured ids verbatim there (the retired-alias folds
        // are a DIRECT-route policy; see the membership test above).
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.kimi.com/coding", "kimi-k2-6"),
            "kimi-k2-6"
        );
        assert_eq!(
            canonical_wire_model_for_base_url("https://api.kimi.com/coding", "kimi"),
            "kimi"
        );
    }

    #[test]
    fn token_limit_field_swaps_only_on_the_engine_route_classes() {
        assert_eq!(
            chat_token_limit_field(ApiProvider::Minimax, "https://api.minimax.io", "MiniMax-M3"),
            "max_completion_tokens"
        );
        assert_eq!(
            chat_token_limit_field(
                ApiProvider::Minimax,
                "https://gateway.example/v1",
                "MiniMax-M3"
            ),
            "max_tokens"
        );
        assert_eq!(
            chat_token_limit_field(
                ApiProvider::Moonshot,
                "https://api.moonshot.cn/v1",
                "kimi-k2.6"
            ),
            "max_completion_tokens"
        );
        assert_eq!(
            chat_token_limit_field(
                ApiProvider::Moonshot,
                "https://api.kimi.com/coding/v1",
                "kimi-for-coding"
            ),
            "max_tokens"
        );
    }

    /// The official OpenAI picker's Responses route has no foundation provider
    /// identity; the aux lanes reclassify it to `Openai` for reasoning-family
    /// models exactly like review's `review_chat_wire_api`, so the token field
    /// swaps to `max_completion_tokens` on the same route review shapes.
    /// Non-family models on the slug keep the `Custom` shape (raw model +
    /// `max_tokens`).
    #[test]
    fn responses_route_provider_reclassifies_like_review_for_family_models() {
        assert_eq!(
            ApiProvider::parse(RESPONSES_ROUTE_PROVIDER),
            None,
            "foundation parse must not resolve the app-level Responses-route slug"
        );
        assert_eq!(
            api_provider_for_provider_string(RESPONSES_ROUTE_PROVIDER, "gpt-5.5"),
            ApiProvider::Openai
        );
        assert_eq!(
            chat_token_limit_field_for_provider_string(
                RESPONSES_ROUTE_PROVIDER,
                "https://api.openai.com/v1",
                "gpt-5.5"
            ),
            "max_completion_tokens"
        );
        // Canonical naming is behavior-neutral here: neither Openai nor Custom
        // has a canonical-table arm, so the stored id stays verbatim.
        assert_eq!(
            canonical_wire_model_for_provider_string(
                RESPONSES_ROUTE_PROVIDER,
                "https://api.openai.com/v1",
                "gpt-5.5"
            ),
            "gpt-5.5"
        );
        // A non-family model on the slug keeps the Custom fallback shape.
        assert_eq!(
            api_provider_for_provider_string(RESPONSES_ROUTE_PROVIDER, "gpt-4.1-mini"),
            ApiProvider::Custom
        );
        assert_eq!(
            chat_token_limit_field_for_provider_string(
                RESPONSES_ROUTE_PROVIDER,
                "https://api.openai.com/v1",
                "gpt-4.1-mini"
            ),
            "max_tokens"
        );
        // Other unknown slugs never reclassify, resolved identities are
        // unaffected, and the condition mirrors review's exact triple.
        assert_eq!(
            api_provider_for_provider_string("my_custom_gateway", "gpt-5.5"),
            ApiProvider::Custom
        );
        assert_eq!(
            api_provider_for_provider_string("openai", "gpt-5.5"),
            ApiProvider::Openai
        );
    }

    /// Element-wise parity pin against the foundation's public constants
    /// (CodeWhale crates/tui/src/config/models.rs, glob-re-exported at
    /// crates/tui/src/config.rs:41). The JS cross-language guard reads these
    /// literals from this file, so drift between the mirror rosters and the
    /// foundation constants must fail here first. The foundation's
    /// `MOONSHOT_DIRECT_PLATFORM_MODELS` roster is `pub(crate)`
    /// (crates/tui/src/config.rs:10918) and unreachable, so the direct
    /// Moonshot swap roster is pinned against the public per-id constants
    /// instead (the two K3.1 spellings via the pub K31 constants).
    #[test]
    fn k31_and_direct_moonshot_rosters_equal_foundation_constants() {
        assert_eq!(
            KIMI_CODE_K31_MODELS,
            deepseek_tui::config::KIMI_CODE_K31_MODELS
        );
        assert_eq!(
            MOONSHOT_K31_MODELS,
            deepseek_tui::config::MOONSHOT_KIMI_K31_MODELS
        );
        assert_eq!(
            DIRECT_MOONSHOT_SUPPORTED_MODELS,
            [
                deepseek_tui::config::MOONSHOT_KIMI_K3_MODEL,
                deepseek_tui::config::MOONSHOT_KIMI_K2_6_MODEL,
                deepseek_tui::config::MOONSHOT_KIMI_K2_7_CODE_MODEL,
                deepseek_tui::config::MOONSHOT_KIMI_K2_7_CODE_HIGHSPEED_MODEL,
                deepseek_tui::config::MOONSHOT_KIMI_K31_PRO_MODEL,
                deepseek_tui::config::MOONSHOT_KIMI_K31_PRO_HIGHSPEED_MODEL,
            ]
        );
    }
}
