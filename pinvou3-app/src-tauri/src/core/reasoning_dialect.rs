//! 共享的推理 dialect 检测。
//!
//! Wave 3 合并：review 与 memory 此前各维护一份 reasoning-dialect 检测，
//! 行为不等价（review 7 厂商簇 + 剥 `/v1`，memory 仅 2 簇 + model 回退）。
//! 用户决策：以 review 覆盖面为准修正 memory 缺口。
//!
//! 此模块提供：
//! - [`ReasoningDialect`]：统一的 dialect 枚举（含仅由 preset/provider 判定的
//!   `VllmChatTemplate` 变体）
//! - [`reasoning_dialect_from_base_url`]: structured URL host sniffing (7 vendor
//!   families; ignores scheme/port/userinfo/path/query, no substring matching)
//! - [`kimi_supports_disabled_thinking`]：Kimi 模型门控
//! - [`aux_reasoning_dialect`]: provider/preset → dialect dispatch shared by
//!   the memory-review and GUI/CLI voice lanes (provider identity wins over
//!   the preset; the fallback uniformly goes through URL/model sniffing);
//!   each lane keeps only request-body construction
//! - [`apply_reasoning_dialect_controls`]：按 dialect 写入请求体的共享 match
//!
//! Since 2026-11-06 the Pinvou review lane has gone through `features/review`'s
//! `apply_review_thinking_controls` (never-off semantics) instead of this
//! module.

use serde_json::{Value, json};

use crate::platform::prefs::ModelPreset;

/// 推理 dialect 枚举。
///
/// `None / ThinkingDisabled / QwenEnableThinking / Minimax` 可由
/// [`reasoning_dialect_from_base_url`] 从 URL 嗅探得出。
///
/// `VllmChatTemplate` 只能由调用方按 `provider`/`preset`（`vllm` / `tachyon` /
/// `LocalVllm`）判定，永远不来自 URL 嗅探；它留在统一枚举里是为了让
/// 各 feature 的 dispatch 直接返回本类型，免去各自的本地枚举与 `From` 转换。
/// Tachyon（驭光）的 off 开关与 vLLM 逐字节相同（`enable_thinking=false`），
/// 共用此变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningDialect {
    None,
    ThinkingDisabled,
    QwenEnableThinking,
    VllmChatTemplate,
    Minimax,
}

/// Kimi 模型是否支持 disabled thinking。
///
/// Supports direct kimi-k2.5 / kimi-k2.6 (including dated substrings) and Kimi
/// Code membership aliases (exact match after trim: kimi-for-coding /
/// kimi-for-coding-highspeed). Excludes `thinking` variants, the k2.7 family,
/// direct kimi-k3, and the always-thinking K3.1 family. For membership `k3` /
/// `k3-256k` on an exact Kimi Code route the engine's `off` is routed by the
/// vendor to non-thinking K2.8 Preview, but this function still conservatively
/// excludes `k3` (deliberately not widened here).
pub fn kimi_supports_disabled_thinking(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    let is_membership_alias = model == "kimi-for-coding" || model == "kimi-for-coding-highspeed";
    // Direct kimi-k2.5/k2.6 and the exact Kimi Code membership aliases:
    // kimi-for-coding (K2.8 Preview) and kimi-for-coding-highspeed (K2.7 Code
    // Highspeed, foundation chat.rs:661); both serve disabled requests.
    // `thinking` variants and the fixed-thinking k2.7 family stay excluded.
    (model.contains("kimi-k2.5") || model.contains("kimi-k2.6") || is_membership_alias)
        && !model.contains("thinking")
        && !model.contains("k2.7")
}

/// Route-aware variant for the preset-driven auxiliary lanes (memory review,
/// GUI/CLI voice). The membership aliases (`kimi-for-coding` /
/// `kimi-for-coding-highspeed`) are Kimi Code membership ids: they only carry
/// the disabled-thinking contract on the exact Kimi Code membership route
/// (mirroring foundation `is_moonshot_legacy_disableable_thinking_route`),
/// never on a direct Moonshot route, an arbitrary relay, or merely because
/// the record carries a Kimi/Moonshot preset. Direct `kimi-k2.5` /
/// `kimi-k2.6` keep their existing model-only contract.
pub fn kimi_supports_disabled_thinking_on_route(base_url: &str, model: &str) -> bool {
    let lowered = model.trim().to_ascii_lowercase();
    let is_membership_alias =
        lowered == "kimi-for-coding" || lowered == "kimi-for-coding-highspeed";
    if is_membership_alias {
        return crate::core::model_wire::is_exact_kimi_code_route(base_url);
    }
    kimi_supports_disabled_thinking(model)
}

/// Resolved auxiliary-lane provider family for the preset-vs-provider dispatch
/// (memory review, GUI/CLI voice). The bridge's `provider()` string wins over
/// the preset whenever it names a distinct vendor family; generic/ambiguous
/// strings return `None` so those lanes keep their legacy preset fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxProviderIdentity {
    Local,
    Deepseek,
    Moonshot,
    Qwen,
    Volcengine,
    Zai,
    XiaomiMimo,
    Minimax,
    /// Recognized provider identity without a dedicated auxiliary preset
    /// dialect (aggregators, native Messages providers, OpenAI/xAI, etc.).
    Other,
}

/// Maps a resolved provider slug to its auxiliary dispatch identity. Returns
/// `None` for ambiguous/generic slugs (`openai`, `openai_compatible`,
/// `custom`, empty) where callers keep preset fallback (`openai` is returned
/// by the bridge for Qwen/Gemini/OpenAI-compatible rows as well).
pub fn aux_provider_identity(provider: &str) -> Option<AuxProviderIdentity> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "vllm" | "tachyon" | "local_vllm" => Some(AuxProviderIdentity::Local),
        "deepseek" | "deepseek-cn" | "deepseek_china" | "deepseekcn" | "deepseek-anthropic" => {
            Some(AuxProviderIdentity::Deepseek)
        }
        "moonshot" | "kimi" | "moonshotai" | "moonshot-ai" | "kimi-code" => {
            Some(AuxProviderIdentity::Moonshot)
        }
        "qwen" => Some(AuxProviderIdentity::Qwen),
        "volcengine" | "doubao" => Some(AuxProviderIdentity::Volcengine),
        "zai" | "glm" | "zhipu" => Some(AuxProviderIdentity::Zai),
        "xiaomi-mimo" | "mimo" | "xiaomi" => Some(AuxProviderIdentity::XiaomiMimo),
        "minimax" | "minimax-anthropic" => Some(AuxProviderIdentity::Minimax),
        "openrouter" | "orcarouter" | "novita" | "together" | "siliconflow" | "siliconflow-cn"
        | "arcee" | "fireworks" | "deepinfra" | "nvidia-nim" | "openai-codex" | "xai"
        | "google" | "ollama" | "ollama-cloud" | "anthropic" | "gemini" => {
            Some(AuxProviderIdentity::Other)
        }
        _ => None,
    }
}

/// Whether the provider string is a generic/ambiguous placeholder whose lane
/// should still use preset fallback (`openai_compatible` in tests/legacy rows,
/// empty or literal custom). A real `openai` identity is deliberately not
/// generic: provider identity wins when the user stamped a non-Kimi vendor on
/// a Kimi preset row.
pub fn aux_provider_is_generic(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "" | "openai_compatible" | "openai-compatible" | "custom"
    )
}

/// Shared URL-sniff plus model-name fallback used by the memory-review and GUI
/// voice lanes when no deterministic provider/preset arm applies.
pub fn reasoning_dialect_from_url_or_model(base_url: &str, model: &str) -> ReasoningDialect {
    let dialect = reasoning_dialect_from_base_url(base_url, model);
    if matches!(dialect, ReasoningDialect::None) {
        let lower = model.to_ascii_lowercase();
        if lower.contains("qwen") {
            return ReasoningDialect::QwenEnableThinking;
        }
        if lower.contains("deepseek") {
            return ReasoningDialect::ThinkingDisabled;
        }
    }
    dialect
}

/// Shared provider/preset → dialect choice for the preset-driven auxiliary
/// lanes (memory review, GUI/CLI voice): the resolved provider identity
/// ([`aux_provider_identity`]) wins over the preset whenever it names a
/// distinct vendor family (mirrors the JS/prefs resolver order); generic or
/// ambiguous slugs return `None` from identity resolution and keep the legacy
/// preset fallback, and no deterministic arm applies falls through to
/// [`reasoning_dialect_from_url_or_model`]. Request construction stays with
/// each caller via [`apply_reasoning_dialect_controls`].
pub fn aux_reasoning_dialect(
    preset: ModelPreset,
    provider: &str,
    base_url: &str,
    model: &str,
) -> ReasoningDialect {
    let identity = aux_provider_identity(provider);
    if identity == Some(AuxProviderIdentity::Local)
        || (identity.is_none() && preset == ModelPreset::LocalVllm)
    {
        return ReasoningDialect::VllmChatTemplate;
    }
    if identity == Some(AuxProviderIdentity::Deepseek)
        || (identity.is_none() && preset == ModelPreset::Deepseek)
    {
        return ReasoningDialect::ThinkingDisabled;
    }
    let kimi_dialect = || {
        if kimi_supports_disabled_thinking_on_route(base_url, model) {
            ReasoningDialect::ThinkingDisabled
        } else {
            ReasoningDialect::None
        }
    };
    match identity {
        // Provider identity wins over the preset: an openrouter vendor stamp
        // on a Kimi preset row must not receive Moonshot controls.
        Some(AuxProviderIdentity::Moonshot) => return kimi_dialect(),
        Some(AuxProviderIdentity::Qwen) => return ReasoningDialect::QwenEnableThinking,
        Some(
            AuxProviderIdentity::Volcengine
            | AuxProviderIdentity::Zai
            | AuxProviderIdentity::XiaomiMimo,
        ) => {
            return ReasoningDialect::ThinkingDisabled;
        }
        Some(AuxProviderIdentity::Minimax) => return ReasoningDialect::Minimax,
        Some(AuxProviderIdentity::Other) => {
            return reasoning_dialect_from_url_or_model(base_url, model);
        }
        Some(AuxProviderIdentity::Local | AuxProviderIdentity::Deepseek) | None => {}
    }
    match preset {
        ModelPreset::Kimi if aux_provider_is_generic(provider) => kimi_dialect(),
        // A concrete non-Moonshot identity such as `openai` wins over the
        // preset and falls through to URL/model sniffing instead.
        ModelPreset::Kimi => reasoning_dialect_from_url_or_model(base_url, model),
        ModelPreset::Qwen => ReasoningDialect::QwenEnableThinking,
        ModelPreset::Doubao | ModelPreset::Glm | ModelPreset::Mimo => {
            ReasoningDialect::ThinkingDisabled
        }
        ModelPreset::Minimax => ReasoningDialect::Minimax,
        // LocalVllm / Deepseek never reach this fallback (both presets are
        // intercepted by the preceding provider/preset checks).
        _ => reasoning_dialect_from_url_or_model(base_url, model),
    }
}

/// Extracts the ASCII-lowercased host from a base URL structurally.
///
/// Path, query, fragment, userinfo, and port never participate in the match:
/// `https://api.kimi.ai.evil.com/...`, `https://api.kimi.ai@evil.example/...`,
/// and `https://evil.example/api.kimi.ai/...` all resolve to non-official hosts.
/// A single trailing root dot (FQDN root label) is stripped from the host.
fn base_url_host(base_url: &str) -> Option<String> {
    reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(|host| host.to_ascii_lowercase()))
        .map(|host| host.strip_suffix('.').unwrap_or(&host).to_string())
}

/// Whether the URL host is one of `domains` or a subdomain of one.
pub(crate) fn base_url_host_matches(base_url: &str, domains: &[&str]) -> bool {
    let Some(host) = base_url_host(base_url) else {
        return false;
    };
    domains.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Vendor host-family tables shared by the URL-sniff surfaces (this module's
/// dialect sniff and `features/review`'s route fallback). Keeping one table
/// per family prevents the two copies from drifting.
pub(crate) const DEEPSEEK_HOSTS: &[&str] = &["api.deepseek.com"];
pub(crate) const DASHSCOPE_HOSTS: &[&str] = &["dashscope.aliyuncs.com"];
pub(crate) const KIMI_HOSTS: &[&str] =
    &["moonshot.cn", "moonshot.ai", "api.kimi.com", "api.kimi.ai"];
pub(crate) const VOLCENGINE_HOSTS: &[&str] = &[
    "volces.com",
    "cn-volces.com",
    "volcengine.com",
    "volcengine.cn",
    "byteplus.com",
];
pub(crate) const ZAI_HOSTS: &[&str] = &["bigmodel.cn", "z.ai"];
pub(crate) const XIAOMI_MIMO_HOSTS: &[&str] = &["xiaomimimo.com"];

/// Whether the host is one of the official MiniMax API authorities (foundation
/// `MINIMAX_OFFICIAL_AUTHORITIES`: `api.minimax.io` / `api.minimaxi.com`, plus
/// subdomains). The deprecated `minimax.chat` host is migrated on prefs load
/// and is no longer part of the official sniff set.
pub(crate) fn minimax_host_matches(base_url: &str) -> bool {
    base_url_host_matches(
        base_url,
        codewhale_config::provider::MINIMAX_OFFICIAL_AUTHORITIES,
    )
}

/// Sniffs the reasoning dialect from base_url (OpenAI-compatible fallback path).
///
/// Parses the URL host structurally (case-folded, ignoring port/userinfo/path/
/// query) and matches an exact host or subdomain; never substring-matches the
/// whole string, so lookalike hosts and path fragments do not match. Covers 7
/// vendor families: deepseek, dashscope(qwen), moonshot/kimi, volces/doubao,
/// minimax, bigmodel/glm/z.ai, xiaomimimo(mimo).
pub fn reasoning_dialect_from_base_url(base_url: &str, model: &str) -> ReasoningDialect {
    // api.deepseeki.com used to be sniffed alongside the official domain; it
    // was removed on 2026-09-11: the official documentation never listed the
    // domain, and the community reported it as a non-resolvable unofficial
    // domain (deepseek-ai/awesome-deepseek-agent#311),
    // so it must no longer force thinking off the way the official DeepSeek
    // endpoint does.
    if base_url_host_matches(base_url, DEEPSEEK_HOSTS) {
        ReasoningDialect::ThinkingDisabled
    } else if base_url_host_matches(base_url, DASHSCOPE_HOSTS) {
        ReasoningDialect::QwenEnableThinking
    } else if base_url_host_matches(base_url, KIMI_HOSTS) {
        // Route-gated like the preset-driven lanes: the membership aliases
        // (`kimi-for-coding` / `kimi-for-coding-highspeed`) only carry the
        // disabled-thinking contract on the exact Kimi Code membership route,
        // never on a direct Moonshot host or a neighboring Kimi-hosted path.
        if kimi_supports_disabled_thinking_on_route(base_url, model) {
            ReasoningDialect::ThinkingDisabled
        } else {
            ReasoningDialect::None
        }
    } else if base_url_host_matches(base_url, VOLCENGINE_HOSTS) {
        ReasoningDialect::ThinkingDisabled
    } else if minimax_host_matches(base_url) {
        ReasoningDialect::Minimax
    } else if base_url_host_matches(base_url, ZAI_HOSTS) {
        ReasoningDialect::ThinkingDisabled
    } else if base_url_host_matches(base_url, XIAOMI_MIMO_HOSTS) {
        ReasoningDialect::ThinkingDisabled
    } else {
        ReasoningDialect::None
    }
}

/// 按 dialect 把推理控制字段写进 OpenAI 兼容 chat/completions 请求体。
///
/// review 与 memory 此前各维护一份字节等价的 match（仅枚举名不同），现统一至此；
/// 各 feature 先经自己的 preset dispatch 判定 dialect，再调用本函数落盘请求体。
pub fn apply_reasoning_dialect_controls(body: &mut Value, dialect: ReasoningDialect) {
    match dialect {
        ReasoningDialect::ThinkingDisabled => {
            body["thinking"] = json!({ "type": "disabled" });
        }
        ReasoningDialect::QwenEnableThinking => {
            body["enable_thinking"] = json!(false);
        }
        ReasoningDialect::VllmChatTemplate => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
        }
        ReasoningDialect::Minimax => {
            body["thinking"] = json!({ "type": "disabled" });
            body["reasoning_split"] = json!(true);
        }
        ReasoningDialect::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The aux one-shot body builders pin "no sampling parameters" at
    /// construction; this pins the post-builder mutator. Dialect controls
    /// only ever add thinking-related fields — a future vendor control must
    /// not sneak a sampling parameter back into an aux body after the
    /// builder runs, where no body-level pin would see it.
    #[test]
    fn reasoning_controls_never_write_sampling_parameters() {
        let source = include_str!("reasoning_dialect.rs");
        let start = source
            .find("pub fn apply_reasoning_dialect_controls")
            .expect("applier definition present");
        let region = &source[start
            ..source[start..]
                .find("#[cfg(test)]")
                .expect("test module present")
                + start];
        assert!(
            !region.contains("\"temperature\""),
            "reasoning dialect controls must not write a temperature field"
        );
        assert!(
            !region.contains("\"top_p\""),
            "reasoning dialect controls must not write a top_p field"
        );
    }

    #[test]
    fn deepseek_strips_v1_suffix() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.deepseek.com/v1", ""),
            ReasoningDialect::ThinkingDisabled
        );
    }

    #[test]
    fn deepseeki_unofficial_domain_is_not_detected() {
        // api.deepseeki.com is an unofficial domain (never listed in the
        // official documentation; sniffing removed on 2026-09-11): it must no
        // longer return ThinkingDisabled as the official DeepSeek endpoint
        // would; fall through to None so the model default applies.
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.deepseeki.com/chat/completions", ""),
            ReasoningDialect::None
        );
    }

    #[test]
    fn qwen_dashscope_detected() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://dashscope.aliyuncs.com", ""),
            ReasoningDialect::QwenEnableThinking
        );
    }

    #[test]
    fn moonshot_kimi_k26_supports_disabled() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://moonshot.cn", "kimi-k2.6"),
            ReasoningDialect::ThinkingDisabled
        );
    }

    #[test]
    fn moonshot_kimi_k27_does_not_support() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://moonshot.cn", "kimi-k2.7"),
            ReasoningDialect::None
        );
    }

    #[test]
    fn doubao_volcengine_detected() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://ark.volces.com/api/v3", ""),
            ReasoningDialect::ThinkingDisabled
        );
    }

    #[test]
    fn minimax_detected() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.minimax.io/v1", ""),
            ReasoningDialect::Minimax
        );
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.minimaxi.com/v1", ""),
            ReasoningDialect::Minimax
        );
    }

    #[test]
    fn glm_bigmodel_detected() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://open.bigmodel.cn", ""),
            ReasoningDialect::ThinkingDisabled
        );
    }

    #[test]
    fn mimo_xiaomimimo_detected() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.xiaomimimo.com", ""),
            ReasoningDialect::ThinkingDisabled
        );
    }

    #[test]
    fn unknown_url_returns_none() {
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.openai.com", ""),
            ReasoningDialect::None
        );
    }

    #[test]
    fn kimi_thinking_variant_excluded() {
        assert!(!kimi_supports_disabled_thinking("kimi-k2.6-thinking"));
        assert!(!kimi_supports_disabled_thinking("kimi-k2.7"));
        assert!(!kimi_supports_disabled_thinking("kimi-for-coding-thinking"));
    }

    #[test]
    fn kimi_membership_aliases_and_hosts_support_disabled_thinking() {
        for model in [
            "kimi-for-coding",
            "kimi-for-coding-highspeed",
            "KIMI-FOR-CODING",
        ] {
            assert!(
                kimi_supports_disabled_thinking(model),
                "{model} must route disabled-thinking aux requests to K2.8 Preview"
            );
        }
        for base in [
            "https://api.kimi.com/coding/v1",
            "https://api.kimi.ai/coding/v1",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, "kimi-for-coding"),
                ReasoningDialect::ThinkingDisabled,
                "{base} must disable thinking for membership aliases"
            );
            assert_eq!(
                reasoning_dialect_from_base_url(base, "k3"),
                ReasoningDialect::None,
                "{base}: direct kimi-k3 and K3.1 are always-thinking; membership k3/k3-256k route engine off to non-thinking K2.8 Preview, conservatively excluded here"
            );
        }
        // Route-gated like the preset-driven lanes: direct Moonshot hosts and
        // neighboring Kimi-hosted paths must not disable thinking for
        // membership ids through the URL-sniff fallback (those ids only carry
        // the contract on the exact Kimi Code membership route; the same gate
        // `kimi_supports_disabled_thinking_on_route` applies).
        for base in [
            "https://api.moonshot.ai/v1",
            "https://api.moonshot.cn/v1",
            "https://api.moonshot.ai",
            "https://api.moonshot.cn//",
            "https://moonshot.cn",
            "https://api.kimi.ai/coding/v1/chat/completions",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, "kimi-for-coding"),
                ReasoningDialect::None,
                "{base}: membership aliases must not disable thinking off the exact Kimi Code route"
            );
            assert_eq!(
                reasoning_dialect_from_base_url(base, "k3"),
                ReasoningDialect::None,
                "{base}: always-thinking k3 must not disable"
            );
        }
    }

    #[test]
    fn kimi_membership_alias_disable_is_route_gated_for_preset_lanes() {
        for base in [
            "https://api.kimi.com/coding/v1",
            "https://api.kimi.ai/coding/v1",
        ] {
            for model in ["kimi-for-coding", "kimi-for-coding-highspeed"] {
                assert!(
                    kimi_supports_disabled_thinking_on_route(base, model),
                    "{model} @ {base} is on the exact Kimi Code membership route"
                );
            }
        }
        for base in [
            "https://relay.example/v1",
            "https://api.kimi.ai.evil.example/coding/v1",
            "https://api.moonshot.ai.evil.example/v1",
            "http://api.moonshot.ai/v1",
            "https://api.moonshot.ai:443/v1",
            // Foundation allows membership aliases only on the exact Kimi Code
            // route; the direct Moonshot platform route rejects these ids.
            "https://api.moonshot.ai/v1",
            "https://api.moonshot.ai",
            "https://api.moonshot.cn",
        ] {
            for model in ["kimi-for-coding", "kimi-for-coding-highspeed"] {
                assert!(
                    !kimi_supports_disabled_thinking_on_route(base, model),
                    "{model} @ {base} must not disable thinking outside the exact Kimi Code route"
                );
            }
        }
        // Direct k2.5/k2.6 keep their model-only contract.
        assert!(kimi_supports_disabled_thinking_on_route(
            "https://relay.example/v1",
            "kimi-k2.6"
        ));
    }

    #[test]
    fn aux_provider_identity_maps_bridge_slugs_and_keeps_generic_fallback() {
        assert_eq!(
            aux_provider_identity("moonshot"),
            Some(AuxProviderIdentity::Moonshot)
        );
        assert_eq!(
            aux_provider_identity("kimi"),
            Some(AuxProviderIdentity::Moonshot)
        );
        assert_eq!(
            aux_provider_identity("openrouter"),
            Some(AuxProviderIdentity::Other)
        );
        assert_eq!(aux_provider_identity("openai"), None);
        assert!(aux_provider_is_generic("openai_compatible"));
        assert!(!aux_provider_is_generic("openrouter"));
        assert!(!aux_provider_is_generic("openai"));
        assert_eq!(
            reasoning_dialect_from_url_or_model("https://example.invalid/v1", "qwen3-32b"),
            ReasoningDialect::QwenEnableThinking
        );
        assert_eq!(
            reasoning_dialect_from_url_or_model("https://api.deepseek.com/v1", "qwen3-32b"),
            ReasoningDialect::ThinkingDisabled
        );
    }

    /// Pins the shared provider/preset → dialect dispatch shared by the
    /// memory-review and GUI/CLI voice lanes (previously two near-verbatim
    /// cascades in `features/memory/llm_review.rs` and
    /// `app/commands/voice.rs`): identity precedence over the preset, the
    /// LocalVllm/Deepseek preset interception, and the preset fallback arms.
    #[test]
    fn aux_reasoning_dialect_identity_precedence_and_preset_arms() {
        // Preset interception for generic/ambiguous providers.
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::LocalVllm,
                "openai",
                "https://example.invalid",
                ""
            ),
            ReasoningDialect::VllmChatTemplate
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::Deepseek,
                "openai",
                "https://example.invalid",
                ""
            ),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            aux_reasoning_dialect(ModelPreset::Qwen, "openai", "https://example.invalid", ""),
            ReasoningDialect::QwenEnableThinking
        );
        for preset in [ModelPreset::Doubao, ModelPreset::Glm, ModelPreset::Mimo] {
            assert_eq!(
                aux_reasoning_dialect(preset, "openai", "https://example.invalid", ""),
                ReasoningDialect::ThinkingDisabled,
                "{preset:?} preset must disable thinking"
            );
        }
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::Minimax,
                "openai",
                "https://example.invalid",
                ""
            ),
            ReasoningDialect::Minimax
        );
        // Provider identity wins over a conflicting preset.
        assert_eq!(
            aux_reasoning_dialect(ModelPreset::Kimi, "vllm", "https://example.invalid", ""),
            ReasoningDialect::VllmChatTemplate
        );
        assert_eq!(
            aux_reasoning_dialect(ModelPreset::Kimi, "deepseek", "https://example.invalid", ""),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "qwen",
                "https://example.invalid",
                ""
            ),
            ReasoningDialect::QwenEnableThinking
        );
        for provider in [
            "volcengine",
            "doubao",
            "zai",
            "glm",
            "zhipu",
            "xiaomi-mimo",
            "mimo",
        ] {
            assert_eq!(
                aux_reasoning_dialect(
                    ModelPreset::OpenaiCompatible,
                    provider,
                    "https://example.invalid",
                    ""
                ),
                ReasoningDialect::ThinkingDisabled,
                "{provider} identity must disable thinking"
            );
        }
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "minimax",
                "https://example.invalid",
                ""
            ),
            ReasoningDialect::Minimax
        );
        // Moonshot identity routes through the route-gated Kimi gate: direct
        // k2.6 disables on any route, the k2.7 family never does.
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "moonshot",
                "https://example.invalid",
                "kimi-k2.6"
            ),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "moonshot",
                "https://example.invalid",
                "kimi-k2.7"
            ),
            ReasoningDialect::None
        );
    }

    #[test]
    fn kimi_membership_alias_matching_is_exact_and_trimmed() {
        for model in [
            "kimi-for-coding",
            " kimi-for-coding ",
            "KIMI-FOR-CODING-HIGHSPEED",
            "kimi-for-coding-highspeed",
        ] {
            assert!(
                kimi_supports_disabled_thinking(model),
                "{model:?} must support disabled thinking"
            );
        }
        for model in [
            "kimi-for-coding-foo",
            "foo-kimi-for-coding",
            "kimi-for-coding-highspeed-2",
            "foo-kimi-for-coding-highspeed",
        ] {
            assert!(
                !kimi_supports_disabled_thinking(model),
                "{model:?} must not match membership aliases by substring"
            );
        }
    }

    #[test]
    fn base_url_host_strips_single_root_dot_only() {
        assert_eq!(
            base_url_host("https://api.moonshot.cn./v1").as_deref(),
            Some("api.moonshot.cn")
        );
        assert!(base_url_host_matches(
            "https://api.moonshot.cn./v1",
            &["moonshot.cn"]
        ));
        // The root-dot host still sniffs as the Kimi family (model-only
        // contract applies), but the membership alias is route-gated: the
        // root-dot authority is not an exact first-party route, so it must not
        // disable thinking.
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.moonshot.cn./v1", "kimi-k2.6"),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.moonshot.cn./v1", "kimi-for-coding"),
            ReasoningDialect::None
        );
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.kimi.ai./coding/v1", "kimi-k2.6"),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.kimi.ai./coding/v1", "kimi-for-coding"),
            ReasoningDialect::None
        );
        assert_eq!(
            base_url_host("https://api.moonshot.cn../v1").as_deref(),
            Some("api.moonshot.cn.")
        );
        assert!(!base_url_host_matches(
            "https://api.moonshot.cn../v1",
            &["moonshot.cn"]
        ));
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.moonshot.cn../v1", "kimi-for-coding"),
            ReasoningDialect::None
        );
    }

    #[test]
    fn kimi_lookalike_hosts_and_path_fragments_are_not_detected() {
        for base in [
            "https://api.kimi.ai.evil.example/coding/v1",
            "https://api.kimi.com.evil.example/coding/v1",
            "https://api.kimi.ai@evil.example/coding/v1",
            "https://api.kimi.com@evil.example/coding/v1",
            "https://evil.example/api.kimi.ai/coding/v1",
            "https://evil.example/api.kimi.com/coding/v1",
            "https://api.moonshot.ai.evil.example/v1",
            "https://api.moonshot.cn.evil.example/v1",
            "https://api.moonshot.ai@evil.example/v1",
            "https://evil.example/moonshot.ai/v1",
            "https://relay.example/moonshot.cn/kimi-for-coding",
            "https://moonshot.cn.evil.example",
            "not a url",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, "kimi-for-coding"),
                ReasoningDialect::None,
                "{base} must not be sniffed as an official Kimi/Moonshot route"
            );
        }
    }

    #[test]
    fn other_vendor_lookalike_hosts_are_not_detected() {
        // DeepSeek
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.deepseek.com/v1", ""),
            ReasoningDialect::ThinkingDisabled
        );
        for base in [
            "https://api.deepseek.com.evil.example/v1",
            "https://evil.example/api.deepseek.com/v1",
            "https://api.deepseek.com@evil.example/v1",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "DeepSeek lookalike {base} must not sniff"
            );
        }

        // DashScope
        assert_eq!(
            reasoning_dialect_from_base_url(
                "https://dashscope.aliyuncs.com/compatible-mode/v1",
                ""
            ),
            ReasoningDialect::QwenEnableThinking
        );
        for base in [
            "https://dashscope.aliyuncs.com.evil.example/compatible-mode/v1",
            "https://evil.example/dashscope.aliyuncs.com/compatible-mode/v1",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "dashscope lookalike {base} must not sniff"
            );
        }

        // Volcengine / Doubao: all five configured domain families match, while
        // arbitrary substring hosts such as my-volcengine-proxy.local no longer
        // match — that narrowing away from `contains` is intended hardening.
        for base in [
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://ark.cn-volces.com/api/v3",
            "https://ark.volcengine.com/api/v3",
            "https://ark.volcengine.cn/api/v3",
            "https://ark.byteplus.com/api/v3",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::ThinkingDisabled,
                "listed Volcengine domain {base} must match"
            );
        }
        for base in [
            "https://ark.volces.com.evil.example/api/v3",
            "https://evil.example/volces.com/api/v3",
            "https://my-volcengine-proxy.local/api/v3",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "Volcengine lookalike {base} must not sniff"
            );
        }

        // z.ai / bigmodel
        for base in [
            "https://open.bigmodel.cn/api/paas/v4",
            "https://api.z.ai/api/paas/v4",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::ThinkingDisabled,
                "listed GLM domain {base} must match"
            );
        }
        for base in [
            "https://open.bigmodel.cn.evil.example/api/paas/v4",
            "https://api.z.ai.evil.example/api/paas/v4",
            "https://evil.example/api.z.ai/api/paas/v4",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "z.ai/bigmodel lookalike {base} must not sniff"
            );
        }

        // Xiaomi Mimo
        for base in [
            "https://api.xiaomimimo.com.evil.example/v1",
            "https://evil.example/xiaomimimo.com/v1",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "Mimo lookalike {base} must not sniff"
            );
        }

        // MiniMax
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.minimaxi.com/v1", ""),
            ReasoningDialect::Minimax
        );
        for base in [
            "https://api.minimaxi.com.evil.example/v1",
            "https://api.minimax.io.evil.example/v1",
            "https://api.minimax.chat/v1",
            "https://evil.example/minimaxi.com/v1",
        ] {
            assert_eq!(
                reasoning_dialect_from_base_url(base, ""),
                ReasoningDialect::None,
                "MiniMax lookalike {base} must not sniff"
            );
        }
    }

    #[test]
    fn base_url_host_matches_port_userinfo_and_non_url_inputs() {
        // Port and userinfo never participate in host matching (documented on
        // base_url_host): explicit default :443 still matches the domain.
        assert!(base_url_host_matches(
            "https://api.moonshot.ai:443/v1",
            &["moonshot.ai"]
        ));
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.moonshot.ai:443/v1", "kimi-k2.6"),
            ReasoningDialect::ThinkingDisabled
        );
        assert!(base_url_host_matches(
            "https://user:pass@api.moonshot.ai:443/v1",
            &["moonshot.ai"]
        ));
        // IPv6 literal host is parsed structurally and never matches a domain.
        assert_eq!(
            base_url_host("https://[::1]:8080/v1").as_deref(),
            Some("[::1]")
        );
        assert!(!base_url_host_matches(
            "https://[::1]:8080/v1",
            &["moonshot.ai"]
        ));
        // Query-only and fragment-only strings are not parseable base URLs with
        // a host; query/fragment components on a valid URL are ignored.
        assert_eq!(base_url_host("?foo=bar").as_deref(), None);
        assert_eq!(base_url_host("#frag").as_deref(), None);
        assert!(!base_url_host_matches("?api.moonshot.ai", &["moonshot.ai"]));
        assert!(!base_url_host_matches("#api.moonshot.ai", &["moonshot.ai"]));
        assert!(base_url_host_matches(
            "https://api.moonshot.ai/v1?foo=bar#frag",
            &["moonshot.ai"]
        ));
    }
}
