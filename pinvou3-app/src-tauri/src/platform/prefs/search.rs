//! 搜索业务类型:引擎提供商枚举、凭据结构、搜索偏好。
//!
//! 自 prefs 模块抽离——这些类型自包含(不依赖 UserPrefs 的其他字段),
//! 独立成模块便于单测与按业务域聚合。`UserPrefs` 持有 [`SearchPrefs`]
//! 作为字段;凭证迁移逻辑(操作 `UserPrefs` 多个字段的 `impl UserPrefs`
//! 方法)仍留在 [`super::mod`],因它深度耦合 UserPrefs 内部状态。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::platform::credential_store::{
    CredentialEditAction, CredentialReference, CredentialState,
};

// 凭据状态机与 `SavedModel` 共用一份实现(见 super::CredentialStateOps)。
use super::{CredentialStateAccess, CredentialStateOps, sealed};

/// Search 后端选择。
/// - `Bing`(默认): HTML scrape,无需 key,但对中文长复合查询相关性差。
///   DDG 在 GFW 下 DNS 污染 + SNI 重置,完全不可达。底座默认已是
///   Firecrawl,但 bridge 构造 EngineConfig 时丢弃底座默认、显式注入
///   本枚举(forkguard_search_provider_translates_from_prefs 锁定),
///   对应用用户等效于默认 Bing。配置型 API 后端失败或返回空结果时,底座
///   直接 fallback 到无 key 的 Bing 尾链,不先依赖 GFW 下不可达的 DuckDuckGo。
/// - `Metaso` / `Bocha` / `Baidu`: 国内 AI 搜索 API,中文场景相关性远好于 Bing scrape。
///   Metaso 留空 key 走底座内置共享 key(~100 次/天);Bocha/Baidu 必须填 key。
/// - `Tavily`: 海外 agent 搜索 API(<https://app.tavily.com/> 拿 `tvly-` key,API 实际打
///   `api.tavily.com`)。结果是干净抽取的 content 而非 HTML scrape,质量好;但要稳定外网 +
///   自带额度,key 必填(留空底座直接报 "requires API key")。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum SearchProvider {
    #[default]
    Bing,
    Metaso,
    Bocha,
    Baidu,
    Tavily,
}

impl SearchProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            SearchProvider::Bing => "bing",
            SearchProvider::Metaso => "metaso",
            SearchProvider::Bocha => "bocha",
            SearchProvider::Baidu => "baidu",
            SearchProvider::Tavily => "tavily",
        }
    }

    pub fn supports_api_key(self) -> bool {
        !matches!(self, SearchProvider::Bing)
    }

    pub fn env_key_names(self) -> &'static [&'static str] {
        match self {
            SearchProvider::Metaso => &["METASO_API_KEY"],
            SearchProvider::Baidu => &["BAIDU_SEARCH_API_KEY"],
            SearchProvider::Bing | SearchProvider::Bocha | SearchProvider::Tavily => &[],
        }
    }

    pub fn credential_reference(self) -> CredentialReference {
        CredentialReference::for_search_provider(self.as_str())
    }
}

impl SearchCredential {
    /// The reference a REPLACE lane must write (round-51 review, aligned
    /// with the `models edit` rule): the STORED pointer when the record
    /// names one — a legacy record's live secret sits at the slot its
    /// `credential_ref` names, so capturing, overwriting, or rolling back
    /// at the synthesized deterministic slot would orphan the legacy
    /// secret and put the value where `resolve_search_key` does not look.
    /// Only a pointer in the search-credential service namespace is
    /// honored: a payload/web-patched/hand-edited reference aimed at
    /// another service's slot (e.g. a model or connector credential) must
    /// not redirect a search write, capture, or rollback there — those
    /// fall back to the provider's deterministic slot. Empty accounts are
    /// rejected outright; sibling-claimed accounts are rewritten to the
    /// provider's own canonical reference by `UserPrefs` load/transaction
    /// normalization before callers read `stored_reference`. A first key
    /// synthesizes the provider's deterministic slot.
    pub fn stored_reference(&self, provider: SearchProvider) -> Option<CredentialReference> {
        let expected = provider.credential_reference();
        self.credential_ref
            .as_ref()
            .filter(|reference| {
                reference.service == expected.service
                    && reference.version == expected.version
                    && !reference.account.is_empty()
            })
            .cloned()
    }

    pub fn replace_reference(&self, provider: SearchProvider) -> CredentialReference {
        self.stored_reference(provider)
            .unwrap_or_else(|| provider.credential_reference())
    }
}

pub(super) fn default_enabled_search_providers() -> Vec<SearchProvider> {
    vec![SearchProvider::Bing]
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SearchCredential {
    #[serde(default, skip_serializing)]
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<CredentialReference>,
    #[serde(default)]
    pub credential_state: crate::platform::credential_store::CredentialState,
    #[serde(default)]
    pub has_secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_action: Option<crate::platform::credential_store::CredentialEditAction>,
}

impl sealed::Sealed for SearchCredential {}

impl CredentialStateAccess for SearchCredential {
    fn api_key_mut(&mut self) -> &mut String {
        &mut self.api_key
    }
    fn credential_ref_mut(&mut self) -> &mut Option<CredentialReference> {
        &mut self.credential_ref
    }
    fn credential_state_mut(&mut self) -> &mut CredentialState {
        &mut self.credential_state
    }
    fn has_secret_mut(&mut self) -> &mut bool {
        &mut self.has_secret
    }
    fn credential_action_mut(&mut self) -> &mut Option<CredentialEditAction> {
        &mut self.credential_action
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SearchPrefs {
    pub provider: SearchProvider,
    #[serde(default = "default_enabled_search_providers")]
    pub enabled_providers: Vec<SearchProvider>,
    /// 当 `provider = Metaso` 时:None 走底座内置共享 key。
    /// 当 `provider = Bocha`/`Baidu` 时:None 会让 web_search 直接报错(必填)。
    #[serde(default, skip_serializing)]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<SearchProvider, SearchCredential>,
}

impl Default for SearchPrefs {
    fn default() -> Self {
        Self {
            provider: SearchProvider::Bing,
            enabled_providers: default_enabled_search_providers(),
            api_key: None,
            credentials: BTreeMap::new(),
        }
    }
}

impl SearchPrefs {
    /// Moves the legacy top-level `api_key` into the selected provider's
    /// credential entry as a Replace edit (single home shared by the
    /// plaintext migration and the GUI save capture). Returns true when a
    /// legacy field was present and sanitized (including the unsupported
    /// Bing case, where the field is dropped without creating an entry),
    /// matching the migration's `settings_sanitized` contract.
    pub fn promote_legacy_api_key(&mut self) -> bool {
        let Some(key) = self.normalized_api_key() else {
            return false;
        };
        if self.provider.supports_api_key() {
            let credential = self.credentials.entry(self.provider).or_default();
            credential.api_key = key;
            credential.credential_action = Some(CredentialEditAction::Replace);
        }
        self.api_key = None;
        true
    }

    /// Carries on-disk credential pointers into a replacement search
    /// snapshot before the save capture runs, and promotes any legacy
    /// top-level `api_key` into its Replace credential. The incoming
    /// payload's `credential_ref` is never trusted over the stored record:
    /// a stale or hand-built payload without the disk pointer must not
    /// re-point/orphan a legacy slot (a fresh provider synthesizes its
    /// deterministic slot). `stored.search` is the pre-replacement
    /// transaction snapshot.
    pub fn merge_stored_pointers_for_save(&mut self, stored: &SearchPrefs) {
        for (provider, credential) in self.credentials.iter_mut() {
            credential.credential_ref = stored
                .credentials
                .get(provider)
                .and_then(|stored| stored.stored_reference(*provider));
        }
        if let Some(key) = self.normalized_api_key() {
            if self.provider.supports_api_key() {
                let provider = self.provider;
                let stored_pointer = stored
                    .credentials
                    .get(&provider)
                    .and_then(|stored| stored.stored_reference(provider));
                let credential = self.credentials.entry(provider).or_default();
                credential.api_key = key;
                credential.credential_action = Some(CredentialEditAction::Replace);
                credential.credential_ref = stored_pointer;
            }
            self.api_key = None;
        }
    }

    /// 传给底座前归一化 key。
    ///
    /// 空字符串如果透传成 `Some("")`,部分搜索 API 会返回 HTTP 200 + 业务错误体,
    /// 底座旧版本可能误解析成 `No results found`。这里统一把空白 key 当未配置。
    pub fn normalized_api_key(&self) -> Option<String> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(ToString::to_string)
    }

    /// Fold the legacy top-level `api_key` wire field into the active
    /// provider's `credentials` entry as a Replace (mirroring the late
    /// `prepare_prefs_for_save` conversion) and clear the top-level field
    /// before credential capture/sanitization runs. An explicit map entry
    /// for that provider is therefore replaced by the legacy top-level key
    /// under the same Replace action the late migration would apply.
    pub fn promote_legacy_top_level_api_key(&mut self) {
        let key = self.normalized_api_key();
        if let Some(key) = key {
            if self.provider.supports_api_key() {
                let credential = self
                    .credentials
                    .entry(self.provider)
                    .or_insert_with(SearchCredential::default);
                credential.api_key = key;
                credential.credential_action = Some(CredentialEditAction::Replace);
            }
        }
        self.api_key = None;
    }

    pub fn normalize(&mut self) {
        self.api_key = None;
        if self.enabled_providers.is_empty() {
            self.enabled_providers.push(SearchProvider::Bing);
        }
        if !self.enabled_providers.contains(&SearchProvider::Bing) {
            self.enabled_providers.insert(0, SearchProvider::Bing);
        }
        if !self.enabled_providers.contains(&self.provider) {
            self.enabled_providers.push(self.provider);
        }
        self.enabled_providers.sort();
        self.enabled_providers.dedup();
        self.credentials
            .retain(|_, credential| credential.has_secret || credential.credential_ref.is_some());
        for credential in self.credentials.values_mut() {
            credential.clear_plaintext_key();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_reference_honors_only_search_service_pointers() {
        let provider = SearchProvider::Tavily;
        let legacy = CredentialReference {
            service: provider.credential_reference().service,
            account: "legacy:tavily".to_owned(),
            version: 1,
        };
        let credential = SearchCredential {
            credential_ref: Some(legacy.clone()),
            ..Default::default()
        };
        assert_eq!(credential.replace_reference(provider), legacy);

        let foreign = CredentialReference::for_model("m1");
        let credential = SearchCredential {
            credential_ref: Some(foreign),
            ..Default::default()
        };
        assert_eq!(
            credential.replace_reference(provider),
            provider.credential_reference(),
            "a reference in another service namespace must not redirect a search write"
        );

        let empty_account = SearchCredential {
            credential_ref: Some(CredentialReference {
                service: provider.credential_reference().service,
                account: String::new(),
                version: 1,
            }),
            ..Default::default()
        };
        assert_eq!(empty_account.stored_reference(provider), None);
        assert_eq!(
            empty_account.replace_reference(provider),
            provider.credential_reference(),
            "an empty stored account must fall back to the provider's canonical slot"
        );
    }

    #[test]
    fn merge_carries_stored_pointer_without_a_legacy_top_level_key() {
        let provider = SearchProvider::Tavily;
        let legacy = CredentialReference {
            service: provider.credential_reference().service,
            account: "legacy:tavily".to_owned(),
            version: 1,
        };
        let stored = SearchPrefs {
            provider,
            enabled_providers: vec![SearchProvider::Bing, provider],
            api_key: None,
            credentials: [(
                provider,
                SearchCredential {
                    credential_ref: Some(legacy.clone()),
                    credential_state: CredentialState::Configured,
                    has_secret: true,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        // Incoming entry names NO pointer (and no legacy top-level key): the
        // per-credential carry loop alone must copy the stored pointer.
        let same_service_wrong_account = CredentialReference {
            service: provider.credential_reference().service,
            account: "search:other".to_owned(),
            version: 1,
        };
        for payload_ref in [None, Some(same_service_wrong_account)] {
            let mut incoming = SearchPrefs {
                provider,
                enabled_providers: vec![SearchProvider::Bing, provider],
                api_key: None,
                credentials: [(
                    provider,
                    SearchCredential {
                        credential_ref: payload_ref,
                        credential_state: CredentialState::Configured,
                        has_secret: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            };
            incoming.merge_stored_pointers_for_save(&stored);
            let credential = incoming
                .credentials
                .get(&provider)
                .expect("incoming credential entry");
            assert_eq!(
                credential.credential_ref,
                Some(legacy.clone()),
                "the stored disk pointer must win over a missing or wrong payload ref"
            );
        }
    }

    #[test]
    fn merge_carries_stored_pointer_and_promotes_legacy_key() {
        let stored = SearchPrefs {
            provider: SearchProvider::Tavily,
            enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
            api_key: None,
            credentials: [(SearchProvider::Tavily, {
                let mut c = SearchCredential::default();
                c.credential_ref = Some(CredentialReference {
                    service: SearchProvider::Tavily.credential_reference().service,
                    account: "legacy:tavily".to_owned(),
                    version: 1,
                });
                c
            })]
            .into_iter()
            .collect(),
        };
        // Payload replaces search with a top-level legacy key and a stale ref.
        let mut incoming = SearchPrefs {
            provider: SearchProvider::Tavily,
            enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
            api_key: Some("sk-legacy-top".to_owned()),
            credentials: [(
                SearchProvider::Tavily,
                SearchCredential {
                    credential_ref: Some(CredentialReference::for_model("bogus")),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        incoming.merge_stored_pointers_for_save(&stored);
        assert!(
            incoming.api_key.is_none(),
            "the legacy top-level key is consumed"
        );
        let credential = incoming
            .credentials
            .get(&SearchProvider::Tavily)
            .expect("promoted credential entry");
        assert_eq!(credential.api_key, "sk-legacy-top");
        assert_eq!(
            credential.credential_action,
            Some(CredentialEditAction::Replace)
        );
        assert_eq!(
            credential.credential_ref,
            stored.credentials[&SearchProvider::Tavily].credential_ref,
            "the stored pointer wins over the payload-supplied ref"
        );
    }
}
