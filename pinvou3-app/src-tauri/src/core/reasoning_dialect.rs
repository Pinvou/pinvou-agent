//! 共享的推理 dialect 检测。
//!
//! Wave 3 合并：review 与 memory 此前各维护一份 reasoning-dialect 检测，
//! 行为不等价（review 7 厂商簇 + 剥 `/v1`，memory 仅 2 簇 + model 回退）。
//! 用户决策：以 review 覆盖面为准修正 memory 缺口。
//!
//! 此模块提供：
//! - [`ReasoningDialect`]：统一的 dialect 枚举（含仅由 preset/provider 判定的
//!   `VllmChatTemplate` 变体）
//! - [`reasoning_dialect_from_base_url`]：URL host 结构化嗅探（7 厂商簇；
//!   忽略 scheme/port/userinfo/path/query，不做子串匹配）
//! - [`kimi_supports_disabled_thinking`]：Kimi 模型门控
//! - [`apply_reasoning_dialect_controls`]：按 dialect 写入请求体的共享 match
//!
//! feature wrapper（`memory_review_reasoning_dialect`，memory/voice 线）仍保留
//! 自己的 preset 分发逻辑，URL 回退统一委托此模块。品悟审查线自 2026-11-06 起
//! 改走 `features/review` 的 `apply_review_thinking_controls`（永不关闭口径），
//! 不再经本模块。

use serde_json::{Value, json};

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
/// Direct kimi-k2.5 / kimi-k2.6（含日期子串）与 Kimi Code 会员别名（trim 后精确
/// 匹配 kimi-for-coding / kimi-for-coding-highspeed）支持；thinking 变体、k2.7
/// 家族、direct kimi-k3 与 K3.1 常思考家族不支持。会员 `k3` / `k3-256k` 在精确
/// Kimi Code 路由上的引擎 `off` 由厂商路由到非思考 K2.8 Preview，但本函数对
/// `k3` 仍保持保守排除（不在此放宽）。
pub fn kimi_supports_disabled_thinking(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    let is_membership_alias = model == "kimi-for-coding" || model == "kimi-for-coding-highspeed";
    // Direct kimi-k2.5/k2.6 and the exact Kimi Code membership aliases
    // (kimi-for-coding / kimi-for-coding-highspeed, which the Kimi Code
    // model table routes to K2.8 Preview without thinking when disabled).
    // `thinking` variants and the fixed-thinking k2.7 family stay excluded.
    (model.contains("kimi-k2.5") || model.contains("kimi-k2.6") || is_membership_alias)
        && !model.contains("thinking")
        && !model.contains("k2.7")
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

/// 从 base_url 嗅探 reasoning dialect（OpenAI-compatible 回退路径）。
///
/// 结构化解析 URL host（大小写折叠、忽略 port/userinfo/path/query）并按
/// 精确 host 或子域匹配；不做整串子串嗅探，lookalike 主机/路径片段不会命中。
/// 覆盖 7 个厂商簇：deepseek、dashscope(qwen)、moonshot/kimi、volces/doubao、
/// minimax、bigmodel/glm/z.ai、xiaomimimo(mimo)。
pub fn reasoning_dialect_from_base_url(base_url: &str, model: &str) -> ReasoningDialect {
    // api.deepseeki.com used to be sniffed alongside the official domain; it
    // was removed on 2026-09-11: the official documentation never listed the
    // domain, and the community reported it as a non-resolvable unofficial
    // domain (deepseek-ai/awesome-deepseek-agent#311),
    // so it must no longer force thinking off the way the official DeepSeek
    // endpoint does.
    if base_url_host_matches(base_url, &["api.deepseek.com"]) {
        ReasoningDialect::ThinkingDisabled
    } else if base_url_host_matches(base_url, &["dashscope.aliyuncs.com"]) {
        ReasoningDialect::QwenEnableThinking
    } else if base_url_host_matches(
        base_url,
        &["moonshot.cn", "moonshot.ai", "api.kimi.com", "api.kimi.ai"],
    ) {
        if kimi_supports_disabled_thinking(model) {
            ReasoningDialect::ThinkingDisabled
        } else {
            ReasoningDialect::None
        }
    } else if base_url_host_matches(
        base_url,
        &[
            "volces.com",
            "cn-volces.com",
            "volcengine.com",
            "volcengine.cn",
            "byteplus.com",
        ],
    ) {
        ReasoningDialect::ThinkingDisabled
    } else if base_url_host_matches(base_url, &["minimax.chat", "minimaxi.com"]) {
        ReasoningDialect::Minimax
    } else if base_url_host_matches(base_url, &["bigmodel.cn", "z.ai"]) {
        ReasoningDialect::ThinkingDisabled
    } else if base_url_host_matches(base_url, &["xiaomimimo.com"]) {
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
            reasoning_dialect_from_base_url("https://api.minimax.chat/v1", ""),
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
            "https://api.kimi.ai/coding/v1/chat/completions",
            "https://api.moonshot.ai/v1",
            "https://api.moonshot.cn/v1",
            "https://api.moonshot.ai",
            "https://api.moonshot.cn//",
            "https://moonshot.cn",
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
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.moonshot.cn./v1", "kimi-for-coding"),
            ReasoningDialect::ThinkingDisabled
        );
        assert_eq!(
            reasoning_dialect_from_base_url("https://api.kimi.ai./coding/v1", "kimi-for-coding"),
            ReasoningDialect::ThinkingDisabled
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
}
