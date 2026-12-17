//! ACP Agent 的第三方 Provider（中转）管理。
//!
//! 移植自 cc-switch 的核心能力：为 Codex / Claude Code / Kimi 三个外部 CLI
//! 维护 Provider 条目（base URL / wire 协议 / API key / 模型），一键切换并改写
//! 各 CLI 自身的配置文件，支持恢复官方登录。API key 不落仓库、不落日志、不落
//! 明文 JSON——只以 `CredentialReference` 存系统凭据库（导入导出文件除外）。
//!
// architecture-guard: allow-target-cfg -- the config backup must be created
// with 0600 from the first byte (it copies the user's real plaintext-key
// CLI config); the create-time mode bit is a unix-only OpenOptions flag,
// and routing the create through a platform adapter would split the
// create_new + AlreadyExists no-op semantics this backup's idempotence
// relies on. The post-merge persist-fault pins are also cfg(unix)-gated:
// the fault is a chmod-0555 providers home with no portable non-unix
// equivalent, and the tests self-skip when the mode is not enforced.

mod claude;
mod codex;
mod kimi;
pub(crate) mod lifecycle;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::platform::credential_store::RecordingCredentialStore;
use crate::platform::credential_store::{
    CredentialEditAction, CredentialReference, CredentialStore, SystemCredentialStore,
};
use crate::platform::prefs::{
    CredentialRestore, CredentialRestoreFailure, PreviousCredential, capture_previous_credential,
    restore_credential_after_failed_commit,
};

pub(crate) const PROVIDER_ID_PREFIX: &str = "pv-";
const STORE_VERSION: u32 = 1;
/// Kimi 未指定上下文窗口时的兜底窗口（200k 保守默认），`kimi_runtime_config_ready`
/// 要求该字段 > 0。Provider 显式填了 context_window 时该值优先（见 kimi.rs）。
const KIMI_DEFAULT_CONTEXT_SIZE: i64 = 200_000;
/// Kimi 未指定模型时的兜底模型名（仅影响 models 表字段，不改写用户请求）。
const KIMI_DEFAULT_MODEL: &str = "kimi-k3";

/// 与厂商通信的 wire 协议。写入器按目标 CLI 的配置格式映射
/// （codex 恒写 `responses`——v0.138+ 已移除 `chat`，见 codex.rs；
/// kimi: `kimi`/`openai`/`anthropic`）。
/// `Kimi` 是 Kimi Code 官方文档定义的专用类型（托管服务与 Kimi Platform
/// API key 均使用），支持视频等 Kimi 专属能力，仅适用于 Kimi Agent。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderWireApi {
    #[default]
    Anthropic,
    Openai,
    Kimi,
}

impl ProviderWireApi {
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.unwrap_or("anthropic") {
            "anthropic" => Ok(Self::Anthropic),
            "openai" | "openai_compatible" | "chat" => Ok(Self::Openai),
            "kimi" => Ok(Self::Kimi),
            other => anyhow::bail!("不支持的 wire 协议: {other}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Claude Code 细化模型槽位（opus/sonnet/haiku/fable/subagent → 实际模型名）。
    /// 仅 claude 使用：槽位留空时 CC 的子 agent 会回落官方模型走官方流量，
    /// 因此保存 claude Provider 时五个槽位均为必填。BTreeMap 保证序列化有序。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_slots: Option<std::collections::BTreeMap<String, String>>,
    /// 上下文窗口（可选）：codex 写入模型 catalog 的 context_window、
    /// kimi 写 `models.<id>.max_context_size`；claude 无对应配置项（用 `[1m]` 变体）。
    /// 未填时 writer 用各自默认值（200_000）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    pub wire_api: ProviderWireApi,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialReference>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_at: String,
}

impl ProviderRecord {
    /// The stored pointer this provider record may follow: a non-empty account in
    /// the ACP provider key service namespace (version is unused in keyring
    /// addressing). Foreign-service and empty-account pointers are rejected here
    /// rather than followed. Store normalization moves non-owner duplicates of a
    /// shared custom account and claimants of another record's canonical slot to
    /// this record's own canonical slot while keeping the deterministic first
    /// owner's custom pointer. Hand-edited permutations of distinct custom slots
    /// are outside stateless disambiguation.
    pub fn validated_credential_pointer(&self, agent: &str) -> Option<CredentialReference> {
        let expected = CredentialReference::for_acp_provider(agent, &self.id);
        self.credential
            .as_ref()
            .filter(|pointer| pointer.service == expected.service && !pointer.account.is_empty())
            .cloned()
    }
}

/// The outcome of [`ProviderManager::delete`]: the removed record (`None` =
/// the id was already absent) plus an optional POST-COMMIT keyring warning.
/// The removal order is commit-first (the store record is removed, and a
/// current-provider revert applied, BEFORE the keychain delete), so a failed
/// keychain delete can neither fail the removal nor roll it back — it is
/// returned here instead. Every surface renders it: the CLI prints the
/// warning on stderr and carries it as a JSON field (its terminal has no
/// log sink, so `log::warn!` alone never reaches it), the GUI command returns
/// it as `DeletedAcpProvider.keyring_warning` and the settings UI renders it
/// as a localized warning toast (the app log still receives the same line).
#[derive(Debug, Clone)]
pub struct ProviderRemoval {
    pub removed: Option<ProviderRecord>,
    pub keyring_warning: Option<String>,
}

/// 写入 CLI 配置文件所需的完整切换目标。
#[derive(Debug, Clone)]
pub struct ProviderTarget {
    pub provider_id: String,
    pub name: String,
    pub base_url: String,
    pub model: Option<String>,
    pub model_slots: Option<std::collections::BTreeMap<String, String>>,
    pub context_window: Option<i64>,
    pub wire_api: ProviderWireApi,
    pub api_key: Option<String>,
}

impl ProviderTarget {
    pub fn from_record(record: &ProviderRecord, api_key: Option<String>) -> Self {
        Self {
            provider_id: record.id.clone(),
            name: record.name.clone(),
            base_url: record.base_url.clone(),
            model: record.model.clone(),
            model_slots: record.model_slots.clone(),
            context_window: record.context_window,
            wire_api: record.wire_api,
            api_key,
        }
    }
}

/// 生效中配置的单个条目（展示用）。`secret=true` 表示凭据类变量：**value 恒为
/// 空串、原值不回传**，前端只渲染「已设置」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveEntry {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}

/// 从配置文件读出的当前生效状态。`provider_hint` 是能直接从文件反推的 provider id
/// （claude 的 env 无法反推，为 None）。`entries` 供前端「生效中配置」只读区展示，
/// 值全部来自实际配置文件（F4 可见化）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveConfig {
    pub relay_active: bool,
    pub provider_hint: Option<String>,
    pub entries: Vec<EffectiveEntry>,
}

/// 统一配置写入契约。根目录由构造参数注入（生产传各 CLI 的 home，单测传临时目录）。
pub trait AgentConfigWriter: Send + Sync {
    fn apply(&self, target: &ProviderTarget) -> Result<()>;
    fn revert_to_official(&self, reverted: Option<&ProviderTarget>) -> Result<()>;
    fn effective(&self) -> Result<EffectiveConfig>;

    /// 切换前 CLI 配置文件的官方 default_model（Kimi 为 "kimi-code/k3" 这类
    /// 官方登录写入的值）；无概念时返回 None（默认实现）。
    fn current_default_model(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// 恢复官方登录后写回官方 default_model（默认 no-op）。Kimi 在
    /// default_model 缺失或仍指向受管 pv-* 时恢复，避免官方登录态断裂。
    fn restore_default_model(&self, _model: Option<&str>) -> Result<()> {
        Ok(())
    }
}

/// 前端展示的 Provider 条目。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub wire_api: ProviderWireApi,
    pub has_credential: bool,
    /// Claude Code 细化模型槽位（仅 claude 有值），编辑表单回填用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_slots: Option<std::collections::BTreeMap<String, String>>,
    /// 上下文窗口（可选，codex/kimi 有值），编辑表单回填用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub created_at: String,
}

/// `list_acp_providers` 返回值：当前态以 CLI 实际配置文件为准。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpProvidersView {
    pub providers: Vec<ProviderView>,
    /// store 记录的用户选择；null = 官方登录（隐式默认）。
    pub current_provider_id: Option<String>,
    /// 配置文件中无 relay 配置（官方登录生效中）。
    pub official_active: bool,
    /// 配置文件有 relay 配置但无法归因到 store 中当前 provider（外部工具/手动改动）。
    pub external_active: bool,
    /// 已设置的环境变量名（env 优先于配置文件，切换可能不生效）。
    pub env_conflicts: Vec<String>,
    /// CLI 配置文件不可解析（损坏）时置 true；前端需提示用户修复，
    /// 否则「显示官方登录、点切换报拒绝覆盖」的状态不一致会让用户困惑。
    pub config_unreadable: bool,
    /// 从实际配置文件读出的生效值（base_url/model 等，不含凭据）；
    /// 官方登录态或配置文件不可解析时为空。
    pub effective_entries: Vec<EffectiveEntry>,
    /// 已设置的环境变量的生效值：URL/模型名明文，凭据类 secret=true 且
    /// value 为空（值不回传）。env 覆盖时这才是实际生效的配置。
    pub env_effective_entries: Vec<EffectiveEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct AgentProvidersState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_provider_id: Option<String>,
    /// 切换 Provider 前 CLI 配置文件的官方 default_model（如 Kimi 的
    /// "kimi-code/k3"）。恢复官方登录时写回，避免官方登录态因
    /// default_model 缺失而断裂（kimi_runtime_config_ready 校验失败）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub official_default_model: Option<String>,
    #[serde(default)]
    pub providers: Vec<ProviderRecord>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AcpProvidersFile {
    #[serde(default = "store_version")]
    version: u32,
    #[serde(default)]
    agents: HashMap<String, AgentProvidersState>,
}

fn store_version() -> u32 {
    STORE_VERSION
}

/// Rewrites stored provider pointers that name an empty account or another live
/// provider record's canonical slot or tracked `credential` account (across all
/// agents in the store, since every ACP provider shares one keyring service)
/// back to the record's own canonical slot. Legacy noncanonical accounts no
/// sibling claims are preserved. A pointer originally set (`Some`) with an
/// unusable account falls back to `Some(own canonical)`; `None` and
/// foreign-service pointers stay untouched so keyless records stay keyless.
fn normalize_acp_provider_pointers(agents: &mut HashMap<String, AgentProvidersState>) {
    // Deterministic order: sorted agent keys then providers Vec order — never
    // HashMap iteration order. Mirrors UserPrefs::normalize_credential_pointers:
    // repairs empty accounts, claims of another record's canonical slot, and
    // non-owner duplicates of a shared custom account; the deterministic first
    // claimant of a custom account always keeps its custom pointer.
    use crate::platform::prefs::{credential_account_key, credential_accounts_match};

    let mut agent_ids: Vec<String> = agents.keys().cloned().collect();
    agent_ids.sort();

    struct PointerClaim {
        canonical_account: String,
        valid_account: Option<String>,
    }

    let mut claims = Vec::new();
    let mut custom_owners: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for agent in &agent_ids {
        let Some(state) = agents.get(agent) else {
            continue;
        };
        for record in &state.providers {
            let canonical_account =
                CredentialReference::for_acp_provider(agent, &record.id).account;
            let valid_account = record
                .validated_credential_pointer(agent)
                .map(|pointer| pointer.account);
            let flat = claims.len();
            if let Some(account) = &valid_account
                && !credential_accounts_match(account, &canonical_account)
            {
                custom_owners
                    .entry(credential_account_key(account))
                    .or_insert(flat);
            }
            claims.push(PointerClaim {
                canonical_account,
                valid_account,
            });
        }
    }

    let mut flat = 0usize;
    for agent in &agent_ids {
        let Some(state) = agents.get_mut(agent) else {
            continue;
        };
        for record in &mut state.providers {
            let own_canonical = CredentialReference::for_acp_provider(agent, &record.id);
            let claim = &claims[flat];
            let needs_fallback = match record.credential.as_ref() {
                Some(pointer) if pointer.service == own_canonical.service => {
                    if pointer.account.is_empty() {
                        true
                    } else if credential_accounts_match(&pointer.account, &own_canonical.account) {
                        false
                    } else if claim.valid_account.is_none() {
                        false
                    } else {
                        claims.iter().enumerate().any(|(other, other_claim)| {
                            other != flat
                                && credential_accounts_match(
                                    &other_claim.canonical_account,
                                    &pointer.account,
                                )
                        }) || custom_owners
                            .get(&credential_account_key(&pointer.account))
                            .is_some_and(|owner| *owner != flat)
                    }
                }
                _ => false,
            };
            if needs_fallback {
                record.credential = Some(own_canonical);
            }
            flat += 1;
        }
    }
}

/// `~/.pinvou3/acp-providers.json`。按 Agent 分键（agent_id: codex/claude/kimi），
/// 原子写，JSON 只存 `CredentialReference` 不存明文 key。
#[derive(Clone)]
pub struct AcpProvidersStore {
    path: PathBuf,
    agents: Arc<RwLock<HashMap<String, AgentProvidersState>>>,
}

impl AcpProvidersStore {
    pub fn load() -> Result<Self> {
        let path = crate::platform::paths::pinvou3_home().join("acp-providers.json");
        let mut agents = if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("读取 {} 失败", path.display()))?;
            serde_json::from_str::<AcpProvidersFile>(&raw)
                .with_context(|| format!("解析 {} 失败", path.display()))?
                .agents
        } else {
            HashMap::new()
        };
        normalize_acp_provider_pointers(&mut agents);
        Ok(Self {
            path,
            agents: Arc::new(RwLock::new(agents)),
        })
    }

    /// 损坏不阻断启动；**先备份损坏文件**（.pinvou3-bak，仅首次），避免后续
    /// persist 静默覆盖导致用户原有 Provider 列表无法找回。
    pub fn load_or_empty() -> Self {
        let path = crate::platform::paths::pinvou3_home().join("acp-providers.json");
        match Self::load() {
            Ok(store) => store,
            Err(error) => {
                eprintln!("[pinvou3-app] ACP providers unavailable, starting empty: {error:#}");
                if path.exists() {
                    let mut name = path.file_name().unwrap_or_default().to_os_string();
                    name.push(".pinvou3-bak");
                    let backup = path.with_file_name(name);
                    if !backup.exists() {
                        if let Err(backup_error) = fs::copy(&path, &backup) {
                            eprintln!(
                                "[pinvou3-app] backup broken ACP providers store failed: {backup_error:#}"
                            );
                        }
                    }
                }
                Self {
                    path,
                    agents: Arc::new(RwLock::new(HashMap::new())),
                }
            }
        }
    }

    // Test-only seam; production uses the *_fresh_locked / *_locked twins.
    #[cfg(test)]
    pub(crate) fn state(&self, agent: &str) -> AgentProvidersState {
        self.agents.read().get(agent).cloned().unwrap_or_default()
    }

    // Test-only seam; production uses the *_fresh_locked / *_locked twins.
    #[cfg(test)]
    pub fn current(&self, agent: &str) -> Option<String> {
        self.agents
            .read()
            .get(agent)
            .and_then(|state| state.current_provider_id.clone())
    }

    pub fn get(&self, agent: &str, provider_id: &str) -> Option<ProviderRecord> {
        self.agents
            .read()
            .get(agent)
            .and_then(|state| {
                state
                    .providers
                    .iter()
                    .find(|record| record.id == provider_id)
            })
            .cloned()
    }

    /// The GUI holds this store for the whole app lifetime, so a write the
    /// CLI made after boot would otherwise be silently reverted by the next
    /// whole-table persist — a delayed rollback minutes later, not a
    /// same-instant race. Every mutator therefore re-reads the disk state,
    /// mutates, and persists inside ONE write-guard critical section (see
    /// `persist_locked`): at any quiescent point the file is the latest
    /// truth, and re-reading it can only pull in the other surface's writes.
    // Test-only seam; production uses the *_fresh_locked / *_locked twins.
    #[cfg(test)]
    pub fn upsert(&self, agent: &str, record: ProviderRecord) -> Result<()> {
        let _section = self.section_lock();
        self.upsert_locked(agent, record)
    }

    /// [`Self::upsert`] for a caller that already holds the cross-process
    /// section lock: the config-writing decision paths below (`switch`,
    /// `save`'s active arm) span several store primitives PLUS the
    /// vendor-config apply, and those must run under ONE flock — taking a
    /// fresh lock per primitive let a peer process land its own apply
    /// between this switch's apply and its persist, splitting the CLI
    /// config from `store.current` (round-37 review MAJOR). `pub(crate)`:
    /// same-module decision paths only.
    pub(crate) fn upsert_locked(&self, agent: &str, record: ProviderRecord) -> Result<()> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        {
            let state = agents.entry(agent.to_string()).or_default();
            if let Some(existing) = state
                .providers
                .iter_mut()
                .find(|candidate| candidate.id == record.id)
            {
                *existing = record;
            } else {
                state.providers.push(record);
            }
        }
        normalize_acp_provider_pointers(&mut agents);
        Self::persist_locked(&agents, &self.path)
    }

    /// Atomic import insert: the absence check and the insert share ONE
    /// section-lock critical section, so two concurrent importers cannot
    /// both pass the fresh pre-check and silently replace each other (the
    /// check→act window the pre-check alone leaves between its lock
    /// release and `upsert`'s re-acquisition). Returns `false` when a
    /// record with the same id already existed — nothing was written, and
    /// the caller accounts the entry as an id conflict instead of
    /// replacing the peer's record.
    pub fn insert_if_absent(&self, agent: &str, record: ProviderRecord) -> Result<bool> {
        let _section = self.section_lock();
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        if agents.get(agent).is_some_and(|state| {
            state
                .providers
                .iter()
                .any(|candidate| candidate.id == record.id)
        }) {
            return Ok(false);
        }
        let state = agents.entry(agent.to_string()).or_default();
        state.providers.push(record);
        normalize_acp_provider_pointers(&mut agents);
        Self::persist_locked(&agents, &self.path)?;
        Ok(true)
    }

    pub fn remove(&self, agent: &str, provider_id: &str) -> Result<Option<ProviderRecord>> {
        let _section = self.section_lock();
        self.remove_locked(agent, provider_id)
    }

    /// [`Self::remove`] for a caller that already holds the section lock
    /// (see [`Self::upsert_locked`]).
    pub(crate) fn remove_locked(
        &self,
        agent: &str,
        provider_id: &str,
    ) -> Result<Option<ProviderRecord>> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        let Some(state) = agents.get_mut(agent) else {
            return Ok(None);
        };
        let removed = match state
            .providers
            .iter()
            .position(|candidate| candidate.id == provider_id)
        {
            Some(index) => Some(state.providers.remove(index)),
            None => None,
        };
        Self::persist_locked(&agents, &self.path)?;
        Ok(removed)
    }

    pub fn set_current(&self, agent: &str, provider_id: Option<&str>) -> Result<()> {
        let _section = self.section_lock();
        self.set_current_locked(agent, provider_id)
    }

    /// [`Self::set_current`] for a caller that already holds the section
    /// lock (see [`Self::upsert_locked`]).
    pub(crate) fn set_current_locked(&self, agent: &str, provider_id: Option<&str>) -> Result<()> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        let state = agents.entry(agent.to_string()).or_default();
        state.current_provider_id = provider_id.map(str::to_string);
        Self::persist_locked(&agents, &self.path)
    }

    /// Fresh read of `current` for the decision paths that gate a CLI-config
    /// rewrite (`save`'s active-provider arm, `delete`'s revert arm). The
    /// plain `current()` reads only the in-memory map, which a CLI process
    /// can have stale-dated: deciding from the stale value rewrites (or
    /// fails to revert) the config for a provider that is no longer current
    /// — the config/store split-brain the reload-on-mutator fix closed for
    /// writes. Reloads under the write guard so every later reader sees the
    /// adopted state, exactly like the mutators. `pub(crate)`: the module
    /// is private and even app callers sit behind `save`/`delete`/`switch`
    /// — the CLI consumes the decision paths, never this raw read.
    pub(crate) fn current_after_reload(&self, agent: &str) -> Option<String> {
        let _section = self.section_lock();
        self.current_fresh_locked(agent)
    }

    /// [`Self::current_after_reload`] for a caller that already holds the
    /// section lock (see [`Self::upsert_locked`]).
    pub(crate) fn current_fresh_locked(&self, agent: &str) -> Option<String> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        agents
            .get(agent)
            .and_then(|state| state.current_provider_id.clone())
    }

    /// Fresh read of the whole per-agent state — the display/export input
    /// `list`/`export` render. The plain `state` reads only the in-memory
    /// map, which a CLI process can have stale-dated: a settings card or an
    /// export taken after a concurrent CLI switch would contradict the
    /// fresh `effective()` attribution rendered beside it. Reloads under
    /// the write guard so every later reader sees the adopted state,
    /// exactly like the mutators.
    pub(crate) fn state_after_reload(&self, agent: &str) -> AgentProvidersState {
        let _section = self.section_lock();
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        agents.get(agent).cloned().unwrap_or_default()
    }

    /// Fresh read of one provider record — the decision input `switch`
    /// applies to the CLI config file, and the spawn-env injection consults
    /// before naming a key. The plain `get` reads only the in-memory map,
    /// which a CLI process can have stale-dated: applying a removed
    /// provider's endpoint is the same config/store split-brain
    /// `current_after_reload` closed for `save`/`delete`, and injecting a
    /// removed provider's key strands the spawned session on a dead
    /// credential. `pub` (round-43 review): the CLI's save/switch/remove
    /// pre-checks are decision reads too — a stale pre-check either leaks
    /// the store's untranslated refusal or lies about a lane's effect —
    /// so the CLI mirrors this read instead of the boot-memory `get`.
    pub fn record_after_reload(&self, agent: &str, provider_id: &str) -> Option<ProviderRecord> {
        let _section = self.section_lock();
        self.record_fresh_locked(agent, provider_id)
    }

    /// [`Self::record_after_reload`] for a caller that already holds the
    /// section lock (see [`Self::upsert_locked`]).
    pub(crate) fn record_fresh_locked(
        &self,
        agent: &str,
        provider_id: &str,
    ) -> Option<ProviderRecord> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        agents.get(agent).and_then(|state| {
            state
                .providers
                .iter()
                .find(|candidate| candidate.id == provider_id)
                .cloned()
        })
    }

    /// Fresh read of the current provider's record in one critical section.
    /// Deriving the revert target from a stale `current`/record pair
    /// rewrites the config for a provider a peer already removed or
    /// un-currented. (Round-40 review removed the `_after_reload` wrapper —
    /// it had zero callers; the fresh-locked form is the only consumer. The
    /// `current` id stays an internal lookup: its only caller discarded that
    /// tuple half, so the fn returns the record alone.)
    fn current_and_record_fresh_locked(&self, agent: &str) -> Option<ProviderRecord> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        let state = agents.get(agent);
        let current = state.and_then(|state| state.current_provider_id.clone());
        current.as_deref().and_then(|id| {
            state.and_then(|state| {
                state
                    .providers
                    .iter()
                    .find(|candidate| candidate.id == id)
                    .cloned()
            })
        })
    }

    // Test-only seam; production uses the *_fresh_locked / *_locked twins.
    #[cfg(test)]
    pub fn official_default_model(&self, agent: &str) -> Option<String> {
        self.agents
            .read()
            .get(agent)
            .and_then(|state| state.official_default_model.clone())
    }

    /// Fresh read of the recorded official `default_model` — the value
    /// `switch` writes back verbatim through `set_switch_state`. The plain
    /// read is stale-datable the same way as `current_after_reload`: a
    /// long-lived GUI whose in-memory copy predates a CLI switch would
    /// decide "not recorded" from memory and persist that `None` over the
    /// CLI-written value, breaking the later official-login restore the
    /// field exists for (kimi's `default_model` is the concrete casualty).
    /// Caller already holds the section lock (see [`Self::upsert_locked`]).
    pub(crate) fn official_default_model_fresh_locked(&self, agent: &str) -> Option<String> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        agents
            .get(agent)
            .and_then(|state| state.official_default_model.clone())
    }

    /// 一次持久化设置切换状态（current + official_default_model）：
    /// 两次独立 persist 中途失败会留下半切换态（复审低危 3）。
    // Test-only seam; production uses the *_fresh_locked / *_locked twins.
    #[cfg(test)]
    pub fn set_switch_state(
        &self,
        agent: &str,
        provider_id: Option<&str>,
        official_default_model: Option<&str>,
    ) -> Result<()> {
        let _section = self.section_lock();
        self.set_switch_state_locked(agent, provider_id, official_default_model)
    }

    /// [`Self::set_switch_state`] for a caller that already holds the
    /// section lock (see [`Self::upsert_locked`]) — `switch`'s persist arm.
    pub(crate) fn set_switch_state_locked(
        &self,
        agent: &str,
        provider_id: Option<&str>,
        official_default_model: Option<&str>,
    ) -> Result<()> {
        let mut agents = self.agents.write();
        Self::reload_into(&mut agents, &self.path);
        let state = agents.entry(agent.to_string()).or_default();
        // 上面的 reload 可能带回并发方对目标 Provider 的 remove：把 current
        // 钉到一个表里已不存在的 id（而 CLI 配置文件已写入它的 endpoint），
        // 正是本 store 拒绝的配置/表分裂态。在此报错会走 switch 既有的
        // 回滚臂还原配置写入——「失败 = 什么都没发生」。
        if let Some(id) = provider_id
            && !state.providers.iter().any(|candidate| candidate.id == id)
        {
            anyhow::bail!("切换目标 Provider 已在切换期间被移除: {id}");
        }
        state.current_provider_id = provider_id.map(str::to_string);
        state.official_default_model = official_default_model.map(str::to_string);
        Self::persist_locked(&agents, &self.path)
    }

    /// Reload the disk state into an ALREADY-HELD write guard. Callers run
    /// this inside the same critical section as their mutation AND their
    /// persist, so a peer mutator (which needs the same guard) can neither
    /// interleave between the read and the swap nor discard this thread's
    /// committed-but-unpersisted change with a stale-disk reload — with the
    /// persist outside the guard, that exact discard was possible. Best-
    /// effort: an unreadable or unparsable file keeps the in-memory state
    /// (the same stance `load_or_empty` takes, with its first-boot backup).
    fn reload_into(agents: &mut HashMap<String, AgentProvidersState>, path: &Path) {
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(file) = serde_json::from_str::<AcpProvidersFile>(&raw) else {
            // A file that turned corrupt AFTER boot (holding the other
            // surface's writes this process never saw) would otherwise be
            // destroyed by this process's next persist with no recoverable
            // copy — `load_or_empty`'s `.pinvou3-bak` was taken at boot, or
            // not at all in a CLI one-shot. Preserve it once, same shape as
            // the boot backup: fixed `.invalid` sibling, never overwritten.
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(".invalid");
            let quarantine = path.with_file_name(name);
            if !quarantine.exists() {
                let _ = fs::copy(path, &quarantine);
            }
            return;
        };
        *agents = file.agents;
        normalize_acp_provider_pointers(agents);
    }

    /// Persist under the ALREADY-HELD write guard, so a mutator's committed
    /// change is always part of its own persist: a peer mutator cannot run
    /// between the mutation and the write (it needs the same guard), and its
    /// later `reload_into` therefore always re-reads a file that already
    /// contains every earlier commit. Persisting after the guard (the
    /// previous shape) let a peer's reload replace the shared map from a
    /// stale disk snapshot and discard the not-yet-persisted mutation
    /// entirely. The file is small and mutations are human-frequency, so the
    /// write under the lock costs readers (state()/get()) a sub-millisecond
    /// wait on the paths that change anything.
    fn persist_locked(agents: &HashMap<String, AgentProvidersState>, path: &Path) -> Result<()> {
        // `atomic_write` stages inside the target's parent, so the directory
        // must exist first (unchanged from the hand-rolled writer).
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Round-48 review: the hand-rolled pid-suffixed tmp+rename carried
        // no fsync, so power loss could land a truncated/empty
        // `acp-providers.json` (the boot-time `.pinvou3-bak` would then
        // answer stale data). `atomic_write` provides the unique
        // per-writer staging name this comment already demanded, the
        // fsync-before-rename the sibling stores migrated for, and the
        // same litter rule — `create_dir_all` included.
        let value = AcpProvidersFile {
            version: STORE_VERSION,
            agents: agents.clone(),
        };
        crate::platform::filesystem::atomic_write(path, &serde_json::to_vec_pretty(&value)?)?;
        Ok(())
    }

    /// Cross-process lock serializing the reload→mutate→persist section
    /// against the other surface's mutators (the GUI holds this store for
    /// its whole lifetime; every `pinvou code providers` command is another
    /// process mutating the same file). The in-process write guard alone
    /// left the read-write-rename window open: a peer process could commit
    /// between this process's reload and rename and be silently erased.
    /// The lock file carries no state and the OS releases it when the
    /// holder dies, so a crash cannot wedge the store.
    ///
    /// Best-effort with an observable degrade (round-37 review): if the
    /// lock file cannot be opened, the lock syscall fails, or a peer holds
    /// the section longer than [`SECTION_LOCK_TIMEOUT`] (a stopped peer —
    /// Ctrl-Z — would otherwise park a GUI settings action forever), the
    /// caller proceeds unlocked — the pre-lock behavior — but every degrade
    /// warns, so the lost-update window is never silent.
    fn section_lock(&self) -> Option<fs::File> {
        let lock_path = self.path.with_extension("json.lock");
        super::cross_process_section_lock(&lock_path, "acp-providers")
    }
}

fn validate_agent(agent: &str) -> Result<()> {
    match agent {
        "codex" | "claude" | "kimi" => Ok(()),
        other => anyhow::bail!("不支持的 ACP Agent: {other}"),
    }
}

/// Claude Code 细化模型槽位：槽位 id → 写入 settings.json env 的变量名。
/// 槽位不填时 CC 的子 agent/辅助调用会回落官方模型（走官方流量），因此
/// 保存 claude Provider 时以下槽位全部必填。
/// `pub` 导出供同仓 `pinvou-cli` 直接引用：CLI 的 `providers add` 英文预检
/// 与本保存逻辑使用同一槽位列表，消除手工副本漂移；GUI 语义不变。
pub const CLAUDE_MODEL_SLOTS: [(&str, &str); 5] = [
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
    ("subagent", "CLAUDE_CODE_SUBAGENT_MODEL"),
];

/// 各 Agent 需要检测的环境变量：(变量名, 是否凭据)。env 优先于配置文件，
/// 设置后切换 Provider 可能不生效；凭据类的值永不回传前端。
fn env_var_specs(agent: &str) -> &'static [(&'static str, bool)] {
    match agent {
        "claude" => &[
            ("ANTHROPIC_BASE_URL", false),
            ("ANTHROPIC_MODEL", false),
            ("ANTHROPIC_API_KEY", true),
            ("ANTHROPIC_AUTH_TOKEN", true),
            ("CLAUDE_CODE_OAUTH_TOKEN", true),
        ],
        "codex" => &[("OPENAI_API_KEY", true)],
        "kimi" => &[("KIMI_MODEL_NAME", false), ("KIMI_MODEL_API_KEY", true)],
        _ => &[],
    }
}

fn validate_base_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
        anyhow::bail!("Base URL 必须是 http(s):// 开头的完整地址");
    }
    Ok(())
}

fn trim_base_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn generate_provider_id() -> String {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    format!(
        "{PROVIDER_ID_PREFIX}{:08x}{:04x}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed) & 0xffff
    )
}

/// 首次受管写入前把原文件备份为 `<file>.pinvou3-bak`（只备份一次，保留初始状态）。
fn backup_once(path: &Path) -> Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".pinvou3-bak");
    let backup = path.with_file_name(name);
    if !path.exists() {
        return Ok(());
    }
    // Exclusive create, not check-then-copy: the one-time backup must never
    // be overwritten by a losing racer's late copy. Pre-diff only the GUI
    // wrote this file; the CLI's `providers add/switch` is now a second
    // concurrent writer of the same REAL config, and the old
    // `exists()`-check → `fs::copy` let B's copy land after A's rename —
    // replacing the pristine original with post-write content and silently
    // defeating "find your original providers after a bad write".
    // `AlreadyExists` from the peer that won the race is success: the backup
    // exists, which is all this helper promises.
    let permissions = fs::metadata(path).ok().map(|meta| meta.permissions());
    let mut source = fs::File::open(path)?;
    let mut destination = {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            // Round-40 review: the backup carries the user's REAL
            // claude/codex/kimi CLI config (plaintext keys) — created with
            // the default umask it was 0644 until the best-effort mode
            // restore below ran, and stayed 0644 forever if the process
            // died in between. Same no-0644-window rule the `atomic_write`
            // tmp documents; mode applies at create time, and the restore
            // below still gives the file the SOURCE's mode for parity.
            options.mode(0o600);
        }
        match options.open(&backup) {
            Ok(destination) => destination,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("备份 {} 失败", backup.display()));
            }
        }
    };
    std::io::copy(&mut source, &mut destination)
        .with_context(|| format!("备份 {} 失败", path.display()))?;
    // `io::copy` does not carry the source's mode the way `fs::copy` does;
    // restore it best-effort (the backup's content is the promise, the mode
    // is parity hygiene).
    if let Some(permissions) = permissions {
        let _ = fs::set_permissions(&backup, permissions);
    }
    Ok(())
}

/// 原子写 CLI 配置:一次性 `.pinvou3-bak` 备份 + 平台 `atomic_write_private`。
/// 平台 helper 提供 0600 创建临时文件（配置含明文 key，避免 0644 暴露窗口）、
/// rename 前 fsync + 目录 fsync（掉电不再落下半写的配置）、pid+纳秒唯一
/// staging 名（两个 surface 并发写互不踩踏）与 Windows 崩溃安全的替换状态机。
fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // 一次性 `.pinvou3-bak` 备份是平台 helper 不覆盖的语义，保留在本层。
    backup_once(path)?;
    crate::platform::filesystem::atomic_write_private(path, content)
        .with_context(|| format!("写入 {} 失败", path.display()))
}

/// 读取 TOML 配置；文件缺失时视为空表，不可解析时**拒绝覆盖**并明确报错。
/// codex/kimi 两个 TOML 写入器共用（claude 是 JSON 写入器，自带读取）。
pub(super) fn read_toml_config(path: &Path) -> Result<toml::Value> {
    if !path.exists() {
        return Ok(toml::Value::Table(Default::default()));
    }
    let raw = fs::read_to_string(path).with_context(|| format!("读取 {} 失败", path.display()))?;
    toml::from_str::<toml::Value>(&raw).with_context(|| {
        format!(
            "{} 不是有效的 TOML，拒绝覆盖；请手动修复或删除该文件后重试",
            path.display()
        )
    })
}

/// 受管块清理（`revert_to_official` 共用）：删除 `table[key]` 子表中以 `prefix`
/// 开头的键，子表删空后整体移除；返回是否有改动。子表存在但形状异常（非表）时
/// 按 `context_label` 报错——受管 id 刚从同一份内存配置的同一子表读出，取不回
/// 属异常数据形状，应报错而非 panic。codex 的 `model_providers` 与 kimi 的
/// `providers` / `models` 三处清理由此收敛。
pub(super) fn remove_prefixed_entries(
    table: &mut toml::map::Map<String, toml::Value>,
    key: &str,
    prefix: &str,
    context_label: &str,
) -> Result<bool> {
    let managed_ids = table
        .get(key)
        .and_then(toml::Value::as_table)
        .map(|entries| {
            entries
                .keys()
                .filter(|entry_key| entry_key.starts_with(prefix))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if managed_ids.is_empty() {
        return Ok(false);
    }
    let Some(entries) = table.get_mut(key).and_then(toml::Value::as_table_mut) else {
        anyhow::bail!("{context_label}");
    };
    for id in managed_ids {
        entries.remove(&id);
    }
    if entries.is_empty() {
        table.remove(key);
    }
    Ok(true)
}

pub(crate) use claude::ClaudeConfigWriter;
pub(crate) use codex::CodexConfigWriter;
pub(crate) use codex::codex_config_relay_env_key_present;
pub(crate) use kimi::KimiConfigWriter;

/// 统一编排：store + 凭据 + 三写入器。命令层与 AcpPool 只与它交互。
#[derive(Clone)]
pub struct ProviderManager {
    store: AcpProvidersStore,
    /// The credential store behind a trait object so the round-51 review
    /// tests can inject a faulting double (`new_with_credential_store`);
    /// production construction wraps [`SystemCredentialStore`].
    credentials: Arc<dyn CredentialStore + Send + Sync>,
    claude_root: PathBuf,
    codex_root: PathBuf,
    kimi_root: PathBuf,
    /// per-agent 配置切换锁：apply 与 store 持久化之间互斥，防两个 switch 交错
    /// 导致 CLI 配置与 store.current 分裂（评审中危项）。按 agent 惰性建锁。
    switch_locks: Arc<parking_lot::Mutex<HashMap<String, Arc<parking_lot::Mutex<()>>>>>,
    /// Round-48 test seam: when armed (tests only), `save` or `switch` parks
    /// here before taking its locks — for `save` that is between the pre-lock
    /// read and the lock acquisition (round-38 review item 4 moved the
    /// divergence revalidation ahead of every write, so this pre-lock window
    /// is what the fresh re-read under the lock re-checks), and for `switch`
    /// between entry and the section lock. The window is sub-millisecond in
    /// production and needs a rendezvous to inject a peer write into.
    /// Production construction leaves the gate idle and the call is a no-op.
    #[cfg(test)]
    divergence_gate: Arc<DivergenceGate>,
    /// Round-32 test seam: when armed (tests only), `save`'s Replace lane
    /// parks here between its previous-secret capture and its keychain write
    /// — the snapshot→write window the section lock now covers — so the
    /// two-controlled-writers test can observe that a peer save cannot
    /// complete inside it. Production construction leaves the gate idle and
    /// the call is a no-op.
    #[cfg(test)]
    credential_snapshot_gate: Arc<DivergenceGate>,
}

/// Test-only rendezvous for the divergence-guard window (see the field doc
/// on [`ProviderManager`]). Lifecycle: the test arms the gate, hands it to
/// the worker's manager, awaits `Arrived` (the worker is parked inside the
/// window), lands the peer write, then `Release`s. Each controlled worker
/// gets its OWN gate instance — a shared gate let a second worker park on
/// the Released state between the first worker's release and the test's
/// next step, and the re-arm overwrote Arrived without waking the sleeping
/// worker (round-38 review item 6); `re_arm` is gone and a timed-out
/// `wait_until_arrived` resets the gate to Idle and wakes every parked
/// worker instead.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct DivergenceGate {
    state: Arc<(std::sync::Mutex<DivergenceGateState>, std::sync::Condvar)>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum DivergenceGateState {
    Idle,
    Armed,
    Arrived,
    Released,
}

#[cfg(test)]
impl Default for DivergenceGate {
    fn default() -> Self {
        Self {
            state: Arc::new((
                std::sync::Mutex::new(DivergenceGateState::Idle),
                std::sync::Condvar::new(),
            )),
        }
    }
}

#[cfg(test)]
impl DivergenceGate {
    fn arm(&self) {
        *self.state.0.lock().unwrap() = DivergenceGateState::Armed;
    }

    /// Called from `save` and `switch` under test: parks until the test
    /// releases, and is a no-op unless the gate was armed.
    fn wait_while_armed(&self) {
        let (state, condvar) = &*self.state;
        let mut state = state.lock().unwrap();
        if *state == DivergenceGateState::Idle {
            return;
        }
        *state = DivergenceGateState::Arrived;
        condvar.notify_all();
        while *state == DivergenceGateState::Arrived {
            state = condvar.wait(state).unwrap();
        }
    }

    /// Test side: block until the worker reaches the parked window (or the
    /// deadline passes). On timeout the gate is reset to Idle and every
    /// parked worker is woken (round-38 review item 6): an Armed write that
    /// lands while a worker is already parked overwrites the Arrived state
    /// without notifying the sleeping worker, so the bounded wait must never
    /// leave it parked past the deadline — and Idle (unlike Released) also
    /// lets a LATE arrival pass instead of parking it forever, which keeps
    /// the two-writer test's joins bounded in every interleaving.
    fn wait_until_arrived(&self, timeout: std::time::Duration) -> bool {
        let (state, condvar) = &*self.state;
        let deadline = std::time::Instant::now() + timeout;
        let mut state = state.lock().unwrap();
        while *state == DivergenceGateState::Armed {
            let (woken, wait) = condvar
                .wait_timeout(
                    state,
                    deadline.saturating_duration_since(std::time::Instant::now()),
                )
                .unwrap();
            state = woken;
            if wait.timed_out() {
                *state = DivergenceGateState::Idle;
                condvar.notify_all();
                return false;
            }
        }
        *state == DivergenceGateState::Arrived
    }

    /// Test side: let the parked worker proceed.
    fn release(&self) {
        let (state, condvar) = &*self.state;
        *state.lock().unwrap() = DivergenceGateState::Released;
        condvar.notify_all();
    }
}

/// Round-2 review M1: the surviving owner the save failure arms gate on
/// must be read from the UNDER-LOCK fresh record, never from the pre-lock
/// `existing` clone. A Delete sets `written_credential` to None, so the
/// divergence guard never re-validates the pointer for it — deriving from
/// `existing` would let a peer `--delete-key` that cleared the pointer
/// inside the pre-lock window (the file's own round-44/46/48/49 comments
/// model exactly that peer) turn the round-1 Delete restore into a
/// resurrection of a key the surviving record no longer names. For every
/// non-Delete path the two derivations are provably equal: write paths
/// reach the arms only after the guard verified pointer equality under
/// the lock (or the record was never there / the pointer provably None),
/// and the under-lock bail arms pass `None` explicitly.
fn surviving_owner_under_lock<'a>(
    fresh_record: &'a Option<ProviderRecord>,
    agent: &str,
) -> Option<&'a CredentialReference> {
    let record = fresh_record.as_ref()?;
    let expected = CredentialReference::for_acp_provider(agent, &record.id);
    record
        .credential
        .as_ref()
        .filter(|pointer| pointer.service == expected.service && !pointer.account.is_empty())
}

/// Appends the take-back/delete-restore residuals to a save error. The save
/// error itself stays first (callers/tests match its wording), whether a
/// restore or take-back failure is appended depends only on which side
/// actually failed.
fn combine_save_warnings(
    error: anyhow::Error,
    take_back_warning: Option<String>,
    restore_error: Option<anyhow::Error>,
) -> anyhow::Error {
    let mut error = match restore_error {
        None => error,
        Some(restore_error) => anyhow::anyhow!(
            "{error:#}; 且回写已删除的 key 失败（Provider 记录仍声明持有凭据）: {restore_error:#}"
        ),
    };
    if let Some(warning) = take_back_warning {
        error = anyhow::anyhow!("{error:#}; {warning}");
    }
    error
}

/// Typed failure for an unreachable OS keyring on a record's stored pointer.
/// Returned as `anyhow::Error` so GUI and CLI callers classify via downcast
/// rather than matching localized prose; Display is English and carries no
/// file-backend remedy (file-only writes shadow keys on heal).
#[derive(Debug)]
pub struct ProviderKeyUnavailableError(pub String);

impl std::fmt::Display for ProviderKeyUnavailableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "could not read API key for provider '{}': the OS keyring is unreachable and the key cannot be read from file fallback",
            self.0
        )
    }
}

impl std::error::Error for ProviderKeyUnavailableError {}

/// Typed failure for an `Err` from `get_authoritative` (e.g. ACL denial on a
/// second prompt or corrupt credential blob), distinct from unreachable `None`.
#[derive(Debug)]
pub struct ProviderKeyReadError(pub String);

impl std::fmt::Display for ProviderKeyReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ProviderKeyReadError {}

/// Typed failure for a verified/keyless `None` key on a provider switch.
#[derive(Debug)]
pub struct ProviderKeyMissingError(pub String);

impl std::fmt::Display for ProviderKeyMissingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "provider '{}' has no configured API key", self.0)
    }
}

impl std::error::Error for ProviderKeyMissingError {}

impl ProviderManager {
    pub fn new(credentials: SystemCredentialStore) -> Result<Self> {
        let home = crate::platform::os::user_home_dir();
        Ok(Self {
            store: AcpProvidersStore::load_or_empty(),
            credentials: Arc::new(credentials),
            claude_root: home.join(".claude"),
            codex_root: home.join(".codex"),
            kimi_root: super::introspect::kimi_data_root(),
            switch_locks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(test)]
            divergence_gate: Arc::default(),
            #[cfg(test)]
            credential_snapshot_gate: Arc::default(),
        })
    }

    /// Round-48 test-only constructor: pairs the manager with an ARMED
    /// divergence-window gate so a test can land a peer write between
    /// `save`'s pre-lock read and its lock acquisition (round-38 review
    /// item 4 moved the revalidation ahead of every write, so the parked
    /// worker holds no lock and the peer's own save can complete fully).
    /// Returns the gate for the test to await and release. (Constructs
    /// through `Self::new` instead of re-spelling the field list, so a new
    /// field cannot be forgotten here.)
    #[cfg(test)]
    pub(crate) fn new_with_armed_divergence_gate(
        credentials: SystemCredentialStore,
    ) -> (Self, Arc<DivergenceGate>) {
        let mut manager = Self::new(credentials).expect("worker manager");
        let gate = Arc::new(DivergenceGate::default());
        gate.arm();
        manager.divergence_gate = gate.clone();
        (manager, gate)
    }

    /// Round-32 test-only constructor: `new_for_test` plus an ARMED
    /// snapshot-window gate so the two-controlled-writers test can park a
    /// save between its previous-secret capture and its keychain write —
    /// the window the section lock must close — while a peer save runs.
    #[cfg(test)]
    pub(crate) fn new_for_test_with_armed_snapshot_gate(
        root: &Path,
        store_double: Arc<dyn CredentialStore + Send + Sync>,
    ) -> (Self, Arc<DivergenceGate>) {
        let mut manager = Self::new_for_test(root, store_double);
        let gate = Arc::new(DivergenceGate::default());
        gate.arm();
        manager.credential_snapshot_gate = gate.clone();
        (manager, gate)
    }

    /// Round-51 test-only constructor: pairs the manager with an INJECTED
    /// credential store double (shared by Arc so the test keeps a handle to
    /// the same state the manager drives), so the delete-surfacing tests can
    /// fault the keyring delete specifically (the real file backend has no
    /// read-ok/delete-fails fault: the capture and the delete rewrite the
    /// same blob file).
    #[cfg(test)]
    pub(crate) fn new_with_credential_store(
        store_double: Arc<dyn CredentialStore + Send + Sync>,
    ) -> Self {
        let home = crate::platform::os::user_home_dir();
        Self {
            store: AcpProvidersStore::load_or_empty(),
            credentials: store_double,
            claude_root: home.join(".claude"),
            codex_root: home.join(".codex"),
            kimi_root: super::introspect::kimi_data_root(),
            switch_locks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(test)]
            divergence_gate: Arc::default(),
            #[cfg(test)]
            credential_snapshot_gate: Arc::default(),
        }
    }

    /// Test-only constructor rooted entirely at `root` (store file and CLI
    /// config roots), avoiding global home/PINVOU3_HOME env mutation so tests
    /// can run in parallel without touching real user config or keychains.
    #[cfg(test)]
    pub(crate) fn new_for_test(
        root: &Path,
        store_double: Arc<dyn CredentialStore + Send + Sync>,
    ) -> Self {
        Self {
            store: AcpProvidersStore {
                path: root.join("acp-providers.json"),
                agents: Arc::new(RwLock::new(HashMap::new())),
            },
            credentials: store_double,
            claude_root: root.join(".claude"),
            codex_root: root.join(".codex"),
            kimi_root: root.join(".kimi"),
            switch_locks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(test)]
            divergence_gate: Arc::default(),
            #[cfg(test)]
            credential_snapshot_gate: Arc::default(),
        }
    }

    /// 取（必要时创建）per-agent 配置切换锁。
    fn switch_lock(&self, agent: &str) -> Arc<parking_lot::Mutex<()>> {
        self.switch_locks
            .lock()
            .entry(agent.to_string())
            .or_insert_with(|| Arc::new(parking_lot::Mutex::new(())))
            .clone()
    }

    fn writer_for(&self, agent: &str) -> Result<Box<dyn AgentConfigWriter>> {
        validate_agent(agent)?;
        Ok(match agent {
            "claude" => Box::new(ClaudeConfigWriter::new(&self.claude_root)),
            "codex" => Box::new(CodexConfigWriter::new(&self.codex_root)),
            "kimi" => Box::new(KimiConfigWriter::new(&self.kimi_root)),
            _ => unreachable!(),
        })
    }

    /// Reads the provider's API key from the credential store. The read is
    /// AUTHORITATIVE and errors propagate (`round-51 review`): a plain `get`
    /// answers from the process-local VALUE_CACHE, which survives another
    /// process's committed write — a switch/save applying that stale cached
    /// value would write the wrong secret into the CLI config, and folding a
    /// read failure into "not configured" would misreport an unreadable
    /// keyring as a keyless provider.
    pub fn api_key(&self, agent: &str, provider_id: &str) -> Result<Option<String>> {
        // Follow the record's stored pointer (validated), not a synthesized
        // slot: identical to every other provider read lane and safe against
        // legacy/noncanonical pointers and keyless records.
        match self.store.record_after_reload(agent, provider_id) {
            Some(record) => self.record_api_key(agent, &record),
            None => Ok(None),
        }
    }

    /// Reads the key at the pointer the record NAMES (authoritative, errors
    /// propagate — same guarantees as [`Self::api_key`]). When a validated
    /// pointer exists and the backend misses only because the OS keyring is
    /// unreachable (file-fallback miss), this fails closed with an explicit
    /// unreadable-credential error instead of degrading to `Ok(None)`; keyless
    /// records (no validated pointer) return `Ok(None)` without probing.
    ///
    /// Every writer this app ships stores the deterministic slot, so this
    /// agrees with [`Self::api_key`] for anything written here. The read
    /// lanes must still follow the pointer, not the synthesized slot
    /// (round-51 review, the read-side half of the stored-pointer rule the
    /// delete lanes already obey): a legacy/hand-migrated record names a
    /// noncanonical slot where the REAL secret lives, and a keyless record
    /// names nothing — the deterministic read answered an unrelated
    /// sentinel (or orphan) and applied/exported/injected it as this
    /// provider's key. A keyless record touches no keyring at all: the
    /// None answer is the doctrine, not a probe result, so callers must
    /// not classify it through `credential_os_keyring_unreachable` (no
    /// backend read ran — the probe-or-read caveat applies).
    pub fn record_api_key(&self, agent: &str, record: &ProviderRecord) -> Result<Option<String>> {
        let Some(pointer) = record.validated_credential_pointer(agent) else {
            return Ok(None);
        };
        let value = self
            .credentials
            .get_authoritative(&pointer)
            .map_err(|error| ProviderKeyReadError(error.user_message()))?;
        if value.is_none() && self.credentials.os_keyring_unreachable(&pointer) {
            return Err(ProviderKeyUnavailableError(record.id.clone()).into());
        }
        Ok(value)
    }

    /// Retries keyring deletion for an already-removed provider's retained
    /// pointer during a repeat uninstall cleanup. Reports success only when
    /// the OS keyring itself was reachable and accepted the delete — a `Ok`
    /// that only updated the file fallback must not clear the residue warning.
    pub(crate) fn delete_retained_keyring_pointer(
        &self,
        pointer: &CredentialReference,
    ) -> std::result::Result<(), String> {
        let delete_result = self.credentials.delete(pointer);
        if self.credentials.os_keyring_unreachable(pointer) {
            return Err("the OS keyring is unreachable during keyring cleanup".to_string());
        }
        delete_result.map_err(|error| error.user_message())
    }

    /// Retained-cleanup retry guarded against deleting a secret that a live
    /// provider record now claims. Returns `Ok(true)` only when the keyring
    /// entry was deleted and the OS keyring was reachable; `Ok(false)` when a
    /// live store record claims `pointer` so the caller keeps the entry and
    /// its warning.
    pub(crate) fn delete_retained_keyring_pointer_if_unclaimed(
        &self,
        agent: &str,
        pointer: &CredentialReference,
    ) -> std::result::Result<bool, String> {
        validate_agent(agent).map_err(|e| e.to_string())?;
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        let _section = self.store.section_lock();
        let claimed = {
            let mut agents = self.store.agents.write();
            AcpProvidersStore::reload_into(&mut agents, &self.store.path);
            agents.iter().any(|(record_agent, state)| {
                state.providers.iter().any(|record| {
                    record
                        .validated_credential_pointer(record_agent)
                        .is_some_and(|candidate| {
                            candidate.service == pointer.service
                                && crate::platform::prefs::credential_accounts_match(
                                    &candidate.account,
                                    &pointer.account,
                                )
                        })
                })
            })
        };
        if claimed {
            return Ok(false);
        }
        self.delete_retained_keyring_pointer(pointer).map(|()| true)
    }

    pub fn store(&self) -> &AcpProvidersStore {
        &self.store
    }

    /// Whether `reference`'s reads are currently served by the file-backed
    /// fallback because THIS manager's OS keyring probe failed.
    ///
    /// The classification lives on the store INSTANCE that performed the
    /// read: `SystemCredentialStore` records a failed probe per instance and
    /// never shares it, so a caller that classifies an `api_key` miss through
    /// a freshly constructed store always reads `false` and silently
    /// downgrades "the key cannot be verified" to "no key stored". Ask the
    /// instance that answered [`Self::api_key`].
    ///
    /// Cache-hit caveat (round-51 review, probe-or-read semantics): the
    /// per-instance answer is only meaningful once this instance performed a
    /// BACKEND read for the reference — that is when the probe runs or the
    /// fallback registers. A plain-`get` miss can be served from the process
    /// VALUE_CACHE without ever touching the backend; after such a hit the
    /// answer is a meaningless `false`. [`Self::api_key`] reads
    /// authoritatively (backend, cache bypassed), so a miss returned by it
    /// has always just observed the backend and the classification is sound.
    pub fn credential_os_keyring_unreachable(&self, reference: &CredentialReference) -> bool {
        self.credentials.os_keyring_unreachable(reference)
    }

    fn env_conflicts(&self, agent: &str) -> Vec<String> {
        env_var_specs(agent)
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| super::nonempty_env(name))
            .map(str::to_string)
            .collect()
    }

    /// env 来源的生效值（改动 5）：URL/模型名明文；凭据类 secret=true 且
    /// value 为空串——值永不离开进程。
    fn env_effective_entries(&self, agent: &str) -> Vec<EffectiveEntry> {
        env_var_specs(agent)
            .iter()
            .filter(|(name, _)| super::nonempty_env(name))
            .map(|(name, secret)| EffectiveEntry {
                key: name.to_string(),
                value: if *secret {
                    String::new()
                } else {
                    std::env::var(name).unwrap_or_default()
                },
                secret: *secret,
            })
            .collect()
    }

    /// 当前生效状态；返回 (状态, 配置文件是否不可解析)。
    fn effective(&self, agent: &str) -> (EffectiveConfig, bool) {
        match self.writer_for(agent).and_then(|writer| writer.effective()) {
            Ok(effective) => (effective, false),
            Err(error) => {
                eprintln!("[pinvou3-app] read {agent} provider config failed: {error:#}");
                (EffectiveConfig::default(), true)
            }
        }
    }

    pub fn list(&self, agent: &str) -> Result<AcpProvidersView> {
        validate_agent(agent)?;
        // Fresh read: this view is rendered beside `effective()`'s live
        // config attribution, so a stale store card ("current: A" next to
        // "active: B" after a CLI switch) is a self-contradicting UI.
        let state = self.store.state_after_reload(agent);
        let (effective, config_unreadable) = self.effective(agent);
        // 配置文件的 relay 配置归因：codex/kimi 可反推 id 精确匹配；claude 的 env
        // 无法反推，只要 store 有当前 provider 且文件有 relay 配置即归因 App 写入。
        let managed = effective.relay_active
            && state.current_provider_id.as_deref().is_some_and(|current| {
                match effective.provider_hint.as_deref() {
                    Some(hint) => hint == current,
                    None => state.providers.iter().any(|record| record.id == current),
                }
            });
        Ok(AcpProvidersView {
            providers: state
                .providers
                .iter()
                .map(|record| ProviderView {
                    id: record.id.clone(),
                    name: record.name.clone(),
                    base_url: record.base_url.clone(),
                    model: record.model.clone(),
                    wire_api: record.wire_api,
                    has_credential: record.validated_credential_pointer(agent).is_some(),
                    model_slots: record.model_slots.clone(),
                    context_window: record.context_window,
                    created_at: record.created_at.clone(),
                })
                .collect(),
            current_provider_id: state.current_provider_id.clone(),
            official_active: !effective.relay_active,
            external_active: effective.relay_active && !managed,
            env_conflicts: self.env_conflicts(agent),
            config_unreadable,
            effective_entries: if config_unreadable {
                Vec::new()
            } else {
                effective.entries
            },
            env_effective_entries: self.env_effective_entries(agent),
        })
    }

    /// Round-50 review: single home for the narrowed take-back the save arms
    /// (persist failure) and the under-lock bail arms share (round-49
    /// introduced it on the current arm; the
    /// non-current arm used to propagate with `?` and orphan the just-written
    /// key under a reference no record names — a retry generates a new id, so
    /// the orphan is never reclaimed). Narrowed read-compare-delete: the entry
    /// is deleted only while it still equals what THIS call wrote — a peer
    /// rotation landing in the window replaced that value and owns the entry
    /// now, so it is left alone.
    ///
    /// The value check reads the BACKEND (`get_authoritative`), never the
    /// plain `get`: this call's own `set` populated the process
    /// VALUE_CACHE, so a cached read always answers `wrote_value` and the
    /// guard could never fire — the take-back would then silently delete a
    /// peer process's committed secret. A read error keeps the safe
    /// direction (no delete: an unverifiable entry is never reclaimed).
    ///
    /// `surviving_owner` gates record OWNERSHIP, which the value check alone
    /// cannot see: the reference is deterministic, so replacing the key of an
    /// already-keyed provider overwrites the very slot its persisted record
    /// names, and after a persist failure that record survives unchanged and
    /// still advertises `has_credential: true`. Deleting the entry there
    /// strands the surviving record over an emptied keychain — its original
    /// value is already gone (overwritten by this call's write), so the
    /// delete would destroy the only live value. When `surviving_owner` names
    /// `wrote`, the entry is LIVE, not an orphan: this call's value stays,
    /// which is the outcome the pre-take-back shape left behind. Callers pass
    /// `None` only where the record is provably gone or its pointer provably
    /// cleared (the under-lock bail arms).
    fn take_back_untouched_key(
        &self,
        wrote: Option<&CredentialReference>,
        wrote_value: Option<&str>,
        surviving_owner: Option<&CredentialReference>,
    ) -> Option<String> {
        let (Some(wrote), Some(wrote_value)) = (wrote, wrote_value) else {
            return None;
        };
        if surviving_owner == Some(wrote) {
            return None;
        }
        // A skipped or failed take-back must be visible in the log AND in
        // the returned error: the guard read error leaves this call's
        // just-written key orphaned, and a failed delete strands it — both
        // are quieter than the peer-clobber they prevent, and the CLI has
        // no log sink (round-4-4 review; the IMA rollback reports failures
        // the same way). Returning the warning lets every caller append it
        // to the save error it is already propagating.
        let current = match self.credentials.get_authoritative(wrote) {
            Ok(current) => current,
            Err(error) => {
                let warning = format!(
                    "credential take-back skipped after the failed save: the authoritative read of {wrote:?} failed: {error}"
                );
                log::warn!("{warning}");
                return Some(warning);
            }
        };
        if current.as_deref() == Some(wrote_value) {
            if let Err(error) = self.credentials.delete(wrote) {
                let warning = format!(
                    "credential take-back after the failed save could not delete {wrote:?}: {error}"
                );
                log::warn!("{warning}");
                return Some(warning);
            }
        }
        None
    }

    /// Reverts a credential write after a failed save: prefers the shared
    /// peer-guarded restore record (restores the previous value / deletes a
    /// verified-absent write) and falls back to the take-back helper for
    /// lanes without a captured restore. Returns an in-band warning if the
    /// rollback itself failed.
    fn take_back_written_credential(
        &self,
        restore: &mut Option<CredentialRestore>,
        wrote: Option<&CredentialReference>,
        wrote_value: Option<&str>,
        surviving_owner: Option<&CredentialReference>,
    ) -> Option<String> {
        if let Some(restore) = restore.take() {
            return restore_credential_after_failed_commit(self.credentials.as_ref(), &restore)
                .err()
                .map(|failure| {
                    let reason = match failure {
                        CredentialRestoreFailure::PeerCheck(message)
                        | CredentialRestoreFailure::Restore(message)
                        | CredentialRestoreFailure::Delete(message) => message,
                    };
                    let warning = format!(
                        "credential rollback after the failed save could not restore {wrote:?}: {reason}"
                    );
                    log::warn!("{warning}");
                    warning
                });
        }
        self.take_back_untouched_key(wrote, wrote_value, surviving_owner)
    }

    /// Round-1 review M2: restores a pre-upsert DELETED key when the save
    /// failed and the surviving on-disk record still names the reference —
    /// the delete ran before the persist was attempted, so without this the
    /// record keeps advertising `has_credential: true` over an emptied
    /// keychain (the captured value is the only copy left). `reference` is
    /// the pointer the DELETE lane worked on (`None`: the record was keyless
    /// and nothing was destroyed). Fires only on the pointer the record
    /// actually names (`surviving_owner == Some(reference)`, the same
    /// ownership signal the take-back uses) AND only into a slot this
    /// call's delete actually emptied (round-2 M2: a peer write at the same
    /// reference owns the slot now); a keyless delete captured None and
    /// restores nothing. Returns the restore failure — if any — so the
    /// caller appends it to the error it is already propagating; a
    /// credential loss is never swallowed.
    fn restore_deleted_key_after_failed_save(
        &self,
        reference: Option<&CredentialReference>,
        deleted_key_value: Option<&str>,
        surviving_owner: Option<&CredentialReference>,
    ) -> Option<anyhow::Error> {
        let reference = reference?;
        let value = deleted_key_value?;
        if surviving_owner != Some(reference) {
            return None;
        }
        // Round-2 review M2: read-compare-write mirror of the take-back's
        // read-compare-delete — restore only into the slot this call's
        // delete emptied. A present value is a peer's committed write at
        // the same deterministic reference (a peer Replace's pointer never
        // moves, so no divergence guard sees it); overwriting it with the
        // stale captured value would silently revert a completed key
        // rotation the surviving record still advertises.
        // The read must be AUTHORITATIVE (round-5 review: same defect class
        // the take-back fixed): this call's own delete emptied the process
        // VALUE_CACHE entry, and the current arm's `api_key` probe between
        // the delete and the failed persist re-caches `None` for the
        // reference — a cache-served `get` would answer that stale `None`,
        // always pass the guard, and restore the captured value over a
        // peer's committed rotation. `get_authoritative` reads the backend
        // and only then re-caches, so the peer's secret is seen and the
        // restore skips.
        match self.credentials.get_authoritative(reference) {
            Ok(None) => {}
            Ok(Some(_)) => return None,
            Err(error) => return Some(anyhow::Error::from(error)),
        }
        self.credentials
            .set(reference, value)
            .err()
            .map(anyhow::Error::from)
    }

    /// store 持久化失败后的收口（save 生效臂与 switch 共用）：回滚已写入的
    /// CLI 配置（含 kimi 的 default_model），保持「失败 = 什么都没发生」语义；
    /// 回滚自身失败时如实附加到错误上，不无条件声称已回滚（复审 F3）。
    fn revert_after_persist_failure(
        &self,
        error: anyhow::Error,
        message: &str,
        writer: &dyn AgentConfigWriter,
        reverted: &ProviderTarget,
        official_default_model: Option<&str>,
    ) -> anyhow::Error {
        let mut context = message.to_string();
        match writer.revert_to_official(Some(reverted)) {
            Err(rollback) => {
                context = format!("{context}；回滚配置也失败: {rollback:#}");
            }
            Ok(()) => {
                if let Err(rollback) = writer.restore_default_model(official_default_model) {
                    context = format!("{context}；写回官方 default_model 也失败: {rollback:#}");
                }
            }
        }
        error.context(context)
    }

    pub fn save(
        &self,
        agent: &str,
        provider_id: Option<&str>,
        name: String,
        base_url: String,
        model: Option<String>,
        model_slots: Option<HashMap<String, String>>,
        context_window: Option<i64>,
        wire_api: ProviderWireApi,
        api_key: Option<String>,
        api_key_action: CredentialEditAction,
    ) -> Result<ProviderRecord> {
        validate_agent(agent)?;
        if wire_api == ProviderWireApi::Kimi && agent != "kimi" {
            anyhow::bail!("Kimi 原生协议仅适用于 Kimi Agent");
        }
        if let Some(window) = context_window {
            if window <= 0 {
                anyhow::bail!("上下文窗口必须是正整数");
            }
        }
        // codex 的 wire_api 固定为 responses（CLI 唯一合法值），记录统一归一为
        // openai（Responses 属 OpenAI 协议家族）；早期版本可能存过 anthropic。
        let wire_api = if agent == "codex" {
            ProviderWireApi::Openai
        } else {
            wire_api
        };
        // 细化模型槽位仅 Claude Code：必填（留空槽位会让 CC 子 agent 回落官方
        // 模型走官方流量）；其余 Agent 不支持，传了直接报错而非静默丢弃。
        let model_slots = match agent {
            "claude" => {
                let mut slots = std::collections::BTreeMap::new();
                let provided = model_slots.unwrap_or_default();
                for (slot, _) in CLAUDE_MODEL_SLOTS {
                    let value = provided
                        .get(slot)
                        .map(|value| value.trim().to_string())
                        .filter(|value| !value.is_empty())
                        .with_context(|| {
                            format!("Claude Code 的 {slot} 模型为必填项（缺省会走官方流量）")
                        })?;
                    slots.insert(slot.to_string(), value);
                }
                Some(slots)
            }
            _ => {
                if model_slots.as_ref().is_some_and(|slots| !slots.is_empty()) {
                    anyhow::bail!("细化模型槽位仅 Claude Code 支持");
                }
                None
            }
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            anyhow::bail!("Provider 名称不能为空");
        }
        validate_base_url(&base_url)?;
        let base_url = trim_base_url(&base_url);
        let existing = match provider_id {
            Some(id) => Some(
                self.store
                    .record_after_reload(agent, id)
                    .with_context(|| format!("Provider 不存在: {id}"))?,
            ),
            None => None,
        };
        let id = existing
            .as_ref()
            .map(|record| record.id.clone())
            .unwrap_or_else(generate_provider_id);
        let reference = CredentialReference::for_acp_provider(agent, &id);
        // The credential pointer the on-disk record ACTUALLY names. The
        // DELETE lane must derive from it, not from the deterministic slot
        // (round-51 review, aligned with the `models edit` rule): a keyless
        // record's delete must not touch the synthesized slot at all, and a
        // legacy/noncanonical stored pointer names where the real secret
        // lives — deleting or restoring the synthesized slot would orphan
        // it. Replace writes the deterministic canonical slot and stores that
        // pointer; KeepExisting keeps a live stored pointer (or writes the
        // deterministic slot only for a fresh/first key), storing the
        // pointer it kept or wrote.
        let stored_pointer = existing
            .as_ref()
            .and_then(|record| record.validated_credential_pointer(agent));
        // Round-40 review: track what THIS call wrote so the under-lock bail
        // below can take it back — a peer delete landing in the credential
        // window must not leave the just-written key in the keychain under a
        // reference no record names any more.
        let mut written_credential: Option<CredentialReference> = None;
        // The plaintext value THIS call wrote at `written_credential`. The
        // persist-failure take-back below re-reads the entry and only deletes
        // while it still holds this exact value (round-49 review).
        let mut written_key_value: Option<String> = None;
        // Commit-failure rollback for a credential write (Replace or the
        // KeepExisting fresh-key arm): restores the previous value / deletes
        // a verified-absent write through the shared peer-guarded restore.
        let mut written_restore: Option<CredentialRestore> = None;
        // Round-1 review M2 (the post-merge P2 reviewer's "preserve or
        // restore" mandate, its Delete case): a Delete destroys the owned
        // key BEFORE the upsert is attempted — if that upsert (or the
        // config apply) then fails, the unchanged on-disk record still
        // names the reference and advertises `has_credential: true` over
        // an emptied keychain, with the pre-failure value unrecoverable.
        // Captured here so the failure arms below can restore exactly what
        // the surviving record advertises; a keyless delete reads None and
        // restores nothing (nothing was destroyed).
        let mut deleted_key_value: Option<String> = None;
        // Round-32 review: the credential work is serialized through the
        // section lock — the SNAPSHOT, the keychain write/delete, and the
        // record commit form one critical section. It used to run BEFORE the
        // locks (it can park on a keychain prompt), which left this window
        // open: a CLI save for the SAME provider committed (rotated the
        // deterministic slot) between this call's previous-secret capture and
        // its own keychain write; this call's write then clobbered the
        // peer's committed value, and a failed record commit restored the
        // STALE captured previous over it — "checking only the last write"
        // (current == this call's write) cannot see a peer commit that landed
        // before the write. Every flock writer (GUI save, CLI save) runs THIS
        // function, so moving the work inside the lock closes the window for
        // all of them: a peer either finished completely before the capture
        // (the capture sees its value, the restore puts it back) or waits
        // behind this critical section. The known trade (round-37 review's
        // degrade path): a keychain prompt now parks while holding the
        // section, and a peer waiting longer than SECTION_LOCK_TIMEOUT
        // proceeds unlocked with a warning — the pre-lock shape had the same
        // degrade, only for a peer's whole credential window.
        // Round-48 test seam (moved by round-38 review item 4): parks between
        // the pre-lock read above and the lock acquisition below — the exact
        // window the pre-write revalidation re-checks, and the only window
        // where a peer's first-ever save for this record can complete while
        // this call has already decided on stale state. No-op unless the
        // gate was armed by a test.
        #[cfg(test)]
        self.divergence_gate.wait_while_armed();
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        // Round-37 review MAJOR: one flock across the fresh `current` read,
        // the vendor-config apply AND the store persist — same split-brain
        // closure as `switch` (a peer switch landing between the read and
        // the persist used to leave config/store disagreeing).
        let _section = self.store.section_lock();
        // Round-38 review item 4: revalidate BEFORE any keychain write. The
        // pre-lock `existing` clone can be stale: a peer's first-ever save
        // for this record can complete between that read and the lock
        // acquisition (the gate above parks a test worker exactly there).
        // Checking only AFTER the credential work let the stale editor write
        // its value over the peer's committed one and then skip recovery —
        // the surviving record owns the same deterministic reference, so the
        // ownership gate kept the failed edit's value effective. These
        // guards refuse the save before any keychain effect; the retry
        // re-reads everything fresh. A KeepExisting edit that writes no key
        // still carries the fresh pointer at `keep_existing_carry` below, so
        // it reconciles instead of refusing.
        let fresh_record = if provider_id.is_some() {
            self.store.record_fresh_locked(agent, id.as_str())
        } else {
            None
        };
        if provider_id.is_some() && fresh_record.is_none() {
            // Nothing has been written yet, so a plain honest bail suffices.
            return Err(anyhow::anyhow!("Provider 不存在: {id}"));
        }
        if let Some(fresh) = fresh_record.as_ref() {
            let fresh_pointer = fresh.validated_credential_pointer(agent);
            // Only a lane that would write or clear the credential must
            // refuse on a pointer move: Replace always writes the slot,
            // Delete removes the stored entry, and KeepExisting writes only
            // in its fresh-key arm (a keyless metadata edit carries the
            // fresh pointer below instead of overwriting it).
            let writes_credential = match api_key_action {
                CredentialEditAction::Replace | CredentialEditAction::Delete => true,
                CredentialEditAction::KeepExisting => api_key.is_some(),
            };
            if writes_credential && fresh_pointer != stored_pointer {
                return Err(anyhow::anyhow!(
                    "Provider {} 被并发修改（凭据已被另一端更改），请重试",
                    id
                ));
            }
        }
        let credential = match api_key_action {
            CredentialEditAction::Replace => {
                let key = api_key
                    .as_deref()
                    .with_context(|| "替换 Provider key 时 api_key 不能为空")?;
                // Replace writes the deterministic canonical slot
                // (`reference`) and stores that pointer on the record;
                // delete lanes target the pointer the record names (see
                // `stored_pointer` above). Disclosed residual (round-51
                // review): a record whose stored pointer is noncanonical
                // keeps its old entry in the keyring when the pointer moves
                // to the canonical slot at this write — nothing removes the
                // legacy slot and no warning fires. No shipped writer
                // produces noncanonical pointers (only hand-migrated store
                // files), the residue is the user's own keyring entry, and
                // deleting it here could race a peer that re-pointed between
                // the read above and this write — tracked with the #992
                // residue follow-ups.
                let unverified_message = "系统凭据库不可达，无法确认 Provider 现有凭据，拒绝覆盖；请恢复系统凭据访问后重试";
                let previous =
                    match capture_previous_credential(self.credentials.as_ref(), &reference) {
                        PreviousCredential::Present(value) => {
                            if stored_pointer.is_some()
                                && self.credentials.os_keyring_unreachable(&reference)
                            {
                                anyhow::bail!(unverified_message);
                            }
                            Some(value)
                        }
                        PreviousCredential::Absent => None,
                        PreviousCredential::Unreachable if stored_pointer.is_none() => None,
                        PreviousCredential::Unreachable => {
                            anyhow::bail!(unverified_message);
                        }
                        PreviousCredential::ReadFailed(message) => {
                            anyhow::bail!("读取 Provider 现有凭据失败，已拒绝覆盖：{message}");
                        }
                    };
                // Round-32 test seam: parks between the previous-secret
                // capture and the keychain write — the snapshot→write window
                // the section lock covers — so the two-controlled-writers
                // test can prove a peer save cannot complete inside it.
                // No-op unless armed by a test.
                #[cfg(test)]
                self.credential_snapshot_gate.wait_while_armed();
                self.credentials.set(&reference, key)?;
                written_credential = Some(reference.clone());
                written_key_value = Some(key.to_string());
                written_restore = Some(CredentialRestore::for_write(
                    reference.clone(),
                    previous,
                    key.to_string(),
                ));
                Some(reference.clone())
            }
            CredentialEditAction::KeepExisting => {
                // AUTHORITATIVE read (round-51 review): the plain `get`
                // answers the process VALUE_CACHE, which survives a peer
                // process's committed rotation for the same reference — a
                // cache-served "still there" would keep the pointer (and,
                // on the current arm, apply the cached value) over a key
                // the peer already replaced or deleted. A read ERROR
                // propagates instead of degrading into the fallthrough
                // arms: guessing from an unreadable keyring is how the
                // pointer ends up disconnected from the real keychain.
                //
                // The presence check consults the pointer the record NAMES
                // first (round-51 review follow-up, the same rule the
                // delete lanes obey): a legacy/noncanonical pointer names
                // where the real secret lives, so the old canonical-first
                // read answered an unrelated sentinel there and silently
                // RE-POINTED the record at it — the real key orphaned, the
                // advertised slot holding a value this provider never
                // authenticated with, and a caller-supplied fresh key
                // dropped on the floor. A keyless record names nothing: an
                // orphan sitting at the deterministic slot must not adopt
                // the record either. Only a record that names no pointer
                // falls through to the fresh-add arms below.
                let keep_named_pointer = match stored_pointer.as_ref() {
                    Some(pointer) => match self.credentials.get_authoritative(pointer)? {
                        Some(_) => true,
                        None if self.credentials.os_keyring_unreachable(pointer) => {
                            anyhow::bail!(
                                "系统凭据库不可达，无法确认 Provider 现有凭据，拒绝保留/写入；请恢复系统凭据访问后重试"
                            );
                        }
                        None => false,
                    },
                    None => false,
                };
                if keep_named_pointer {
                    stored_pointer.clone()
                } else {
                    match api_key {
                        Some(key) => {
                            let unverified_message = "系统凭据库不可达，无法确认 Provider 现有凭据，拒绝写入；请恢复系统凭据访问后重试";
                            let previous = match capture_previous_credential(
                                self.credentials.as_ref(),
                                &reference,
                            ) {
                                PreviousCredential::Present(value) => {
                                    if stored_pointer.is_some()
                                        && self.credentials.os_keyring_unreachable(&reference)
                                    {
                                        anyhow::bail!(unverified_message);
                                    }
                                    Some(value)
                                }
                                PreviousCredential::Absent => None,
                                PreviousCredential::Unreachable if stored_pointer.is_none() => None,
                                PreviousCredential::Unreachable => {
                                    anyhow::bail!(unverified_message);
                                }
                                PreviousCredential::ReadFailed(message) => {
                                    anyhow::bail!(
                                        "读取 Provider 现有凭据失败，已拒绝写入：{message}"
                                    );
                                }
                            };
                            self.credentials.set(&reference, &key)?;
                            written_credential = Some(reference.clone());
                            written_key_value = Some(key.to_string());
                            written_restore = Some(CredentialRestore::for_write(
                                reference.clone(),
                                previous,
                                key.to_string(),
                            ));
                            Some(reference.clone())
                        }
                        None => stored_pointer.clone(),
                    }
                }
            }
            CredentialEditAction::Delete => {
                // Round-6 review: capture the deleted value AUTHORITATIVELY.
                // The plain `get` is served from the process VALUE_CACHE: a
                // peer rotation landing after this process's last read stays
                // invisible there, so a failed persist would restore the
                // stale cached value over the real pre-delete secret. The
                // delete itself clears backend+cache afterwards. The lane
                // targets the pointer the record names (see `stored_pointer`
                // above): a keyless record captures nothing and touches no
                // slot.
                if let Some(pointer) = stored_pointer.as_ref() {
                    deleted_key_value = self.credentials.get_authoritative(pointer)?;
                    if deleted_key_value.is_none()
                        && self.credentials.os_keyring_unreachable(pointer)
                    {
                        anyhow::bail!(
                            "系统凭据库不可达，无法确认 Provider 现有凭据，拒绝删除；请恢复系统凭据访问后重试"
                        );
                    }
                    // Pre-commit: nothing has been written yet (no keyring
                    // write, no store upsert, no config apply), so a failed
                    // delete can PROPAGATE (round-51 review) — failing here
                    // leaves the configuration exactly as it was, while
                    // swallowing it stranded the still-live secret under a
                    // slot the saved record no longer names (untracked
                    // residue no explicit lane can find).
                    self.credentials.delete(pointer)?;
                }
                None
            }
        };
        let mut record = ProviderRecord {
            id,
            name,
            base_url,
            model,
            model_slots,
            context_window,
            wire_api,
            credential,
            created_at: existing
                .as_ref()
                .map(|record| record.created_at.clone())
                .unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
        };
        // Round-44 review: the KeepExisting arms decide from the keychain read
        // (an AUTHORITATIVE backend read since round-51 — a cache-served
        // "still there" would have kept a peer-rotated reference stale) and
        // the pre-lock record clone. A peer `--delete-key` landing before the
        // held lock removes the keychain entry AND clears the record's
        // credential; re-derive the carried reference from the fresh record
        // under the held lock so the upsert cannot resurrect a
        // `has_credential: true` whose keychain entry is already gone.
        let keep_existing_carry = matches!(api_key_action, CredentialEditAction::KeepExisting)
            && written_credential.is_none();
        // 编辑**生效中**的 Provider 必须同步重写 CLI 配置，否则 base_url/模型
        // 不生效、生效区展示陈旧（评审中危项）。与 switch 同锁防交错；current
        // 判定必须移入锁内（复审 N1）：否则「锁外判定 current==A → 并发 switch
        // 完成（config=B, current=B）→ 本线程持锁 apply A」会留下「CLI 配置=A、
        // store.current=B」的分裂态。Round-32 review: the lock was moved ahead
        // of the credential work (snapshot → write → commit as one critical
        // section), so this site directly reuses the two already-held locks.
        // Round-39 review: the update pre-check ran outside this flock (the
        // record read happens before it), so a peer delete landing in that
        // window used to be resurrected by `upsert_locked` — reporting
        // `has_credential: true` from the stale `existing` clone while the
        // real credential was already gone. Re-validate under the held lock:
        // updating a record a peer removed fails honestly instead. The
        // round-38 review moved the FIRST fresh read + divergence guards
        // ahead of the credential work, so under a held lock this re-read
        // cannot differ from the pre-write one; it remains as the second net
        // for the degraded section-lock path (round-37's SECTION_LOCK_TIMEOUT
        // valve), where a peer can land between the pre-write revalidation
        // and the commit — the ownership-gated take-back below still applies
        // to what this call wrote. The round-48 gate seam moved with the
        // revalidation: it now parks between the pre-lock read and the lock
        // acquisition.
        let fresh_record = if provider_id.is_some() {
            self.store.record_fresh_locked(agent, record.id.as_str())
        } else {
            None
        };
        if provider_id.is_some() && fresh_record.is_none() {
            // Take back exactly the key this call wrote (best-effort: the
            // primary job of this path is the honest bail). Same narrowed
            // read-compare-delete as the persist-failure arms: delete only
            // while the entry still holds THIS call's value, so a peer
            // rotation landing in the pre-lock credential window keeps its
            // entry. The DELETE action already removed its key; KeepExisting
            // without a write has nothing to remove. No surviving owner: the
            // record is gone from disk, so nothing names the reference.
            let take_back_warning = self.take_back_untouched_key(
                written_credential.as_ref(),
                written_key_value.as_deref(),
                None,
            );
            return Err(combine_save_warnings(
                anyhow::anyhow!("Provider 不存在: {}", record.id),
                take_back_warning,
                None,
            ));
        }
        // Round-46 review: the removed-record guard above covers a peer
        // deleting the whole record, but a peer `--delete-key` only clears
        // the record's credential POINTER while the record survives —
        // upserting our pre-lock pointer over it would resurrect
        // `has_credential: true` whose keychain entry the peer already
        // deleted (the round-44 fix closed this for the KeepExisting-carry
        // arm only). A peer Replace re-points the reference at the SAME
        // deterministic value, so only a genuine divergence lands here:
        // take back the key THIS call wrote and fail honestly; the retry
        // re-reads everything fresh.
        // Round-48 review MAJOR: the divergence oracle is "did the stored
        // pointer MOVE under us" (`fresh` vs the pre-lock `existing` clone),
        // NOT "does it differ from what this call wrote" — this call's own
        // upsert has not landed yet, so a record born keyless
        // (`existing.credential: None`) never equals `Some(wrote)` and
        // adding its first key used to deterministically bail here (and
        // delete the key this call had just written) with no peer involved.
        // Equal pointers — including both None — mean no peer credential
        // move happened, whatever this call wrote.
        if let Some(fresh) = fresh_record.as_ref() {
            let existing_pointer = existing
                .as_ref()
                .and_then(|record| record.validated_credential_pointer(agent));
            let fresh_pointer = fresh.validated_credential_pointer(agent);
            // The DELETE action has no `written_credential`: without this
            // guard a peer key-add landing between our pre-lock read and the
            // locked upsert was overwritten by `record.credential = None`,
            // orphaning the peer's committed secret. Every action that can
            // overwrite the stored pointer now takes the same divergence
            // bail; KeepExisting-carries (no write, no Delete) keep their
            // fresh-pointer carry below.
            let guard_divergence = written_credential.is_some()
                || matches!(api_key_action, CredentialEditAction::Delete);
            if fresh_pointer != existing_pointer && guard_divergence {
                // Round-49 review: the reference is deterministic for shipped
                // writers, so a genuine divergence usually moves the pointer
                // `Some → None` (peer cleared it) or `None → Some` (peer
                // first-key save). A legacy/noncanonical stored pointer adds
                // `Some(P) → Some(Q)`. The take-back is ownership-gated by the
                // fresh record: when the peer's new pointer is OUR written
                // slot (`surviving_owner == Some(wrote)`) the peer owns the
                // entry and it survives; when it is absent or points at a
                // different slot, our just-written key is a true orphan and
                // is reclaimed. Delete has nothing written to take back — it
                // already removed the old pointer's entry pre-lock, and the
                // fresh record names the peer's current state.
                let take_back_warning = written_credential.as_ref().map(|wrote| {
                    self.take_back_untouched_key(
                        Some(wrote),
                        written_key_value.as_deref(),
                        surviving_owner_under_lock(&fresh_record, agent),
                    )
                });
                return Err(combine_save_warnings(
                    anyhow::anyhow!(
                        "Provider {} 被并发修改（凭据已被另一端更改），请重试",
                        record.id
                    ),
                    take_back_warning.flatten(),
                    None,
                ));
            }
        }
        // Delete's pre-lock keyring delete removed the old value, but a
        // peer Replace at the SAME stored pointer during that window does
        // not move the pointer — the divergence guard above sees
        // `Some(P) == Some(P)` and would let this call upsert
        // `credential: None`, orphaning the peer's freshly committed secret.
        // Re-check the backend under the lock: anything present at the
        // pointer now is a peer's value and owns the slot.
        if matches!(api_key_action, CredentialEditAction::Delete)
            && let Some(pointer) = stored_pointer.as_ref()
            && fresh_record
                .as_ref()
                .and_then(|fresh| fresh.validated_credential_pointer(agent))
                .as_ref()
                == Some(pointer)
        {
            match self.credentials.get_authoritative(pointer) {
                Ok(Some(_)) => {
                    return Err(anyhow::anyhow!(
                        "Provider {} 被并发修改（凭据已被另一端替换），请重试",
                        record.id
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(combine_save_warnings(
                        anyhow::anyhow!(
                            "Provider {} 的凭据状态无法确认（读取失败: {error:#}），已中止删除",
                            record.id
                        ),
                        None,
                        self.restore_deleted_key_after_failed_save(
                            Some(pointer),
                            deleted_key_value.as_deref(),
                            Some(pointer),
                        ),
                    ));
                }
            }
        }
        if keep_existing_carry {
            // Borrow, don't move (round-2 M1): the failure arms below derive
            // the surviving owner from this same fresh record.
            record.credential = fresh_record
                .as_ref()
                .and_then(|fresh| fresh.validated_credential_pointer(agent));
        }
        if self.store.current_fresh_locked(agent).as_deref() == Some(record.id.as_str()) {
            // The key to apply follows the pointer the record names, not
            // the deterministic slot (round-51 review follow-up): after a
            // Delete the record is keyless and the deterministic slot may
            // still hold an untracked orphan, and a legacy/noncanonical
            // pointer names the real secret while the synthesized slot may
            // hold an unrelated sentinel.
            //
            // Every keyed current-provider save reads the key value
            // AUTHORITATIVELY (`record_api_key` -> `get_authoritative`, which
            // bypasses the process VALUE_CACHE) under the held section lock.
            // Pointer equality against the pre-lock record only proves the
            // slot identity, not value freshness: a peer Replace writes the
            // key BEFORE taking this section lock, so a value carried from
            // the pre-lock work could be obsolete. SECTION_LOCK_TIMEOUT
            // bounds how long a PEER waits for this section before proceeding
            // unlocked (with a warning); it does not bound this holder's own
            // keychain prompt duration. A read failure takes back any
            // just-written key rather than exiting bare.
            let key = match record.credential.as_ref() {
                None => None,
                Some(_) => match self.record_api_key(agent, &record) {
                    Ok(key) => key,
                    Err(error) => {
                        let surviving_owner = surviving_owner_under_lock(&fresh_record, agent);
                        let take_back_warning = self.take_back_written_credential(
                            &mut written_restore,
                            written_credential.as_ref(),
                            written_key_value.as_deref(),
                            surviving_owner,
                        );
                        let restore_error = self.restore_deleted_key_after_failed_save(
                            stored_pointer.as_ref(),
                            deleted_key_value.as_deref(),
                            surviving_owner,
                        );
                        return Err(combine_save_warnings(
                            error,
                            take_back_warning,
                            restore_error,
                        ));
                    }
                },
            };
            let writer = self.writer_for(agent)?;
            // Round-1 review m6 (a pre-existing leak, now uniform with the
            // persist arms below): a first-key / first-create write whose
            // CONFIG apply fails before any upsert propagated bare and left
            // an unowned keychain entry no record names. Same narrowed
            // take-back; the section lock is held and the divergence guard
            // passed, so the under-lock fresh record still names the
            // surviving owner. The M2 Delete restore rides the same arm — a
            // Delete whose config apply fails must not keep its key
            // destroyed either.
            if let Err(error) = writer.apply(&ProviderTarget::from_record(&record, key)) {
                let surviving_owner = surviving_owner_under_lock(&fresh_record, agent);
                let take_back_warning = self.take_back_written_credential(
                    &mut written_restore,
                    written_credential.as_ref(),
                    written_key_value.as_deref(),
                    surviving_owner,
                );
                let restore_error = self.restore_deleted_key_after_failed_save(
                    stored_pointer.as_ref(),
                    deleted_key_value.as_deref(),
                    surviving_owner,
                );
                return Err(combine_save_warnings(
                    error,
                    take_back_warning,
                    restore_error,
                ));
            }
            if let Err(error) = self.store.upsert_locked(agent, record.clone()) {
                // Round-49 review: a persist failure must not leave the
                // just-written key behind either. The take-back is a narrowed
                // read-compare-delete window: re-read the entry at the
                // reference and delete only while it still equals what THIS
                // call wrote — a peer rotation landing in the window replaced
                // that value and owns the entry now, so it is left alone.
                // Post-merge P2: the upsert failed, so the on-disk record is
                // unchanged and still names the pointer it named before this
                // call — when that pointer IS this call's reference (an
                // already-keyed provider), the entry is owned by the
                // surviving record and must NOT be taken back: the value this
                // call wrote stays in the slot, which is the credential the
                // record keeps advertising. Only a first-create / first-key
                // write (surviving pointer None) leaves a slot no record
                // names: a true orphan to reclaim.
                let surviving_owner = surviving_owner_under_lock(&fresh_record, agent);
                let take_back_warning = self.take_back_written_credential(
                    &mut written_restore,
                    written_credential.as_ref(),
                    written_key_value.as_deref(),
                    surviving_owner,
                );
                // Round-1 review M2: a Delete's persist failure must
                // RESTORE the key its surviving record still names (the
                // captured value is the only copy left). A failed restore
                // is appended to the rolled-back error, never swallowed.
                // The owner is the under-lock fresh record (round-2 M1): a
                // peer `--delete-key` clearing the pointer inside the
                // pre-lock window must not make this restore resurrect the
                // key the surviving record no longer names.
                let restore_error = self.restore_deleted_key_after_failed_save(
                    stored_pointer.as_ref(),
                    deleted_key_value.as_deref(),
                    surviving_owner,
                );
                // store 持久化失败：回滚配置写入（含 kimi 的 default_model），
                // 保持「失败 = 什么都没发生」语义。回滚失败如实附加（复审 F3）。
                let reverted = self.revert_after_persist_failure(
                    error,
                    "保存失败：配置已写入但无法保存 Provider 状态，已尝试回滚配置；请检查磁盘后重试",
                    writer.as_ref(),
                    &ProviderTarget::from_record(&record, None),
                    // Fresh read under the held section lock: the rollback
                    // restores the official login state, which is whatever
                    // the disk holds now, not what this process booted with.
                    self.store
                        .official_default_model_fresh_locked(agent)
                        .as_deref(),
                );
                return Err(combine_save_warnings(
                    reverted,
                    take_back_warning,
                    restore_error,
                ));
            }
        } else {
            if let Err(error) = self.store.upsert_locked(agent, record.clone()) {
                // Round-50 review: the round-49 take-back covered only the
                // current-provider arm; this arm propagated with `?` and
                // left the just-written key behind under a reference no
                // record names (a retry generates a new id, so the orphan
                // is never reclaimed). Same narrowed read-compare-delete:
                // a peer rotation landing in the window replaced that
                // value and owns the entry now, so it is left alone.
                // Post-merge P2, same ownership gate as the current arm: an
                // already-keyed provider's persist failure leaves the
                // on-disk record naming this call's reference, so the entry
                // is LIVE and stays; only an unowned (first-create /
                // first-key) slot is reclaimed.
                let surviving_owner = surviving_owner_under_lock(&fresh_record, agent);
                let take_back_warning = self.take_back_written_credential(
                    &mut written_restore,
                    written_credential.as_ref(),
                    written_key_value.as_deref(),
                    surviving_owner,
                );
                // Round-1 review M2: same Delete restore as the current
                // arm — the surviving on-disk record still names the
                // reference, so the destroyed key is written back before
                // the persist error propagates. Same round-2 M1 rule: the
                // owner comes from the under-lock fresh record, so a peer
                // pointer-clear inside the pre-lock window cannot turn the
                // restore into a resurrection.
                let restore_error = self.restore_deleted_key_after_failed_save(
                    stored_pointer.as_ref(),
                    deleted_key_value.as_deref(),
                    surviving_owner,
                );
                return Err(combine_save_warnings(
                    error,
                    take_back_warning,
                    restore_error,
                ));
            }
        }
        Ok(record)
    }

    /// 删除 Provider。若删除的是当前 Provider：**先回退 CLI 配置**（成功后才
    /// 删除 store 记录与凭据）——避免「配置残留 pv-* 但 store 已无记录、
    /// 无法再通过 App 恢复」的状态（M1 delete 路径）。
    pub fn delete(&self, agent: &str, provider_id: &str) -> Result<ProviderRemoval> {
        validate_agent(agent)?;
        // 删除当前 Provider 会回退 CLI 配置：与 switch/save 同锁，防交错。
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        // Round-37 review MAJOR: one flock across the whole decision — the
        // `was_current` read, the revert arm AND the record removal. Under
        // per-primitive locks a peer switch landing between the fresh read
        // and the removal made the restart/revert decision stale (and its
        // own config apply could interleave with this revert).
        let _section = self.store.section_lock();
        let was_current = self.store.current_fresh_locked(agent).as_deref() == Some(provider_id);
        // Fresh read under the held section lock: the revert input must
        // describe the record on disk, not the one at boot. A stale record
        // survives the codex revert's equality gate (the top level `model`
        // is only removed when it equals the reverted record's), leaving a
        // removed provider's model name pointed at official auth.
        let removed = self.store.record_fresh_locked(agent, provider_id);
        if was_current {
            // 已持双锁：调 fresh 实现，避免重复加锁（flock 与
            // parking_lot 都非可重入）。显式传入 removed：记录存在时以它为
            // revert 目标；不存在时（Some/None 两臂原语义）回退到
            // current 的 fresh read。
            self.switch_official_locked(agent, removed)?;
        }
        let removed = self.store.remove_locked(agent, provider_id)?;
        let mut keyring_warning = None;
        if let Some(removed_record) = removed.as_ref() {
            // Round-46 note: this keychain delete intentionally stays inside
            // the section: deleting after releasing the lock would race a
            // peer writer at the same pointer. The pointer comes from the
            // REMOVED record itself (round-51 review, aligned with the
            // `models edit` rule): a keyless record names no slot, so its
            // delete must not touch the synthesized slot a legacy writer or
            // a peer re-create could own, and a noncanonical stored pointer
            // names where the real secret lives — deleting the synthesized
            // slot would orphan it. The delete targets an already-ACL'd
            // item (no unlock prompt class), and the section-lock degrade
            // remains the bounded safety valve.
            if let Some(pointer) = removed_record.validated_credential_pointer(agent) {
                // Delete FIRST: SystemCredentialStore probes lazily inside
                // secrets_for, so a pre-delete os_keyring_unreachable check
                // reads false on any fresh instance that has not touched this
                // service yet. delete triggers the probe; under file fallback
                // its Ok only says the fallback blob was updated, and the
                // post-delete flag distinguishes that from an OS-keyring delete.
                let delete_result = self.credentials.delete(&pointer);
                if self.credentials.os_keyring_unreachable(&pointer) {
                    let warning = format!(
                        "provider {provider_id} removed from {agent}, but its stored credential \
                         could not be verified: the OS keyring is unreachable and the entry may \
                         remain in the keyring (repair keyring access and remove it manually, or \
                         use CODEWHALE_SECRET_BACKEND=file)"
                    );
                    log::warn!("{warning}");
                    keyring_warning = Some(warning);
                } else if let Err(error) = delete_result {
                    // Round-51 review: the commit-first ordering is kept (the
                    // store record is already removed and a current-provider
                    // revert already applied), so this failure can neither fail
                    // the removal nor roll it back — but it must not be silent
                    // either (the old `.ok()` reported success while the secret
                    // survived untracked). It is returned IN BAND so every
                    // surface can render it (the CLI terminal has no log sink,
                    // so `log::warn!` alone never reaches it) and logged for
                    // the app-log channel the GUI lanes use.
                    let warning = format!(
                        "provider {provider_id} removed from {agent}, but its stored credential \
                         could not be deleted from the keyring: {error}"
                    );
                    log::warn!("{warning}");
                    keyring_warning = Some(warning);
                }
            }
        }
        Ok(ProviderRemoval {
            removed,
            keyring_warning,
        })
    }

    /// 切换 Provider：写入 CLI 配置文件 → store 持久化。失败不报成功。
    /// 切换前记录官方 default_model，供恢复官方登录时写回。
    ///
    /// apply 成功后若 store 持久化失败，**回滚配置文件**，避免出现
    /// 「UI 显示未切换、实际配置已改」的分裂状态。
    pub fn switch(&self, agent: &str, provider_id: &str) -> Result<()> {
        validate_agent(agent)?;
        // 全程持 per-agent 锁：apply 与 store 持久化之间互斥，防双 switch
        // 交错（评审中危项）。
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        // Test seam: parks before the cross-process section lock so a test
        // can land a same-pointer key rotation between switch entry and the
        // authoritative under-lock read below. Idle outside armed tests.
        #[cfg(test)]
        self.divergence_gate.wait_while_armed();
        // One cross-process section flock spans the fresh record read, the
        // authoritative key read, the vendor-config apply AND the store
        // persist. Pointer equality against a pre-lock peek never proves key
        // VALUE freshness (peer Replace writes the key before acquiring this
        // section lock), so the value is read AUTHORITATIVELY via
        // `record_api_key` (`get_authoritative`, bypassing VALUE_CACHE) from
        // the fresh record's validated pointer under the lock — matching the
        // current-provider save arm. A read error propagates BEFORE
        // `writer.apply` (no bogus/None key is written on a failed read).
        // `record_api_key` returns typed `ProviderKeyUnavailableError` on an
        // unreachable OS keyring; its `None` is therefore a verified/keyless
        // miss (`ProviderKeyMissingError`). A keyless record names no pointer
        // and never probes or touches the keyring. SECTION_LOCK_TIMEOUT bounds a PEER's wait for
        // this section (after which the peer proceeds unlocked with a
        // warning); it does not bound this holder's keychain prompt duration.
        let _section = self.store.section_lock();
        // Fresh read under the section lock: a stale in-memory record could
        // apply a provider a peer process already removed (the CLI's boot
        // can be hours old); the persist-side existence re-check below is
        // the second half of the same guard.
        let record = self
            .store
            .record_fresh_locked(agent, provider_id)
            .with_context(|| format!("Provider 不存在: {provider_id}"))?;
        // `record_api_key` returns typed `ProviderKeyUnavailableError` on an
        // unreachable-keyring miss; a `None` from it is a verified/keyless miss.
        let key = match self.record_api_key(agent, &record)? {
            Some(key) => key,
            None => return Err(ProviderKeyMissingError(record.id.clone()).into()),
        };
        let writer = self.writer_for(agent)?;
        // 官方 default_model 只在首次切换时记录；连切 A→B 时 config 的
        // default_model 已是受管值（读到 None），必须**保留 store 旧值**，
        // 否则恢复官方时登录态断裂（N5）。
        let official_default_model = match writer.current_default_model()? {
            Some(value) => Some(value),
            // Fresh read: this value is persisted verbatim by
            // `set_switch_state` below, so a stale in-memory `None` (the
            // GUI booted before a CLI switch recorded the official model)
            // would overwrite the disk value and break the later
            // official-login restore — kimi's `default_model` is the
            // concrete casualty.
            None => self.store.official_default_model_fresh_locked(agent),
        };
        writer.apply(&ProviderTarget::from_record(&record, Some(key)))?;
        // 单次持久化写入切换状态（低危 3：两步 persist 会留下半切换态）。
        let persisted = self.store.set_switch_state_locked(
            agent,
            Some(provider_id),
            official_default_model.as_deref(),
        );
        if let Err(error) = persisted {
            // 回滚配置写入，保持「失败 = 什么都没发生」语义；kimi 的 apply 会
            // 覆盖 default_model，必须一并写回官方值，否则官方登录态断裂。
            // 回滚本身失败时如实附加，不无条件声称已回滚（复审 F3）。
            return Err(self.revert_after_persist_failure(
                error,
                "切换 Provider 失败：配置已写入但无法保存切换状态，已尝试回滚配置；请检查磁盘后重试",
                writer.as_ref(),
                &ProviderTarget::from_record(&record, None),
                official_default_model.as_deref(),
            ));
        }
        Ok(())
    }

    /// 恢复官方登录：只删除本功能写入的键/表，并写回切换前记录的官方
    /// default_model（Kimi 必需，否则官方登录态会因 default_model 缺失断裂）。
    pub fn switch_official(&self, agent: &str) -> Result<()> {
        validate_agent(agent)?;
        // 与 switch/save/delete 同锁：防「恢复官方」与并发切换 Provider 交错
        // 出现「配置已回官方、store.current=B」的分裂态（复审 F2）。
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        // Round-37 review MAJOR: the flock spans the reads and the config
        // rewrite plus the store write, like `switch`.
        let _section = self.store.section_lock();
        self.switch_official_locked(agent, None)
    }

    /// 无锁内部实现：调用方必须已持 per-agent 切换锁 AND the cross-process
    /// section flock（delete / switch_official 持双锁后调用）。
    /// `revert` 传 `Some(record)` 时跳过 store 读取、直接以该记录为 revert
    /// 目标——delete 回退当前 Provider：显式传入被删记录供 revert 精确清理
    /// （例如 codex 顶层 model 只在与被删 Provider 的 model 相同时删除）；
    /// `None` 时 store 读取走 reload 后的 fresh read（配置/表分裂态的同一
    /// 纪律）。
    // Round-40 review: the public lock-then-delegate wrapper is gone —
    // `delete`'s revert arm is the only caller and it already holds both
    // locks, so the wrapper had no live caller and a second entry point
    // into the locked region is one more way to bypass the discipline.
    fn switch_official_locked(&self, agent: &str, revert: Option<ProviderRecord>) -> Result<()> {
        let record = match revert {
            Some(record) => Some(record),
            None => self.store.current_and_record_fresh_locked(agent),
        };
        let reverted = record.map(|record| ProviderTarget::from_record(&record, None));
        // Same fresh-read discipline as the revert target: this value is
        // written back verbatim by `restore_default_model`, so deciding it
        // from a stale memory copy would silently skip the restore (or, via
        // `switch`, persist the stale `None` over a CLI-written value).
        let official_default_model = self.store.official_default_model_fresh_locked(agent);
        let writer = self.writer_for(agent)?;
        writer.revert_to_official(reverted.as_ref())?;
        writer.restore_default_model(official_default_model.as_deref())?;
        self.store.set_current_locked(agent, None)?;
        Ok(())
    }

    /// 导出为 JSON（**含明文 key**，调用方必须警示用户；文件仅保存在本机）。
    pub fn export(&self, agent: &str) -> Result<String> {
        validate_agent(agent)?;
        #[derive(Serialize)]
        struct ExportEntry {
            id: String,
            name: String,
            base_url: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            model: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            model_slots: Option<std::collections::BTreeMap<String, String>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            context_window: Option<i64>,
            wire_api: ProviderWireApi,
            #[serde(skip_serializing_if = "Option::is_none")]
            api_key: Option<String>,
        }
        let mut entries = Vec::new();
        for record in &self.store.state_after_reload(agent).providers {
            entries.push(ExportEntry {
                id: record.id.clone(),
                name: record.name.clone(),
                base_url: record.base_url.clone(),
                model: record.model.clone(),
                model_slots: record.model_slots.clone(),
                context_window: record.context_window,
                wire_api: record.wire_api,
                // The pointer the record names, not the deterministic slot
                // (round-51 review follow-up): a legacy record exports its
                // REAL key, and a keyless record exports nothing even when
                // an orphan sits at the synthesized slot — exporting that
                // orphan attached a working secret to a provider that no
                // longer owns it.
                api_key: self.record_api_key(agent, record)?,
            });
        }
        serde_json::to_string_pretty(&entries).context("序列化 Provider 导出失败")
    }

    pub fn import(&self, agent: &str, json: &str) -> Result<ImportResult> {
        validate_agent(agent)?;
        // 同时接受 snake_case（App 导出格式）与 camelCase（表单提示/手写格式），
        // 避免「按提示填写却被跳过」的格式矛盾。
        #[derive(Deserialize)]
        struct ImportEntry {
            #[serde(default)]
            id: String,
            name: String,
            #[serde(alias = "baseUrl", default)]
            base_url: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(alias = "modelSlots", default)]
            model_slots: Option<HashMap<String, String>>,
            #[serde(alias = "contextWindow", default)]
            context_window: Option<i64>,
            #[serde(alias = "wireApi", default)]
            wire_api: Option<ProviderWireApi>,
            #[serde(alias = "apiKey", default)]
            api_key: Option<String>,
        }
        let entries: Vec<ImportEntry> =
            serde_json::from_str(json).context("导入文件不是有效的 Provider JSON")?;
        let mut result = ImportResult::default();
        for entry in entries {
            // context_window ≤ 0 会写坏 kimi 配置（max_context_size 必须为正，
            // 评审中危项）；名称/地址非法一并跳过。
            if entry.name.trim().is_empty()
                || validate_base_url(&entry.base_url).is_err()
                || entry.context_window.is_some_and(|window| window <= 0)
            {
                result.skipped += 1;
                continue;
            }
            // id 冲突（已存在或格式非法——仅前缀匹配不够，非法字符会写进 TOML
            // 表名）时重新生成并告警。冲突判定走 reload 后的 fresh read：仅读
            // 内存会让本进程启动后对端新增的同 id 条目被静默覆盖。这里的
            // 预检与其后的插入仍隔着自己的一小段窗口（两把锁之间），真正的
            // 并发导入竞争由 `insert_if_absent` 的同锁原子检查兜底——输家
            // 计入 id_conflicts，全程不触碰 keyring（凭据写入在赢得 id 之后，
            // round-37 审阅：引用是 (agent, id) 的纯函数，输家若先写后删会
            // 连带删掉赢家记录指向的共享条目）。
            let id = if entry.id.starts_with(PROVIDER_ID_PREFIX)
                && entry.id.len() <= 64
                && entry
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && self.store.record_after_reload(agent, &entry.id).is_none()
            {
                entry.id.clone()
            } else {
                result.id_conflicts += 1;
                generate_provider_id()
            };
            let reference = CredentialReference::for_acp_provider(agent, &id);
            // 细化模型槽位仅 claude 使用：导入缺槽位时用条目 model 兜底填充，
            // 既无槽位又无 model 的 claude 条目按无效跳过（必填约束同 save）。
            let model_slots = if agent == "claude" {
                let provided = entry.model_slots.unwrap_or_default();
                let mut slots = std::collections::BTreeMap::new();
                let mut complete = true;
                for (slot, _) in CLAUDE_MODEL_SLOTS {
                    let value = provided
                        .get(slot)
                        .map(|value| value.trim().to_string())
                        .filter(|value| !value.is_empty())
                        .or_else(|| entry.model.clone());
                    match value {
                        Some(value) => {
                            slots.insert(slot.to_string(), value);
                        }
                        None => {
                            complete = false;
                            break;
                        }
                    }
                }
                if !complete {
                    result.skipped += 1;
                    continue;
                }
                Some(slots)
            } else {
                None
            };
            let entry_name = entry.name.trim().to_string();
            // per-entry 错误收集：任一条目失败不中断整批，最后汇总（复审低危 2）。
            // Round-37 review MAJOR: win the id FIRST, write the credential
            // second. The credential reference is a pure function of
            // (agent, provider_id), so when two importers race the same id
            // they share ONE keyring entry — under the old
            // credential-then-insert order the loser's cleanup deleted the
            // shared entry the winner's record points at (and the loser's
            // `set` had already overwritten the winner's key value).
            // Insert-first means the loser never touches the keyring at
            // all; the winner writes its key after its record landed.
            let credential = entry.api_key.as_ref().map(|_| reference.clone());
            match self.store.insert_if_absent(
                agent,
                ProviderRecord {
                    id: id.clone(),
                    name: entry_name.clone(),
                    base_url: trim_base_url(&entry.base_url),
                    model: entry.model,
                    model_slots,
                    context_window: entry.context_window,
                    wire_api: entry.wire_api.unwrap_or_default(),
                    credential: credential.clone(),
                    created_at: chrono::Utc::now().to_rfc3339(),
                },
            ) {
                // Round-42 review: `imported` is counted only AFTER the
                // credential write below — the rollback arm used to leave
                // the pre-incremented count standing, so a credential
                // failure reported the entry as both imported and skipped.
                Ok(true) => {}
                Ok(false) => {
                    // Lost the check→act race (round-36 review): a peer
                    // import landed the same id between this loop's fresh
                    // pre-check and the insert's critical section. The
                    // atomic insert wrote nothing and this path never
                    // touched the keyring — the shared reference keeps the
                    // WINNER's key intact (the previous order's loser
                    // cleanup deleted it). Account the entry as an id
                    // conflict plus a skip; the peer's record stands,
                    // un-replaced.
                    result.id_conflicts += 1;
                    result.skipped += 1;
                    continue;
                }
                Err(error) => {
                    result
                        .errors
                        .push(format!("保存 {entry_name} 失败: {error:#}"));
                    result.skipped += 1;
                    continue;
                }
            }
            // We won the id: materialize the credential the record now
            // references. A failure rolls OUR record back together with the
            // keyring entry. The id was ours alone at the insert, but the
            // window is not microscopic (the keyring write itself can park
            // on a keychain prompt), so a peer `save` addressing this id
            // before the rollback lands can lose the record it just saw —
            // the residual the round-38 review named; strictly narrower
            // than the pre-round-37 order, where the keyring was touched
            // before the id was won at all.
            if let Some(key) = &entry.api_key
                && let Err(error) = self.credentials.set(&reference, key)
            {
                let _ = self.store.remove(agent, &id);
                if let Err(delete_error) = self.credentials.delete(&reference) {
                    log::warn!(
                        "import rollback could not delete the credential for {entry_name}: {}",
                        delete_error.user_message()
                    );
                    result.errors.push(format!(
                        "回滚 {entry_name} 密钥失败: {}",
                        delete_error.user_message()
                    ));
                }
                result
                    .errors
                    .push(format!("写入 {entry_name} 密钥失败: {error:#}"));
                result.skipped += 1;
                continue;
            }
            result.imported += 1;
        }
        Ok(result)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported: usize,
    pub id_conflicts: usize,
    pub skipped: usize,
    /// per-entry 错误明细（凭据写入/落盘失败），前端可展示（复审低危 2）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// 写入器共享的常量与助手（供各 writer 使用，避免重复定义）。
pub(crate) fn kimi_default_model() -> &'static str {
    KIMI_DEFAULT_MODEL
}

pub(crate) fn kimi_default_context_size() -> i64 {
    KIMI_DEFAULT_CONTEXT_SIZE
}

/// 测试脚手架（providers 各写入器测试共用）：按测试线程名（= 测试函数名）
/// 区分目录——cargo 并行跑多个测试时，同进程不同测试若共用 `{pid}` 目录会
/// 互删文件（评审发现 27 failed）。`prefix` 由调用方按写入器区分。
#[cfg(test)]
fn writer_test_dir(prefix: &str) -> PathBuf {
    let test = std::thread::current()
        .name()
        .unwrap_or_default()
        .replace(['/', '\\', ':'], "_");
    let dir = std::env::temp_dir().join(format!("{prefix}-{test}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// 测试用 ProviderTarget 夹具（各写入器测试共用）：中转语义的公共字段
/// （名称 / api_key / 无槽位 / 无上下文窗口）收敛于此，base_url / model /
/// wire_api 按 provider 差异传参。
#[cfg(test)]
fn fixture_target(
    provider_id: &str,
    base_url: &str,
    model: &str,
    wire_api: ProviderWireApi,
) -> ProviderTarget {
    ProviderTarget {
        provider_id: provider_id.into(),
        name: "中转".into(),
        base_url: base_url.into(),
        model: Some(model.into()),
        model_slots: None,
        context_window: None,
        wire_api,
        api_key: Some("test-api-key-1234567890".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::atomic::AtomicBool;

    fn tmp_store(dir: &Path) -> AcpProvidersStore {
        let path = dir.join("acp-providers.json");
        AcpProvidersStore {
            path,
            agents: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Temp directory named after the running test (thread name with path
    /// separators flattened), recreated fresh per call so parallel tests
    /// never share a section-lock directory. `tag` keeps every historical
    /// on-disk directory name byte-identical.
    fn section_test_dir(tag: &str) -> PathBuf {
        let current = std::thread::current();
        let test = current
            .name()
            .unwrap_or_default()
            .replace(['/', '\\', ':'], "_");
        let dir = std::env::temp_dir().join(format!("{tag}{test}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Test `ProviderRecord` factory shared by the section/store tests
    /// below; `created_at` is a fixed marker no assertion reads, so the
    /// per-test copies this hoist replaced could not drift invisibly.
    fn record(id: &str, name: &str) -> ProviderRecord {
        ProviderRecord {
            id: id.into(),
            name: name.into(),
            base_url: "https://api.example.com/v1".into(),
            model: None,
            model_slots: None,
            context_window: None,
            wire_api: ProviderWireApi::Openai,
            credential: None,
            created_at: "2026-09-30T00:00:00Z".into(),
        }
    }

    /// Whether any file under `dir` contains `needle` (lossy text read).
    /// The orphan-reclamation pin uses this to stay independent of the file
    /// secret backend's on-disk layout.
    fn tree_contains_string(dir: &Path, needle: &str) -> bool {
        fn walk(dir: &Path, needle: &str) -> std::io::Result<bool> {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    if walk(&path, needle)? {
                        return Ok(true);
                    }
                } else if fs::read(&path)
                    .map(|bytes| String::from_utf8_lossy(&bytes).contains(needle))
                    .unwrap_or(false)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        walk(dir, needle).unwrap_or(false)
    }

    /// Locked env + isolated HOME for the tests that drive the real
    /// `ProviderManager` over the file secret backend. Returns the guards
    /// AND the home dir: dropping the guards inside the helper would release
    /// the env lock at helper exit and un-serialize the unsafe writes below
    /// (a bare returned `PathBuf` cannot keep them alive), so the caller
    /// binds the whole tuple. `tag` keeps every historical on-disk home
    /// name byte-identical.
    fn locked_provider_env(
        tag: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        crate::platform::test_support::EnvRestore,
        PathBuf,
    ) {
        let (lock, env) = crate::platform::test_support::locked_env(&[
            "PINVOU3_HOME",
            "HOME",
            "CODEWHALE_HOME",
            "CODEWHALE_SECRET_BACKEND",
            "DEEPSEEK_SECRET_BACKEND",
        ]);
        let home = std::env::temp_dir().join(format!(
            "acp-providers-test-{tag}-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        // SAFETY: locked_env holds platform::paths::tests::ENV_LOCK; env
        // writes are serialized in-process.
        unsafe {
            std::env::set_var("PINVOU3_HOME", &home);
            std::env::set_var("HOME", &home);
            std::env::set_var("CODEWHALE_HOME", &home);
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
        }
        (lock, env, home)
    }

    /// The reload→mutate→persist section is serialized ACROSS processes:
    /// while another process holds the section lock, a mutator here waits
    /// instead of renaming its own snapshot over the peer's just-committed
    /// write (the lost-update window the in-process write guard left open).
    #[test]
    fn mutators_wait_for_another_process_holding_the_section_lock() {
        let dir = section_test_dir("acp-providers-test-");
        let cli = tmp_store(&dir);

        // An external "process" (any holder of the same lock file) owns the
        // section.
        let lock_path = dir.join("acp-providers.json.lock");
        let holder = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .unwrap();
        holder.lock().unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let done_in = done.clone();
        // The worker signals right before entering the mutator, so the
        // bounded-wait assertion below cannot pass vacuously (a bare sleep
        // lets the assertion pass when the worker has not reached the lock
        // yet — round-37 review).
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let cli = cli;
            ready_tx.send(()).unwrap();
            cli.upsert("codex", record("pv-cli", "CLI record")).unwrap();
            done_in.store(true, Ordering::SeqCst);
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must reach the mutator");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            !done.load(Ordering::SeqCst),
            "the mutator must wait while the section lock is held elsewhere"
        );
        holder.unlock().unwrap();
        worker.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Round-32 review: the credential SNAPSHOT, the keychain write and the
    /// record commit are one section-lock critical section, so a CLI save of
    /// the SAME provider can no longer commit between the desktop save's
    /// previous-secret capture and its keychain write. Two controlled writers
    /// replay the reviewer's ordering: writer 1 parks inside that window
    /// (snapshot taken, write not yet landed) while a peer save of the same
    /// provider runs; the peer must be unable to capture, write, or commit
    /// there. When writer 1's record commit then FAILS, its rollback restores
    /// the value it captured — correct, because no peer value could land
    /// inside the serialized window — and the peer's subsequent save runs on
    /// top of the rolled-back state and commits cleanly. On the pre-fix shape
    /// the peer's pre-lock credential work completed inside the parked window
    /// (its rotation landed mid-park) and writer 1's stale-previous rollback
    /// then destroyed the peer's committed secret.
    #[test]
    #[cfg(unix)]
    fn peer_save_cannot_commit_inside_the_desktop_snapshot_window() {
        use std::os::unix::fs::PermissionsExt;

        let root = section_test_dir("snapshot-window-two-writers-");
        let store_double = Arc::new(RecordingCredentialStore::new());
        // The bootstrap save must run on a gate-IDLE manager: the armed gate
        // parks the Replace lane between capture and write, so seeding state
        // through the writers' manager would deadlock before the test even
        // starts. Both managers share the same store file, and every mutator
        // reloads from disk first.
        let bootstrap = ProviderManager::new_for_test(&root, store_double.clone());
        let created = bootstrap
            .save(
                "codex",
                None,
                "Rotation Target".into(),
                "https://rotation.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-v0-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let (manager, snapshot_gate) =
            ProviderManager::new_for_test_with_armed_snapshot_gate(&root, store_double.clone());
        let manager = Arc::new(manager);
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        assert_eq!(
            store_double
                .get_authoritative(&reference)
                .unwrap()
                .as_deref(),
            Some("sk-v0-original"),
            "bootstrap state: the original secret sits at the canonical slot"
        );

        // Writer 1 (the desktop save): parks between its previous-secret
        // capture and its keychain write, holding the switch + section locks.
        let writer1_manager = manager.clone();
        let created_id = created.id.clone();
        let writer1 = std::thread::spawn(move || {
            writer1_manager.save(
                "codex",
                Some(&created_id),
                "Rotation Target".into(),
                "https://rotation.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-v1-desktop".into()),
                CredentialEditAction::Replace,
            )
        });
        assert!(
            snapshot_gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "writer 1 must reach the parked snapshot window"
        );
        assert_eq!(
            store_double
                .get_authoritative(&reference)
                .unwrap()
                .as_deref(),
            Some("sk-v0-original"),
            "writer 1 is parked AFTER its snapshot but BEFORE its write: the slot still holds v0"
        );

        // Writer 2 (the CLI save of the same provider): must not be able to
        // capture, write, or commit inside writer 1's critical section. It
        // gets its OWN rendezvous gate (round-38 review item 6): a shared
        // gate let writer 2 park on the Released state after writer 1's
        // locks dropped but before the test could re-arm, and the re-arm
        // overwrote Arrived without waking the sleeping writer — the
        // bounded wait expired, release was skipped and join hung forever.
        // Distinct gates keep the two rendezvous independent; the wake on
        // wait_until_arrived timeout below bounds the join even if a park
        // is missed.
        let done = Arc::new(AtomicBool::new(false));
        let done_in = done.clone();
        let writer2_id = created.id.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let (writer2_manager, writer2_gate) =
            ProviderManager::new_for_test_with_armed_snapshot_gate(&root, store_double.clone());
        let writer2 = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let result = writer2_manager.save(
                "codex",
                Some(&writer2_id),
                "Rotation Target".into(),
                "https://rotation.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-v2-cli".into()),
                CredentialEditAction::Replace,
            );
            done_in.store(true, Ordering::SeqCst);
            result
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("writer 2 must start");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            !done.load(Ordering::SeqCst),
            "the peer save must not complete inside writer 1's parked snapshot window"
        );
        assert_eq!(
            store_double
                .get_authoritative(&reference)
                .unwrap()
                .as_deref(),
            Some("sk-v0-original"),
            "the peer must not even write its key inside the window"
        );

        // Writer 1's record commit fails (read-only data dir). Its rollback
        // restores the value it captured — no peer value could land inside
        // the serialized window, so the stale-previous hazard cannot fire.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(root.join(".persist-fault-probe"), b"x").is_err();
        assert!(
            fault_induced,
            "chmod read-only must be enforced on this host"
        );
        snapshot_gate.release();
        let _writer1_error = writer1
            .join()
            .expect("writer 1 must not panic")
            .expect_err("writer 1's record commit must fail on the read-only data dir");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        // Writer 2 waited out writer 1's critical section and now runs its own
        // snapshot→write→commit on top of the rolled-back state, parked at its
        // OWN rendezvous gate between its capture and its write (round-38
        // review item 6). The bounded wait must observe it there; on timeout
        // the gate wakes every parked worker, so the join below stays bounded
        // even if writer 2 slipped past its park (it would then complete on
        // its own once the data dir is writable).
        if writer2_gate.wait_until_arrived(std::time::Duration::from_secs(3)) {
            writer2_gate.release();
        }
        let writer2_record = writer2
            .join()
            .expect("writer 2 must not panic")
            .expect("the peer save must commit cleanly after writer 1 rolled back");
        assert_eq!(
            writer2_record.id, created.id,
            "the peer save updates the same provider record"
        );
        assert_eq!(
            store_double
                .get_authoritative(&reference)
                .unwrap()
                .as_deref(),
            Some("sk-v2-cli"),
            "the peer's committed rotation must be the final slot value"
        );
        assert_eq!(
            manager
                .store()
                .record_after_reload("codex", &created.id)
                .and_then(|record| record.validated_credential_pointer("codex")),
            Some(reference),
            "the surviving record must keep advertising the canonical slot"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// Round-38 review item 6 (the reviewer's condition-variable model): an
    /// Armed write that lands while a worker is already parked overwrites the
    /// Arrived state without notifying the sleeping worker, so the bounded
    /// wait expires, the release is skipped and the worker's join has no
    /// bound. `wait_until_arrived` must wake a parked worker when it times
    /// out. On the pre-fix gate this test HANGS at the join (the model's
    /// exact ordering), which is why the timeout below exists at all.
    #[test]
    fn wait_until_arrived_timeout_wakes_a_parked_worker() {
        let gate = DivergenceGate::default();
        gate.arm();
        let worker_gate = gate.clone();
        let worker = std::thread::spawn(move || worker_gate.wait_while_armed());
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the worker must reach the parked window"
        );
        // Re-arm while the worker is parked: the Armed write overwrites
        // Arrived and the sleeping worker is not notified (no release fires).
        gate.arm();
        assert!(
            !gate.wait_until_arrived(std::time::Duration::from_millis(300)),
            "the state is Armed with the worker already parked, so the bounded wait must expire"
        );
        worker
            .join()
            .expect("the timeout must wake the parked worker instead of leaving it parked forever");
    }

    /// A first-ever mutation on a fresh home: the store's parent directory
    /// does not exist yet, and `persist_locked`'s own `create_dir_all` runs
    /// INSIDE the section — so the lock open must not depend on the
    /// directory existing. It used to: the ENOENT degraded to UNLOCKED with
    /// only a warning, exactly at the write that creates the store. Both
    /// sequential upserts must take the section (observable as the lock
    /// file existing after the FIRST mutation — a degraded first upsert
    /// would leave it absent until the second one).
    #[test]
    fn section_lock_is_taken_on_a_fresh_home_before_the_store_directory_exists() {
        let dir = section_test_dir("acp-providers-test-");
        let store_dir = dir.join("fresh-home");
        let cli = AcpProvidersStore {
            path: store_dir.join("acp-providers.json"),
            agents: Arc::new(RwLock::new(HashMap::new())),
        };

        cli.upsert("codex", record("pv-1", "First")).unwrap();
        assert!(
            store_dir.join("acp-providers.json.lock").exists(),
            "the first mutation on a fresh home must create the section lock file, not degrade to unlocked"
        );

        cli.upsert("codex", record("pv-2", "Second")).unwrap();
        assert_eq!(
            cli.state("codex")
                .providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["pv-1", "pv-2"],
            "both sequential upserts must land under the section"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file that turned corrupt after boot (holding writes this process
    /// never saw) must be preserved before this process's persist replaces
    /// it — `load_or_empty`'s boot-time `.pinvou3-bak` never saw it either.
    #[test]
    fn reload_into_quarantines_a_file_that_turned_corrupt_after_boot() {
        let dir = section_test_dir("acp-providers-test-");
        let path = dir.join("acp-providers.json");
        let store = tmp_store(&dir);

        let corrupt = b"{ this never parses";
        fs::write(&path, corrupt).unwrap();

        store.upsert("codex", record("pv-a", "A")).unwrap();

        let quarantine = dir.join("acp-providers.json.invalid");
        assert_eq!(
            fs::read(&quarantine).unwrap(),
            corrupt,
            "the pre-persist corrupt bytes must survive in the .invalid sibling"
        );
        // The store itself heals forward: the file now parses and carries
        // the mutation.
        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(
            on_disk.contains("\"pv-a\""),
            "the persist landed: {on_disk}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The decision primitive behind `save`'s active-provider arm and
    /// `delete`'s revert arm: a long-lived side whose in-memory `current`
    /// was stale-dated by a CLI process's `set_current` must answer the
    /// disk's value, not its own stale one — deciding from the stale value
    /// rewrote the CLI config for a provider that was no longer current
    /// (the config/store split-brain).
    #[test]
    fn current_after_reload_reads_the_disk_state_a_cli_wrote() {
        let dir = section_test_dir("acp-providers-test-");
        let gui = tmp_store(&dir);
        let cli = tmp_store(&dir);

        gui.upsert("codex", record("pv-a", "A")).unwrap();
        gui.upsert("codex", record("pv-b", "B")).unwrap();
        gui.set_current("codex", Some("pv-a")).unwrap();
        // Both sides saw the same state so far; the memory answer agrees.
        assert_eq!(cli.current_after_reload("codex").as_deref(), Some("pv-a"));

        // The CLI process switches behind the GUI's back: disk now says
        // pv-b while the GUI's memory still says pv-a.
        cli.set_current("codex", Some("pv-b")).unwrap();
        assert_eq!(
            gui.current("codex").as_deref(),
            Some("pv-a"),
            "precondition: the plain read is the stale memory value"
        );
        assert_eq!(
            gui.current_after_reload("codex").as_deref(),
            Some("pv-b"),
            "the decision read must adopt the disk state"
        );
        // The record decision reads (spawn-env injection, session provider
        // override validation) adopt the disk state the same way: a provider
        // the CLI added is found and one it removed is gone, while the plain
        // reads keep the stale memory values.
        cli.upsert("codex", record("pv-cli", "CLI")).unwrap();
        assert!(
            gui.get("codex", "pv-cli").is_none(),
            "precondition: the plain record read is the stale memory value"
        );
        assert!(
            gui.record_after_reload("codex", "pv-cli").is_some(),
            "the fresh record read must adopt the CLI-written provider"
        );
        cli.remove("codex", "pv-a").unwrap();
        assert!(
            gui.get("codex", "pv-a").is_some(),
            "precondition: the plain record read keeps the removed provider"
        );
        assert!(
            gui.record_after_reload("codex", "pv-a").is_none(),
            "the fresh record read must drop the CLI-removed provider"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The `official_default_model` decision primitive behind `switch` (and
    /// the official revert arms): the value read here is persisted verbatim
    /// by `set_switch_state` / `restore_default_model`, so a long-lived side
    /// whose in-memory copy was stale-dated by a CLI switch would persist
    /// its stale `None` over the CLI-written value — erasing the recorded
    /// official default model and breaking the later official-login restore
    /// (kimi's `default_model` is the concrete casualty).
    #[test]
    fn official_default_model_fresh_locked_reads_the_disk_state_a_cli_wrote() {
        let dir = section_test_dir("acp-providers-test-");
        let gui = tmp_store(&dir);
        let cli = tmp_store(&dir);

        gui.upsert("codex", record("pv-a", "A")).unwrap();
        gui.upsert("codex", record("pv-b", "B")).unwrap();

        // A CLI process switches behind the GUI's back AFTER the GUI booted:
        // its switch decided the official default model from its own fresh
        // read and recorded it on disk, while the long-lived GUI's memory
        // still holds the boot-time None.
        cli.set_switch_state("codex", Some("pv-b"), Some("kimi-code/k3"))
            .unwrap();
        assert_eq!(
            gui.official_default_model("codex"),
            None,
            "precondition: the plain read is the stale memory value"
        );
        assert_eq!(
            {
                let _section = gui.section_lock();
                gui.official_default_model_fresh_locked("codex")
            }
            .as_deref(),
            Some("kimi-code/k3"),
            "the decision read must adopt the disk state, not the stale memory"
        );
        // The mutator persists the decision value verbatim — which is why
        // the decision read above must be fresh: a stale-None decision
        // through the same mutator erases the recorded model.
        cli.set_switch_state("codex", Some("pv-a"), None).unwrap();
        assert_eq!(
            {
                let _section = cli.section_lock();
                cli.official_default_model_fresh_locked("codex")
            },
            None,
            "a None decision persists None — so the decision must be fresh-read"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The switch paths' half of the same split-brain discipline: a record
    /// resolved for `switch` must come from the disk state (a peer may have
    /// upserted after this process booted), and `set_switch_state` must
    /// refuse to pin `current` to an id a concurrent `remove` erased between
    /// the config write and the persist — that state (config carries the
    /// provider, table does not) is exactly what the store refuses; the
    /// error routes `switch` into its rollback arm.
    #[test]
    fn switch_decisions_read_the_disk_state_and_refuse_a_removed_target() {
        let dir = section_test_dir("acp-providers-test-");
        let gui = tmp_store(&dir);
        let cli = tmp_store(&dir);

        gui.upsert("codex", record("pv-a", "A")).unwrap();
        gui.upsert("codex", record("pv-b", "B")).unwrap();
        // A CLI process that booted BEFORE the table landed must still
        // resolve its records: the plain `get` answers None from the empty
        // boot memory.
        assert!(
            cli.get("codex", "pv-b").is_none(),
            "precondition: the plain read is the stale memory view"
        );
        assert!(
            cli.record_after_reload("codex", "pv-b").is_some(),
            "the switch decision read must adopt the disk state"
        );

        // The switch persist itself: a peer remove landing between the config
        // write and `set_switch_state` must refuse, not pin a dangling id.
        gui.remove("codex", "pv-b").unwrap();
        let error = cli
            .set_switch_state("codex", Some("pv-b"), None)
            .expect_err("a provider removed mid-switch must fail the persist");
        assert!(
            error.to_string().contains("pv-b"),
            "the refusal names the removed id: {error}"
        );
        // The store must not carry the dangling current either.
        assert_ne!(
            gui.current_after_reload("codex").as_deref(),
            Some("pv-b"),
            "no refused switch may leave current pointing at the removed id"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Shared behavior contracts of the three CLI ConfigWriters, locked in one
    /// parameterized matrix (per-writer format tests stay in their own files):
    /// revert with no managed keys writes no backup, apply on a broken file
    /// errors and leaves bytes unchanged, and the first apply creates a backup
    /// that a second apply reuses. Each writer gets its own subdirectory —
    /// codex/kimi share the config.toml name, and a shared directory would let
    /// one case's backup pollute the next case's "backup does not exist"
    /// assertion.
    #[test]
    fn shared_writer_contract_matrix() {
        fn target(provider_id: &str) -> ProviderTarget {
            fixture_target(
                provider_id,
                "https://api.example.com/relay/",
                "demo-model",
                ProviderWireApi::Openai,
            )
        }
        fn run_case(
            name: &str,
            writer: &dyn AgentConfigWriter,
            dir: &Path,
            config_name: &str,
            initial: &str,
            broken: &str,
        ) {
            let config = dir.join(config_name);
            let backup = dir.join(format!("{config_name}.pinvou3-bak"));

            // Contract 1: revert with no managed keys writes no backup.
            std::fs::write(&config, initial).unwrap();
            writer.revert_to_official(None).unwrap();
            assert!(
                !backup.exists(),
                "{name}: revert with no managed keys must not write a backup"
            );

            // Contract 2: apply on a broken file errors and leaves bytes
            // unchanged (never silently overwrite an unparseable config).
            std::fs::write(&config, broken).unwrap();
            assert!(
                writer.apply(&target("pv-aaaaaaaaaaaa")).is_err(),
                "{name}: apply on a broken config must return Err"
            );
            assert_eq!(
                std::fs::read_to_string(&config).unwrap(),
                broken,
                "{name}: bytes of a broken config must not change"
            );

            // Contract 3: the first apply creates a backup (preserving the
            // initial content) and a second apply reuses the same backup.
            std::fs::write(&config, initial).unwrap();
            writer.apply(&target("pv-aaaaaaaaaaaa")).unwrap();
            writer.apply(&target("pv-bbbbbbbbbbbb")).unwrap();
            assert!(
                backup.exists(),
                "{name}: a backup must exist after the first apply"
            );
            assert_eq!(
                std::fs::read_to_string(&backup).unwrap(),
                initial,
                "{name}: the backup must preserve the initial state"
            );
        }

        let root = std::env::temp_dir().join(format!(
            "pinvou3-acp-writer-contract-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cases: [(&str, &str, &str, &str); 3] = [
            ("claude", "settings.json", r#"{"model":"x"}"#, "{not json"),
            (
                "codex",
                "config.toml",
                "model = \"gpt-5.2\"\n",
                "model_provider = \"pv-x\"\n[unclosed",
            ),
            (
                "kimi",
                "config.toml",
                "default_model = \"kimi-k2.5\"\n",
                "default_model = \"x\"\n[unclosed",
            ),
        ];
        for (name, config_name, initial, broken) in cases {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let writer: Box<dyn AgentConfigWriter> = match name {
                "claude" => Box::new(claude::ClaudeConfigWriter::new(&dir)),
                "codex" => Box::new(codex::CodexConfigWriter::new(&dir)),
                _ => Box::new(kimi::KimiConfigWriter::new(&dir)),
            };
            run_case(name, writer.as_ref(), &dir, config_name, initial, broken);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn store_roundtrip_and_atomic() {
        let dir = section_test_dir("acp-providers-test-");
        let store = tmp_store(&dir);
        let record = ProviderRecord {
            id: "pv-1234567890ab".into(),
            name: "我的中转".into(),
            base_url: "https://api.example.com/v1".into(),
            model: Some("gpt-5.2".into()),
            model_slots: None,
            context_window: None,
            wire_api: ProviderWireApi::Openai,
            credential: Some(CredentialReference::for_acp_provider(
                "codex",
                "pv-1234567890ab",
            )),
            created_at: "2026-08-04T00:00:00Z".into(),
        };
        store.upsert("codex", record.clone()).unwrap();
        store.set_current("codex", Some("pv-1234567890ab")).unwrap();
        assert_eq!(
            store.get("codex", "pv-1234567890ab").unwrap().name,
            "我的中转"
        );
        assert_eq!(store.current("codex").unwrap(), "pv-1234567890ab");
        // Atomic write: no leftover staging tmp file. persist goes through
        // `atomic_write`, which stages as `.acp-providers.json.tmp-<pid>-<nanos>`
        // in this directory; assert NO file of that prefix remains. The old
        // assertion targeted a `json.<pid>.tmp` name nothing ever wrote —
        // trivially true, so it pinned no leak.
        let tmp_leftovers: Vec<std::path::PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".acp-providers.json.tmp-"))
            })
            .collect();
        assert!(
            tmp_leftovers.is_empty(),
            "persist must not leave staging tmp files behind: {tmp_leftovers:?}"
        );
        // 从同一路径重新加载验证往返
        let reloaded = load_from_path(&store.path);
        assert_eq!(reloaded.state("codex").providers.len(), 1);
        // 明文 key 字段不存在
        let raw = fs::read_to_string(&store.path).unwrap();
        assert!(!raw.contains("api_key"));
        assert!(raw.contains("pinvou3-acp-provider-key"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The GUI holds one store for the app lifetime while the CLI builds a
    /// fresh one per process; the long-lived side must pull the fresh
    /// side's write in before its next whole-table persist, or that persist
    /// silently reverts it minutes later.
    /// Two in-process mutators racing through the same store: whichever
    /// mutation commits, its own persist must carry it — the reload inside
    /// the shared write guard can only see a file that already contains
    /// every earlier commit, so no commit may vanish from the final disk
    /// state (this is the discard the post-guard persist shape allowed).
    #[test]
    fn racing_mutators_never_lose_a_committed_write() {
        let dir = section_test_dir("acp-providers-test-");
        let store = std::sync::Arc::new(tmp_store(&dir));

        let upserter = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                for round in 0..64 {
                    store
                        .upsert("codex", record("pv-a", &format!("upsert-{round}")))
                        .unwrap();
                }
            })
        };
        let switcher = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                for round in 0..64 {
                    store
                        .set_current("codex", Some(if round % 2 == 0 { "pv-a" } else { "pv-b" }))
                        .unwrap();
                }
            })
        };
        upserter.join().unwrap();
        switcher.join().unwrap();

        {
            let committed = load_from_path(&dir.join("acp-providers.json"));
            let names: Vec<String> = committed
                .state("codex")
                .providers
                .iter()
                .map(|r| r.name.clone())
                .collect();
            assert!(
                names.contains(&"upsert-63".to_string()),
                "the last committed upsert must be on disk: {names:?}"
            );
        }
        store.upsert("codex", record("pv-b", "late")).unwrap();
        let final_state = load_from_path(&dir.join("acp-providers.json"));
        let state = final_state.state("codex");
        let names: Vec<String> = state.providers.iter().map(|r| r.name.clone()).collect();
        assert!(
            names.contains(&"late".to_string()),
            "the last upsert must survive: {names:?}"
        );
        let current = state.current_provider_id.as_deref();
        assert!(
            current == Some("pv-a") || current == Some("pv-b"),
            "a committed current must survive: {current:?}"
        );
    }

    #[test]
    fn mutators_reload_the_disk_state_the_other_surface_wrote() {
        let dir = section_test_dir("acp-providers-test-");
        let path = dir.join("acp-providers.json");
        let gui = tmp_store(&dir);
        let cli = tmp_store(&dir);

        gui.upsert("codex", record("pv-gui", "GUI record")).unwrap();
        // The CLI-side store never saw the GUI record; its own write must
        // not wipe it.
        cli.upsert("codex", record("pv-cli", "CLI record")).unwrap();
        let on_disk = load_from_path(&path);
        let names: Vec<String> = on_disk
            .state("codex")
            .providers
            .into_iter()
            .map(|record| record.name)
            .collect();
        assert!(
            names.contains(&"GUI record".to_string()) && names.contains(&"CLI record".to_string()),
            "the CLI write must not revert the GUI record: {names:?}"
        );

        // A removal is equally authoritative: the long-lived side's next
        // mutation reloads the removal instead of resurrecting the id.
        cli.remove("codex", "pv-gui").unwrap();
        gui.set_current("codex", Some("pv-cli")).unwrap();
        let on_disk = load_from_path(&path);
        let names: Vec<String> = on_disk
            .state("codex")
            .providers
            .into_iter()
            .map(|record| record.name)
            .collect();
        assert_eq!(
            names,
            vec!["CLI record".to_string()],
            "the removed provider must stay removed: {names:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn load_from_path(path: &Path) -> AcpProvidersStore {
        let agents = if path.exists() {
            let raw = fs::read_to_string(path).unwrap();
            serde_json::from_str::<AcpProvidersFile>(&raw)
                .unwrap()
                .agents
        } else {
            HashMap::new()
        };
        AcpProvidersStore {
            path: path.to_path_buf(),
            agents: Arc::new(RwLock::new(agents)),
        }
    }

    #[test]
    fn remove_clears_current_candidate() {
        let dir = section_test_dir("acp-providers-test-rm-");
        let store = tmp_store(&dir);
        store
            .upsert(
                "claude",
                ProviderRecord {
                    id: "pv-111111111111".into(),
                    name: "t".into(),
                    base_url: "https://api.example.com".into(),
                    model: None,
                    model_slots: None,
                    context_window: None,
                    wire_api: ProviderWireApi::Anthropic,
                    credential: None,
                    created_at: String::new(),
                },
            )
            .unwrap();
        let removed = store.remove("claude", "pv-111111111111").unwrap();
        assert!(removed.is_some());
        assert!(store.remove("claude", "pv-000000000000").unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_and_trim() {
        assert!(validate_base_url("https://api.example.com").is_ok());
        assert!(validate_base_url("api.example.com").is_err());
        assert!(validate_base_url("ftp://x").is_err());
        assert_eq!(trim_base_url(" https://a.com/v1/ "), "https://a.com/v1");
    }

    #[test]
    fn provider_id_has_prefix_and_is_unique() {
        let a = generate_provider_id();
        let b = generate_provider_id();
        assert!(a.starts_with(PROVIDER_ID_PREFIX));
        assert_eq!(a.len(), 12 + PROVIDER_ID_PREFIX.len());
        assert_ne!(a, b);
    }

    #[test]
    fn wire_api_parse() {
        assert_eq!(
            ProviderWireApi::parse(None).unwrap(),
            ProviderWireApi::Anthropic
        );
        assert_eq!(
            ProviderWireApi::parse(Some("openai")).unwrap(),
            ProviderWireApi::Openai
        );
        assert!(ProviderWireApi::parse(Some("bogus")).is_err());
    }

    /// Round-48 review MAJOR regression pin: adding a FIRST key to a
    /// keyless provider must save. The round-46 divergence guard used to
    /// compare the fresh record against what THIS call wrote — a comparison
    /// the call can never satisfy before its own upsert lands — so a record
    /// born keyless (`credential: None`) deterministically bailed and took
    /// back the just-written key, on both the GUI form and the CLI's
    /// `providers update --key`. Drives the real `ProviderManager::save`
    /// over the file secret backend; no config writer is touched because
    /// the provider is not `current`.
    #[test]
    fn save_adds_a_first_key_to_a_keyless_provider_and_rotates_it() {
        let (_lock, _env, home) = locked_provider_env("keyless");
        let store_path = home.join("acp-providers.json");

        let manager =
            ProviderManager::new(SystemCredentialStore::new()).expect("manager constructs");
        let created = manager
            .save(
                "codex",
                None,
                "Keyless Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        assert!(
            created.credential.is_none(),
            "the created record must be keyless"
        );
        assert!(store_path.exists(), "the create must persist the store");

        // The regression: Replace with a key on the keyless record.
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        let updated = manager
            .save(
                "codex",
                Some(&created.id),
                "Keyless Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round48-first-key".into()),
                CredentialEditAction::Replace,
            )
            .expect("adding the first key to a keyless provider must save");
        assert!(updated.credential.is_some(), "the pointer must land");
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read")
                .as_deref(),
            Some("sk-round48-first-key"),
            "the just-written key must survive the save"
        );

        // Rotation on an existing key keeps working: fresh pointer equals
        // the pre-lock pointer, so the divergence guard must not fire.
        let rotated = manager
            .save(
                "codex",
                Some(&created.id),
                "Keyless Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round48-second-key".into()),
                CredentialEditAction::Replace,
            )
            .expect("rotating the key on a keyed provider must save");
        assert!(rotated.credential.is_some());
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read")
                .as_deref(),
            Some("sk-round48-second-key"),
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// The guard's intended target stays covered: a peer `--delete-key`
    /// landing between this call's pre-lock read and its under-lock fresh
    /// read (simulated by rewriting the store file while the section lock
    /// is held) makes the save fail honestly AND take back the key this
    /// call wrote, instead of upserting a `has_credential: true` whose
    /// keychain entry the peer already deleted.
    /// Round-50 review: the shared take-back helper's narrowed semantics,
    /// pinned directly — it deletes only while the entry still equals what
    /// THIS call wrote, so a peer rotation in the window survives, and the
    /// `None` arms are honest no-ops. Post-merge P2: it also deletes only
    /// UNOWNED entries — when a surviving record still names the reference
    /// (the already-keyed Replace persist-failure shape), the entry is that
    /// record's live credential and must survive even when it holds exactly
    /// this call's value. (The arm wiring — that both save arms call it on
    /// persist failure with the surviving record's pointer — is pinned by the
    /// full-save fault tests below; a hermetic persist-failure seam for the
    /// full save path does not exist, since `atomic_write`'s staging token is
    /// pid+nanotime.)
    #[test]
    fn take_back_untouched_key_deletes_only_its_own_value() {
        let (_lock, _env, home) = locked_provider_env("take-back");
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let reference = CredentialReference::for_acp_provider("codex", "unit-take-back");
        let other = CredentialReference::for_acp_provider("codex", "unit-take-back-other");

        // Matching value: the entry this call wrote is taken back.
        manager.credentials.set(&reference, "sk-mine").expect("set");
        let _ = manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);
        assert_eq!(
            SystemCredentialStore::new().get(&reference).expect("get"),
            None,
            "the matching entry must be taken back"
        );

        // A peer rotation replaced the value first: the peer's entry survives.
        manager.credentials.set(&reference, "sk-peer").expect("set");
        let _ = manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("get")
                .as_deref(),
            Some("sk-peer"),
            "a peer's rotated value must be left alone"
        );

        // Post-merge P2: a surviving record naming THIS reference owns the
        // entry — the delete must not fire even on an exact value match
        // (this call's replacement overwrote the slot before the persist
        // failed; the surviving record keeps advertising it).
        let _ =
            manager.take_back_untouched_key(Some(&reference), Some("sk-peer"), Some(&reference));
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("get")
                .as_deref(),
            Some("sk-peer"),
            "an entry a surviving record names must never be taken back"
        );

        // A surviving owner naming a DIFFERENT reference shields nothing:
        // only the pointer the record actually names is owned.
        let _ = manager.take_back_untouched_key(Some(&reference), Some("sk-peer"), Some(&other));
        assert_eq!(
            SystemCredentialStore::new().get(&reference).expect("get"),
            None,
            "an entry the surviving owner does not name is still reclaimed"
        );

        // The `None` arms (nothing written / no recorded value) are no-ops.
        manager.credentials.set(&reference, "sk-peer").expect("set");
        let _ = manager.take_back_untouched_key(None, Some("sk-peer"), None);
        let _ = manager.take_back_untouched_key(Some(&reference), None, None);
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("get")
                .as_deref(),
            Some("sk-peer"),
        );
        manager.credentials.delete(&reference).ok();
        let _ = fs::remove_dir_all(&home);
    }

    /// The take-back's peer guard must read the BACKEND
    /// (`get_authoritative`), never the plain `get`: this call's own `set`
    /// populated the process VALUE_CACHE, so a cached read always answers
    /// `wrote_value`, the guard can never fire, and the take-back would
    /// silently delete a peer process's committed secret. The peer commit
    /// here lands in the shared backend only — the shape another process's
    /// write has, which no in-process `set` can imitate (an in-process
    /// `set` refreshes the cache and keeps the old guard looking correct).
    #[test]
    fn take_back_untouched_key_leaves_a_peer_committed_secret_alone() {
        let (_lock, _env, home) = locked_provider_env("take-back-peer");
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let reference = CredentialReference::for_acp_provider("codex", "unit-take-back-peer");

        // This call writes its own value: the process cache now answers it.
        manager.credentials.set(&reference, "sk-mine").expect("set");
        // A peer process commits a newer secret straight into the shared
        // backend; this process's cache keeps answering "sk-mine".
        codewhale_secrets::Secrets::file_backed()
            .set(&reference.account, "sk-peer")
            .expect("peer commit");

        let _ = manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);

        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&reference)
                .expect("backend read")
                .as_deref(),
            Some("sk-peer"),
            "a peer's committed secret must survive the take-back"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review regression: the DELETE lanes must work on the
    /// pointer the on-disk record names, not the deterministic slot. A
    /// record carrying a NONCANONICAL stored pointer (the shape a legacy
    /// writer left) has its REAL secret removed by both the manager
    /// `delete()` and the update lane's Delete action, while the
    /// synthesized slot stays untouched; a keyless record's delete touches
    /// no slot at all (a legacy writer's sentinel at the synthesized slot
    /// survives). The old shape synthesized `for_acp_provider(agent, &id)`
    /// for every action: the legacy secret was orphaned and a keyless
    /// delete fired a spurious keychain touch at the synthesized slot.
    #[test]
    fn delete_lanes_target_the_stored_pointer_not_the_synthesized_slot() {
        let (_lock, _env, home) = locked_provider_env("stored-pointer-delete");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Legacy Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-initial".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");

        // Repoint the record's credential at a NONCANONICAL slot (the
        // legacy-writer shape) and seed the real secret there. The
        // synthesized slot keeps a sentinel: it must survive untouched.
        let legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("codex:legacy-{}", created.id),
            version: 1,
        };
        let canonical = CredentialReference::for_acp_provider("codex", &created.id);
        manager
            .credentials
            .set(&legacy, "sk-round51-legacy")
            .expect("seed the legacy slot");
        manager
            .credentials
            .set(&canonical, "sk-round51-sentinel")
            .expect("seed the synthesized slot");
        let repoint = |path: &std::path::Path, id: &str, account: &str| {
            let mut file: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            let row = file["agents"]["codex"]["providers"]
                .as_array_mut()
                .expect("providers array")
                .iter_mut()
                .find(|row| row["id"] == serde_json::json!(id))
                .expect("the record row");
            row["credential"] = serde_json::json!({
                "service": "pinvou3-acp-provider-key",
                "account": account,
                "version": 1,
            });
            fs::write(path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        };
        repoint(&store_path, &created.id, &legacy.account);

        // Manager delete: fresh store reads reload the repointed file.
        let removal = manager.delete("codex", &created.id).expect("delete");
        let removed = removal.removed;
        assert_eq!(
            removed
                .as_ref()
                .and_then(|record| record.credential.as_ref())
                .map(|pointer| pointer.account.as_str()),
            Some(legacy.account.as_str()),
            "the removed record must be the one carrying the legacy pointer"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&legacy)
                .expect("backend read"),
            None,
            "the legacy slot's real secret must be deleted, not orphaned"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&canonical)
                .expect("backend read")
                .as_deref(),
            Some("sk-round51-sentinel"),
            "the synthesized slot must be untouched by the record delete"
        );

        // The update lane's Delete action obeys the same rule.
        let second = manager
            .save(
                "codex",
                None,
                "Legacy Two".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-second".into()),
                CredentialEditAction::Replace,
            )
            .expect("second create saves");
        let second_legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("codex:legacy-{}", second.id),
            version: 1,
        };
        let second_canonical = CredentialReference::for_acp_provider("codex", &second.id);
        manager
            .credentials
            .set(&second_legacy, "sk-round51-second-legacy")
            .expect("seed the second legacy slot");
        manager
            .credentials
            .set(&second_canonical, "sk-round51-second-sentinel")
            .expect("seed the second synthesized slot");
        repoint(&store_path, &second.id, &second_legacy.account);

        let updated = manager
            .save(
                "codex",
                Some(&second.id),
                "Legacy Two".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::Delete,
            )
            .expect("the stored-pointer delete saves");
        assert!(updated.credential.is_none(), "the record must end keyless");
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&second_legacy)
                .expect("backend read"),
            None,
            "the update lane must delete the legacy slot's real secret"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&second_canonical)
                .expect("backend read")
                .as_deref(),
            Some("sk-round51-second-sentinel"),
            "the update lane must not touch the synthesized slot"
        );

        // A keyless record's delete touches no slot at all.
        let bare = manager
            .save(
                "codex",
                None,
                "Bare Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        let bare_canonical = CredentialReference::for_acp_provider("codex", &bare.id);
        manager
            .credentials
            .set(&bare_canonical, "sk-round51-legacy-writer")
            .expect("plant a legacy writer's sentinel at the synthesized slot");
        manager.delete("codex", &bare.id).expect("keyless delete");
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&bare_canonical)
                .expect("backend read")
                .as_deref(),
            Some("sk-round51-legacy-writer"),
            "a keyless record's delete must not touch the synthesized slot"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review regression: the manager delete's POST-COMMIT keyring
    /// failure is SURFACED, not swallowed. The removal is commit-first (the
    /// store record is removed before the keychain delete), so the failure
    /// can neither fail the command nor roll it back — it must come back
    /// in band (`keyring_warning`) so both surfaces render it (the CLI has
    /// no log sink). The old `.ok()` returned a clean removal while the
    /// secret survived untracked. Faulted through the injected double: the
    /// real file backend has no read-ok/delete-fails fault (the capture and
    /// the delete rewrite the same blob file).
    #[test]
    fn manager_delete_surfaces_a_failed_post_commit_keyring_delete() {
        let (_lock, _env, home) = locked_provider_env("delete-keyring-warning");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Doomed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-warning".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let label = format!("pinvou3-acp-provider-key:codex:{}", created.id);
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-round51-warning"),
            "the keyed create must have written the secret through the double"
        );

        double.fail_delete();
        let removal = manager
            .delete("codex", &created.id)
            .expect("the removal commits");

        assert!(
            removal.removed.is_some(),
            "the store removal must have committed (commit-first ordering)"
        );
        let warning = removal
            .keyring_warning
            .expect("the failed keyring delete must be surfaced in band");
        assert!(
            warning.contains(&created.id) && warning.contains("could not be deleted"),
            "the warning must name the provider and the failure: {warning}"
        );
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-round51-warning"),
            "the secret really did survive the failed delete (the warning is truthful)"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review regression: the update lane's Delete capture runs
    /// PRE-COMMIT (nothing written yet), so a failed keyring delete there
    /// PROPAGATES — the save fails and the on-disk record keeps its stored
    /// pointer (fail = nothing happened), instead of the swallowed `.ok()`
    /// that saved a keyless record over a live secret the saved record no
    /// longer names. Reverting the lane to `.ok()` turns this pin red (the
    /// save would succeed and strip the pointer).
    #[test]
    fn save_delete_propagates_a_failed_pre_commit_keyring_delete() {
        let (_lock, _env, home) = locked_provider_env("save-delete-propagate");
        let store_path = home.join("acp-providers.json");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-propagate".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");

        double.fail_delete();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Keyed Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            None,
            CredentialEditAction::Delete,
        );

        let error = result.expect_err("the pre-commit keyring delete failure must propagate");
        assert!(
            format!("{error:#}").contains("injected delete failure"),
            "the propagated error must be the keyring delete's own: {error:#}"
        );
        // Fail = nothing happened: the on-disk record still names its
        // credential and the secret is still live.
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let row = file["agents"]["codex"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == serde_json::json!(created.id))
            .expect("the record row");
        assert!(
            row["credential"].is_object(),
            "the failed save must leave the stored pointer untouched: {row}"
        );
        let label = format!("pinvou3-acp-provider-key:codex:{}", created.id);
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-round51-propagate"),
            "the secret survives: the save failed before any destructive effect"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review regression: `api_key` reads the BACKEND, not the
    /// process-local VALUE_CACHE. This replays the peer-rotation sequence
    /// a switch/save can hit: this process reads the key (cache now
    /// answers it), a peer commits a newer secret backend-only, and the
    /// next `api_key` read must answer the peer's value — a switch must
    /// not apply the stale cached one (the round-46 "visible 401"
    /// residual only covers its disclosed store-level CAS window, not this one).
    /// Reverting `api_key` to a plain `get` turns this pin red.
    #[test]
    fn api_key_reads_the_backend_not_the_process_cache() {
        let (_lock, _env, home) = locked_provider_env("api-key-authoritative");
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Authoritative Read".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-mine".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let reference = CredentialReference::for_acp_provider("codex", &created.id);

        // This call reads its own value: the process cache now answers it.
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("api key read")
                .as_deref(),
            Some("sk-mine"),
        );
        // A peer process commits a newer secret straight into the shared
        // backend; this process's cache keeps answering "sk-mine".
        codewhale_secrets::Secrets::file_backed()
            .set(&reference.account, "sk-peer")
            .expect("peer commit");

        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("api key read")
                .as_deref(),
            Some("sk-peer"),
            "the authoritative read must see the peer's committed rotation"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-5 review: the delete-restore's peer check must read the
    /// BACKEND, mirroring the take-back pin above. This replays the exact
    /// cache-inertia sequence the current arm runs on a failed save: this
    /// call sets the key (cache populated), deletes it (the delete REMOVES
    /// the cache entry), then re-reads the reference (cache miss -> backend
    /// None -> the plain get RE-CACHES None), and only then a peer commits
    /// a newer secret backend-only. A cache-served guard `get` answers that
    /// stale None, passes the "slot this call emptied" check, and restores
    /// the stale captured value over the peer's rotation — the outcome the
    /// restore's own round-2 M2 comment forbids. Reverting the guard to a
    /// plain `get` turns this pin red.
    #[test]
    fn restore_deleted_key_leaves_a_peer_committed_secret_alone() {
        let (_lock, _env, home) = locked_provider_env("restore-deleted-peer");
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let reference = CredentialReference::for_acp_provider("codex", "unit-restore-peer");

        manager.credentials.set(&reference, "sk-mine").expect("set");
        manager.credentials.delete(&reference).expect("delete");
        // The current arm's api_key probe between delete and persist: this
        // is the read that re-caches None for the reference.
        let probed = manager.credentials.get(&reference).expect("probe");
        assert_eq!(
            probed, None,
            "the slot reads empty right after this call's delete"
        );

        codewhale_secrets::Secrets::file_backed()
            .set(&reference.account, "sk-peer")
            .expect("peer commit");

        let restore_error = manager.restore_deleted_key_after_failed_save(
            Some(&reference),
            Some("sk-mine"),
            Some(&reference),
        );
        assert!(
            restore_error.is_none(),
            "the restore must SKIP once a peer owns the slot: {restore_error:?}"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&reference)
                .expect("backend read")
                .as_deref(),
            Some("sk-peer"),
            "a peer's committed rotation must survive the failed save's restore"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-6 review R3: the Delete arm's captured value must come from an
    /// AUTHORITATIVE read, not the cache-served `get`. The process cache still
    /// holds the stale value from an earlier read; a peer rotates the shared
    /// backend to a newer secret; a cache-served capture would save the stale
    /// value, the delete would remove the peer's rotation, and the persist
    /// failure's restore would write the stale value back. The authoritative
    /// capture reads the backend and the restore puts back the secret the
    /// delete actually removed. unix-only: the fault is the chmod-0555
    /// providers home, self-skips when the mode is not enforced (root).
    #[cfg(unix)]
    #[test]
    fn save_delete_persist_failure_restores_the_authoritative_deleted_value() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-delete-capture");
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Delete Capture Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-delete-stale".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        // Warm the process cache with the stale value (the shape an earlier
        // api_key read leaves behind).
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("cache read")
                .as_deref(),
            Some("sk-delete-stale")
        );
        // A peer process rotates the shared backend to a newer secret; this
        // process's cache keeps answering the stale value.
        codewhale_secrets::Secrets::file_backed()
            .set(&reference.account, "sk-delete-peer-rotation")
            .expect("peer rotation");
        assert_eq!(
            manager
                .credentials
                .get(&reference)
                .expect("cached read")
                .as_deref(),
            Some("sk-delete-stale"),
            "the cache must still answer the stale value so the pin discriminates a cached capture"
        );

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Delete Capture Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            None,
            CredentialEditAction::Delete,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted delete must fail");
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&reference)
                .expect("backend read")
                .as_deref(),
            Some("sk-delete-peer-rotation"),
            "the failed delete's restore must write the value the delete actually removed (authoritative capture), not the stale cached value"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Post-merge P2 regression pin, the non-current arm: a persist-failed
    /// Replace on an ALREADY-KEYED provider must leave the slot its
    /// surviving record names LIVE. The reference is deterministic, so the
    /// write overwrote that slot before the persist was attempted; the
    /// take-back then used to delete it because the entry held exactly what
    /// this call wrote — stranding the record's `has_credential: true` over
    /// an emptied keychain (base kept the key). Preserve, don't reclaim: the
    /// failed save leaves THIS call's value in the slot, which is what the
    /// record advertises.
    /// unix-only: the fault is a chmod-0555 providers home — the store
    /// persist cannot stage its tmp file there while the keychain (a
    /// subdirectory) keeps working; self-skips when the mode is not
    /// enforced (running as root).
    #[cfg(unix)]
    #[test]
    fn save_persist_failure_keeps_the_key_of_an_already_keyed_provider() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-keyed");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-persist-fault-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        assert!(created.credential.is_some());

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        // The fault must be INDUCED before the save is meaningful: on a host
        // that does not enforce the mode (running as root) the persist would
        // succeed and nothing can be pinned here — skip via early return,
        // never by treating the un-induced probe as evidence.
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Keyed Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            Some("sk-persist-fault-replacement".into()),
            CredentialEditAction::Replace,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted save must fail");
        // The record on disk is unchanged by the failed upsert and still
        // names the slot.
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(record["id"], created.id.as_str());
        assert_eq!(
            record["credential"]["account"],
            format!("codex:{}", created.id).as_str(),
            "the surviving record must keep advertising its credential",
        );
        // The shared peer-guarded restore puts the PREVIOUS value back at
        // the slot the surviving record names (the failed save changes
        // nothing, matching the GUI/CLI model Replace lanes).
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("keychain read")
                .as_deref(),
            Some("sk-persist-fault-original"),
            "the persist-failed Replace must restore the previous secret at the surviving pointer",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Post-merge P2 regression pin, the active-provider arm: same shape as
    /// the non-current pin, but this arm also applies the vendor config and
    /// rolls it back on the persist failure — the take-back must still not
    /// empty the slot the surviving record names, and the returned error
    /// must be the honest persist-failure arm. unix-only + self-skip, same
    /// fault shape as the non-current pin.
    #[cfg(unix)]
    #[test]
    fn save_persist_failure_keeps_the_active_provider_key() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-active");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Active Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-persist-fault-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        manager
            .switch("codex", &created.id)
            .expect("switch makes the provider active");
        assert_eq!(
            manager.store.current("codex").as_deref(),
            Some(created.id.as_str()),
            "the provider must be active before the faulted save"
        );

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Active Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            Some("sk-persist-fault-replacement".into()),
            CredentialEditAction::Replace,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        let error = result.expect_err("the persist-faulted save must fail");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("已尝试回滚配置"),
            "the failure must be the active arm's persist failure (config rolled back), got: {rendered}"
        );
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(record["id"], created.id.as_str());
        assert_eq!(
            record["credential"]["account"],
            format!("codex:{}", created.id).as_str(),
            "the surviving record must keep advertising its credential",
        );
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("keychain read")
                .as_deref(),
            Some("sk-persist-fault-original"),
            "the persist-failed active Replace must restore the previous secret",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// The retained cleanup under the same fault: a FIRST-CREATE write has
    /// no surviving owner (no persisted record names the generated
    /// reference), so the persist failure must still reclaim the just-written
    /// key — the ownership gate must not widen the orphan window. unix-only
    /// + self-skip, same fault shape as the keyed pins.
    #[cfg(unix)]
    #[test]
    fn save_persist_failure_still_reclaims_a_first_create_orphan() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-orphan");
        let store_path = home.join("acp-providers.json");

        // Bootstrap a keyed provider so the keychain subdirectory and the
        // store file exist before the fault: the failing create's keychain
        // write must succeed for the orphan cleanup to be its own concern
        // (an early keychain failure would pin nothing).
        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        manager
            .save(
                "codex",
                None,
                "Bootstrap".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-persist-fault-bootstrap".into()),
                CredentialEditAction::Replace,
            )
            .expect("bootstrap create saves");
        assert!(store_path.exists());

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            None,
            "Orphaned Create".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            Some("sk-persist-fault-orphan".into()),
            CredentialEditAction::Replace,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted create must fail");
        // The store file still holds exactly the bootstrap record.
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let providers = file["agents"]["codex"]["providers"].as_array().unwrap();
        assert_eq!(
            providers.len(),
            1,
            "the failed create must not land a record"
        );
        // And the key it wrote is reclaimed: nothing on disk may keep the
        // orphan alive. Walked, not path-pinned: the file secret backend's
        // layout is the facade's concern, not this module's.
        assert!(
            !tree_contains_string(&home, "sk-persist-fault-orphan"),
            "an unowned first-create key must be reclaimed on the persist failure",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-1 review M2 regression pin, the non-current arm: a
    /// persist-failed Delete must RESTORE the key its surviving record
    /// names. The Delete destroyed the entry before the upsert was
    /// attempted; without the restore the unchanged on-disk record keeps
    /// advertising `has_credential: true` while `api_key()` returns None
    /// after reload — the P2 stranding shape, with the value unrecoverable
    /// (the restore's captured copy is the only one left). unix-only +
    /// self-skip, same fault shape as the P2 pins.
    #[cfg(unix)]
    #[test]
    fn save_persist_failure_restores_the_key_of_a_delete() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-delete");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-persist-fault-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        assert!(created.credential.is_some());

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Keyed Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            None,
            CredentialEditAction::Delete,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted delete must fail");
        // The record on disk is unchanged by the failed upsert and still
        // names the slot — the invariant the restore defends.
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(record["id"], created.id.as_str());
        assert_eq!(
            record["credential"]["account"],
            format!("codex:{}", created.id).as_str(),
            "the surviving record must keep advertising its credential",
        );
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("keychain read")
                .as_deref(),
            Some("sk-persist-fault-original"),
            "the persist-failed Delete must restore the key its surviving record names",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-1 review M2 regression pin, the active-provider arm: same
    /// shape as the non-current pin, but this arm also applies the vendor
    /// config and rolls it back on the persist failure — the restore must
    /// ride the same arm, and the returned error must still be the honest
    /// rollback one (the restore's failure, if it ever fired, is appended,
    /// never substituted).
    #[cfg(unix)]
    #[test]
    fn save_persist_failure_restores_the_key_of_an_active_delete() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("persist-fault-delete-active");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "codex",
                None,
                "Active Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-persist-fault-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        manager
            .switch("codex", &created.id)
            .expect("switch makes the provider active");

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&created.id),
            "Active Provider".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            None,
            CredentialEditAction::Delete,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        let error = result.expect_err("the persist-faulted delete must fail");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("已尝试回滚配置"),
            "the failure must be the active arm's persist failure (config rolled back), got: {rendered}"
        );
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(record["id"], created.id.as_str());
        assert_eq!(
            record["credential"]["account"],
            format!("codex:{}", created.id).as_str(),
            "the surviving record must keep advertising its credential",
        );
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("keychain read")
                .as_deref(),
            Some("sk-persist-fault-original"),
            "the persist-failed active Delete must restore the key its surviving record names",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-52 regression pin, extended by round-38 review item 4: a Delete
    /// participates in the divergence guard, and the revalidation runs BEFORE
    /// any keychain effect — a peer `--delete-key` that completed between the
    /// pre-lock read and the lock acquisition makes the Delete bail honestly
    /// before it can destroy anything itself. The peer's keyless record and
    /// the peer's emptied keychain stay exactly as the peer left them.
    #[cfg(unix)]
    #[test]
    fn save_delete_bails_when_a_peer_clears_the_pointer() {
        let (_lock, _env, home) = locked_provider_env("peer-clear-delete-restore");
        let store_path = home.join("acp-providers.json");

        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round2-stale-owner".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        assert!(created.credential.is_some());

        let created_id = created.id.clone();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<Arc<DivergenceGate>>();
        let worker = std::thread::spawn(move || {
            // The worker's Delete parks between its pre-lock read (which saw
            // the keyed record) and the lock acquisition — before ANY
            // keychain effect (round-38 review item 4: the revalidation runs
            // before any write).
            let (worker_manager, gate) =
                ProviderManager::new_with_armed_divergence_gate(SystemCredentialStore::new());
            gate_tx.send(gate).unwrap();
            worker_manager.save(
                "codex",
                Some(&created_id),
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::Delete,
            )
        });

        let gate = gate_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must hand over the gate");
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the save must reach the divergence window within the deadline"
        );
        // The peer's `--delete-key` completes inside the window: the pointer
        // is cleared on disk (the peer's keychain delete emptied the entry —
        // the real command removes both). The worker holds no lock while
        // parked, so the peer lands freely.
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        file["agents"]["codex"]["providers"][0]["credential"] = serde_json::Value::Null;
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        SystemCredentialStore::new()
            .delete(&CredentialReference::for_acp_provider("codex", &created.id))
            .expect("the peer's keychain delete");
        gate.release();

        let error = worker.join().unwrap().expect_err(
            "a peer clearing the pointer inside the parked window must make the Delete bail",
        );
        assert!(
            error.to_string().contains("被并发修改"),
            "the bail must be the divergence error, not a persist failure: {error:#}"
        );
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read"),
            None,
            "the refused delete must not resurrect the entry its peer already removed",
        );
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(
            record["credential"],
            serde_json::Value::Null,
            "the peer's keyless record must survive untouched",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-2 review M2 regression pin, now direct (round-38 review item 4
    /// moved the divergence revalidation ahead of the Delete's keychain work,
    /// so the parked-divergence window can no longer interleave a peer
    /// Replace between this call's delete and its persist — and a peer whose
    /// commit precedes the locked capture is captured verbatim, making the
    /// restore's refill the peer's own value). The restore must only fill a
    /// slot this call's delete actually emptied: read-compare-write, the
    /// mirror of the take-back's read-compare-delete. A value already at the
    /// pointer is a peer's committed rotation and owns the slot; overwriting
    /// it with the stale captured value would silently revert a completed
    /// rotation the surviving record still advertises.
    #[test]
    fn delete_restore_only_fills_a_slot_this_call_emptied() {
        let (_lock, _env, home) = locked_provider_env("peer-replace-delete-restore");

        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round2-stale-owner".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        let keychain = SystemCredentialStore::new();

        // A peer Replace committed at the same deterministic reference before
        // the restore runs: the slot is LIVE and its value owns the slot.
        keychain
            .set(&reference, "sk-round2-peer-rotation")
            .expect("peer keychain write");
        assert!(
            bootstrap
                .restore_deleted_key_after_failed_save(
                    Some(&reference),
                    Some("sk-round2-stale-owner"),
                    Some(&reference),
                )
                .is_none(),
            "the restore must skip silently when a peer owns the slot",
        );
        assert_eq!(
            keychain.get(&reference).expect("keychain read").as_deref(),
            Some("sk-round2-peer-rotation"),
            "the stale captured value must not revert the peer's committed rotation",
        );

        // The slot holds nothing (our delete emptied it): the captured value
        // is the only copy left, so the restore refills it.
        keychain.delete(&reference).expect("empty the slot");
        assert!(
            bootstrap
                .restore_deleted_key_after_failed_save(
                    Some(&reference),
                    Some("sk-round2-stale-owner"),
                    Some(&reference),
                )
                .is_none(),
            "the restore must refill the slot this call's delete emptied",
        );
        assert_eq!(
            keychain.get(&reference).expect("keychain read").as_deref(),
            Some("sk-round2-stale-owner"),
            "the captured value is the only copy left and must be restored",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-48 regression pin, updated by round-38 review item 4: the
    /// revalidation runs BEFORE any keychain write, so a peer that clears the
    /// pointer between the pre-lock read and the lock acquisition makes the
    /// stale Replace refuse without writing its replacement at all — the
    /// keychain keeps exactly the value the peer's pointer-clear left behind
    /// (the old post-write shape wrote first and had to take its key back).
    #[test]
    fn save_refuses_a_stale_editor_before_it_writes_when_a_peer_clears_the_pointer() {
        let (_lock, _env, home) = locked_provider_env("peer-clear");
        let store_path = home.join("acp-providers.json");

        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round48-peer-original".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        assert!(created.credential.is_some());

        let done = Arc::new(AtomicBool::new(false));
        let done_in = done.clone();
        let created_id = created.id.clone();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<Arc<DivergenceGate>>();
        let worker = std::thread::spawn(move || {
            // The worker's manager carries an ARMED divergence gate, so its
            // save parks between the pre-lock read (which saw the keyed
            // record) and the lock acquisition — holding NO lock, before any
            // keychain write (round-38 review item 4).
            let (worker_manager, gate) =
                ProviderManager::new_with_armed_divergence_gate(SystemCredentialStore::new());
            gate_tx.send(gate).unwrap();
            let result = worker_manager.save(
                "codex",
                Some(&created_id),
                "Keyed Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round48-peer-replacement".into()),
                CredentialEditAction::Replace,
            );
            done_in.store(true, Ordering::SeqCst);
            result
        });

        // The peer lands its `--delete-key` inside the parked window: the
        // pointer is cleared on disk (the keychain entry the peer deleted
        // is already gone) while the worker holds no lock.
        let gate = gate_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must hand over the gate");
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the save must reach the divergence window within the deadline"
        );
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        file["agents"]["codex"]["providers"][0]["credential"] = serde_json::Value::Null;
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        SystemCredentialStore::new()
            .delete(&CredentialReference::for_acp_provider("codex", &created.id))
            .expect("the peer's keychain delete");
        // Release only AFTER the peer's writes are in place: the worker's
        // under-lock re-read must observe them.
        gate.release();

        let result = worker.join().unwrap();
        let error = result.expect_err("the diverged save must fail honestly");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("被并发修改"),
            "the refusal must name the concurrent modification, got: {rendered}"
        );
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read"),
            None,
            "the refused edit must neither write its replacement nor resurrect anything: \
             the keychain keeps exactly what the peer's delete-key left behind",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-49 review, upgraded by round-38 review item 4 into the true
    /// first-save race: the peer's FIRST-KEY save completes ENTIRELY (its
    /// keychain write AND its committed `Some(reference)` pointer) between
    /// the stale editor's pre-lock read and the editor's lock acquisition —
    /// the parked pre-lock window. The editor must refuse BEFORE writing its
    /// own value: the old shape wrote first, detected the divergence only
    /// after the fact, and skipped recovery because the surviving record
    /// owns the same deterministic reference — leaving the failed edit's
    /// value effective over the peer's committed key.
    #[test]
    fn save_refuses_the_stale_editor_before_it_writes_when_a_peer_commits_a_first_key() {
        let (_lock, _env, home) = locked_provider_env("peer-first-key");
        let store_path = home.join("acp-providers.json");

        // Bootstrap a KEYLESS record: both saves below are first-key saves.
        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "codex",
                None,
                "Keyless Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        assert!(
            created.credential.is_none(),
            "the bootstrapped record must be keyless"
        );

        let created_id = created.id.clone();
        // The worker's keychain is a RECORDING double so the test can prove
        // the refused editor never issued a single write (round-38 review
        // item 4): on the pre-fix shape the editor's own `set` ran first and
        // the divergence was only detected afterwards.
        let worker_double = Arc::new(RecordingCredentialStore::new());
        let mut worker_manager = ProviderManager::new_with_credential_store(worker_double.clone());
        let gate = Arc::new(DivergenceGate::default());
        gate.arm();
        worker_manager.divergence_gate = gate.clone();
        let worker = std::thread::spawn(move || {
            // Same parked window as the peer-clear test: the worker's save
            // read the keyless record, then parks before the lock
            // acquisition — it has NOT captured or written anything yet
            // (round-38 review item 4).
            worker_manager.save(
                "codex",
                Some(&created_id),
                "Keyless Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-round49-ours".into()),
                CredentialEditAction::Replace,
            )
        });

        // The peer's FIRST-KEY save completes inside the parked window: the
        // keychain entry at the reference now holds the PEER's value and the
        // store file carries the peer's committed `Some(reference)` pointer.
        // The editor holds no lock while parked, so the peer lands freely.
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the save must reach the divergence window within the deadline"
        );
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        SystemCredentialStore::new()
            .set(&reference, "sk-round49-peer-first-key")
            .expect("peer keychain write");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        file["agents"]["codex"]["providers"][0]["credential"] =
            serde_json::to_value(&reference).unwrap();
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        // Release only AFTER the peer writes are in place: the worker's
        // under-lock re-read must observe them.
        gate.release();

        let result = worker.join().unwrap();
        let error = result.expect_err("the diverged save must fail honestly");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("被并发修改"),
            "the refusal must name the concurrent modification, got: {rendered}"
        );
        assert!(
            worker_double.ops().iter().all(|op| !op.starts_with("set:")),
            "the refused editor must not write its value before refusing: {:?}",
            worker_double.ops()
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read")
                .as_deref(),
            Some("sk-round49-peer-first-key"),
            "the peer's live key must survive the refused save: the editor must have \
             refused before writing its own value over it",
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// The five Claude Code model slots are mandatory on every save (an
    /// empty slot would let CC's sub-agents fall back to official traffic);
    /// the pointer-pin fixtures supply the same minimal non-empty set.
    fn claude_pointer_test_slots() -> Option<std::collections::HashMap<String, String>> {
        Some(
            CLAUDE_MODEL_SLOTS
                .iter()
                .map(|(slot, _)| (slot.to_string(), format!("m-pointer-{slot}")))
                .collect(),
        )
    }

    /// Round-51 review follow-up: the READ lanes must work on the pointer
    /// the record names, not the deterministic slot — the read-side half of
    /// the stored-pointer rule the delete lanes already obey. KeepExisting's
    /// presence check consulted the SYNTHESIZED slot: for a record carrying
    /// a noncanonical pointer (the legacy-writer shape this file's own
    /// fixtures model) it answered the unrelated sentinel planted there and
    /// silently RE-POINTED the record at it — the real key orphaned, the
    /// advertised slot holding a value this provider never authenticated
    /// with, and a caller-supplied fresh key dropped on the floor. The
    /// save's current-provider arm applied that sentinel into the CLI
    /// config the same way. Reverting either the presence check or the
    /// current-arm read to the deterministic slot turns this pin red.
    #[test]
    /// The five Claude Code model slots are mandatory on every save (an
    /// empty slot would let CC's sub-agents fall back to official traffic);
    /// the pointer-pin fixtures supply the same minimal non-empty set.
    fn claude_pointer_test_slots() -> Option<std::collections::BTreeMap<String, String>> {
        Some(
            CLAUDE_MODEL_SLOTS
                .iter()
                .map(|(slot, _)| (slot.to_string(), format!("m-pointer-{slot}")))
                .collect(),
        )
    }

    fn keep_existing_follows_the_stored_pointer() {
        let (_lock, _env, home) = locked_provider_env("keep-existing-pointer");
        let store_path = home.join("acp-providers.json");
        let settings_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "claude",
                None,
                "Pointer Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-live".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        manager
            .store()
            .set_current("claude", Some(&created.id))
            .expect("make the provider current");

        let legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("claude:legacy-{}", created.id),
            version: 1,
        };
        let canonical = CredentialReference::for_acp_provider("claude", &created.id);
        manager
            .credentials
            .set(&legacy, "sk-round51-legacy")
            .expect("seed the legacy slot");
        manager
            .credentials
            .set(&canonical, "sk-round51-sentinel")
            .expect("plant the sentinel at the synthesized slot");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let row = file["agents"]["claude"]["providers"]
            .as_array_mut()
            .expect("providers array")
            .iter_mut()
            .find(|row| row["id"] == serde_json::json!(created.id))
            .expect("the record row");
        row["credential"] = serde_json::json!({
            "service": "pinvou3-acp-provider-key",
            "account": legacy.account,
            "version": 1,
        });
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let updated = manager
            .save(
                "claude",
                Some(&created.id),
                "Pointer Provider".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("the keep-existing save succeeds");

        // The record keeps naming the slot that holds the real secret.
        assert_eq!(
            updated
                .credential
                .as_ref()
                .map(|pointer| pointer.account.as_str()),
            Some(legacy.account.as_str()),
            "a live stored pointer must NOT be re-pointed at the synthesized sentinel"
        );
        // The current-provider arm applied the pointer's OWN secret to the
        // CLI config — not the sentinel sitting at the synthesized slot.
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            config["env"]["ANTHROPIC_AUTH_TOKEN"].as_str(),
            Some("sk-round51-legacy"),
            "the config must carry the stored pointer's real secret: {config}"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&canonical)
                .expect("backend read")
                .as_deref(),
            Some("sk-round51-sentinel"),
            "the synthesized sentinel must stay untouched"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Review P2 regression: current-provider Save must apply the credential
    /// value read AUTHORITATIVELY under the section lock, not a value carried
    /// from the pre-lock credential work. Pointer equality only proves the
    /// slot identity; a peer Replace can rotate the value at the same pointer
    /// while the save is parked between the pre-lock read and the fresh
    /// re-read. Applying the carried pre-lock value would write an obsolete
    /// secret into the current provider's CLI config; the under-lock read
    /// sees the peer's committed rotation. With the carried-key branch
    /// restored this pin turns red (the config lands on the stale value).
    #[test]
    fn current_save_applies_the_under_lock_rotated_value() {
        let (_lock, _env, home) = locked_provider_env("save-fresh-credential");
        let settings_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "claude",
                None,
                "Fresh Credential".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-round52-prelock".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        bootstrap
            .store()
            .set_current("claude", Some(&created.id))
            .expect("make the provider current");
        let reference = CredentialReference::for_acp_provider("claude", &created.id);

        let created_id = created.id.clone();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<Arc<DivergenceGate>>();
        let worker = std::thread::spawn(move || {
            // Armed gate: the save parks between its pre-lock read and the
            // lock acquisition (round-38 review item 4), so the peer rotation
            // below lands before the save takes the section lock and reads
            // the value authoritatively under it.
            let (worker_manager, gate) =
                ProviderManager::new_with_armed_divergence_gate(SystemCredentialStore::new());
            gate_tx.send(gate).unwrap();
            worker_manager.save(
                "claude",
                Some(&created_id),
                "Fresh Credential".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
        });

        let gate = gate_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must hand over the gate");
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the save must reach the divergence window within the deadline"
        );
        // Peer Replace at the SAME stored pointer inside the parked window:
        // the slot identity is unchanged, only its value moved.
        SystemCredentialStore::new()
            .set(&reference, "sk-round52-peer-rotated")
            .expect("peer keychain rotation");
        gate.release();

        worker
            .join()
            .unwrap()
            .expect("the keep-existing save succeeds");
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            config["env"]["ANTHROPIC_AUTH_TOKEN"].as_str(),
            Some("sk-round52-peer-rotated"),
            "the current-provider save must apply the authoritative under-lock value, not the pre-lock carried one: {config}"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review follow-up (the P2 this closes): delete-key on the
    /// CURRENT provider whose record names a noncanonical pointer. The PR's
    /// delete lane correctly targets the legacy slot, but the old
    /// current-arm read still consulted the deterministic slot — where an
    /// orphan sat — and applied that orphan into the CLI config, so the
    /// provider the user just keyed out kept authenticating with a stale
    /// secret. The pointer-following read answers None for a keyless
    /// record: the config goes keyless, the orphan stays untracked at the
    /// slot no record names. Reverting the current-arm read to
    /// `api_key(agent, id)` turns this pin red (the orphan lands in the
    /// config).
    #[test]
    fn current_arm_applies_no_deterministic_slot_orphan_after_a_delete() {
        let (_lock, _env, home) = locked_provider_env("delete-current-orphan");
        let store_path = home.join("acp-providers.json");
        let settings_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "claude",
                None,
                "Doomed Current".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-live".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        manager
            .store()
            .set_current("claude", Some(&created.id))
            .expect("make the provider current");

        let legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("claude:legacy-{}", created.id),
            version: 1,
        };
        let canonical = CredentialReference::for_acp_provider("claude", &created.id);
        manager
            .credentials
            .set(&legacy, "sk-round51-real")
            .expect("seed the legacy slot");
        // The orphan the old read applied: the deterministic slot holds a
        // value NO record names once the pointer moved.
        manager
            .credentials
            .set(&canonical, "sk-round51-orphan")
            .expect("plant the orphan at the synthesized slot");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let row = file["agents"]["claude"]["providers"]
            .as_array_mut()
            .expect("providers array")
            .iter_mut()
            .find(|row| row["id"] == serde_json::json!(created.id))
            .expect("the record row");
        row["credential"] = serde_json::json!({
            "service": "pinvou3-acp-provider-key",
            "account": legacy.account,
            "version": 1,
        });
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let updated = manager
            .save(
                "claude",
                Some(&created.id),
                "Doomed Current".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::Delete,
            )
            .expect("the delete-key save succeeds");

        assert!(updated.credential.is_none(), "the record must end keyless");
        // The config goes keyless: the deleted provider must not keep
        // authenticating with the orphan the synthesized slot holds.
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert!(
            config["env"].get("ANTHROPIC_AUTH_TOKEN").is_none(),
            "a keyed-out provider's config must not carry the deterministic slot's orphan: {config}"
        );
        // The delete targeted the pointer's slot; the orphan is left
        // untracked at the slot no record names (disclosed residual).
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&legacy)
                .expect("backend read"),
            None,
            "the delete must have removed the stored pointer's secret"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get_authoritative(&canonical)
                .expect("backend read")
                .as_deref(),
            Some("sk-round51-orphan"),
            "the untracked orphan must stay untouched (the record does not name it)"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review follow-up: switch must apply the stored pointer's
    /// secret, not the synthesized slot's. A legacy record whose real key
    /// sits at a noncanonical slot used to switch onto whatever value the
    /// deterministic slot held (here: an unrelated sentinel — in the wild:
    /// an orphan or nothing, the latter refusing a switch that would have
    /// worked). Reverting switch's under-lock read to the synthesized
    /// `for_acp_provider` slot turns this pin red (the config lands on the
    /// sentinel).
    #[test]
    fn switch_applies_the_stored_pointer_secret() {
        let (_lock, _env, home) = locked_provider_env("switch-pointer");
        let store_path = home.join("acp-providers.json");
        let settings_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = manager
            .save(
                "claude",
                None,
                "Switch Pointer".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-live".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");

        let legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("claude:legacy-{}", created.id),
            version: 1,
        };
        let canonical = CredentialReference::for_acp_provider("claude", &created.id);
        manager
            .credentials
            .set(&legacy, "sk-round51-real")
            .expect("seed the legacy slot");
        manager
            .credentials
            .set(&canonical, "sk-round51-sentinel")
            .expect("plant the sentinel at the synthesized slot");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let row = file["agents"]["claude"]["providers"]
            .as_array_mut()
            .expect("providers array")
            .iter_mut()
            .find(|row| row["id"] == serde_json::json!(created.id))
            .expect("the record row");
        row["credential"] = serde_json::json!({
            "service": "pinvou3-acp-provider-key",
            "account": legacy.account,
            "version": 1,
        });
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        manager
            .switch("claude", &created.id)
            .expect("the switch succeeds");

        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            config["env"]["ANTHROPIC_AUTH_TOKEN"].as_str(),
            Some("sk-round51-real"),
            "the switch must apply the stored pointer's real secret: {config}"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review follow-up: export must follow the pointer the record
    /// names. The old deterministic read exported the synthesized slot's
    /// value for a legacy record (an unrelated sentinel masquerading as the
    /// provider's key) and attached the synthesized slot's orphan to a
    /// KEYLESS record — exporting a working secret under a provider that no
    /// longer owns it. Reverting the export read to `api_key(agent, id)`
    /// turns both legs red.
    #[test]
    fn export_follows_the_stored_pointer() {
        let (_lock, _env, home) = locked_provider_env("export-pointer");
        let store_path = home.join("acp-providers.json");

        let manager = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let keyed = manager
            .save(
                "claude",
                None,
                "Keyed Export".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-round51-live".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let keyless = manager
            .save(
                "claude",
                None,
                "Keyless Export".into(),
                "https://api.example.org/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");

        let legacy = CredentialReference {
            service: "pinvou3-acp-provider-key".to_string(),
            account: format!("claude:legacy-{}", keyed.id),
            version: 1,
        };
        let sentinel_slot = CredentialReference::for_acp_provider("claude", &keyed.id);
        let orphan_slot = CredentialReference::for_acp_provider("claude", &keyless.id);
        manager
            .credentials
            .set(&legacy, "sk-round51-real")
            .expect("seed the legacy slot");
        manager
            .credentials
            .set(&sentinel_slot, "sk-round51-sentinel")
            .expect("plant the sentinel at the keyed record's synthesized slot");
        manager
            .credentials
            .set(&orphan_slot, "sk-round51-orphan")
            .expect("plant the orphan at the keyless record's synthesized slot");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let rows = file["agents"]["claude"]["providers"]
            .as_array_mut()
            .expect("providers array");
        let row = rows
            .iter_mut()
            .find(|row| row["id"] == serde_json::json!(keyed.id))
            .expect("the keyed record row");
        row["credential"] = serde_json::json!({
            "service": "pinvou3-acp-provider-key",
            "account": legacy.account,
            "version": 1,
        });
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let exported: serde_json::Value =
            serde_json::from_str(&manager.export("claude").expect("export succeeds")).unwrap();
        let entries = exported.as_array().expect("export entries");
        let keyed_entry = entries
            .iter()
            .find(|entry| entry["id"] == serde_json::json!(keyed.id))
            .expect("the keyed export entry");
        assert_eq!(
            keyed_entry["api_key"].as_str(),
            Some("sk-round51-real"),
            "a legacy record must export its REAL key, not the synthesized sentinel: {keyed_entry}"
        );
        let keyless_entry = entries
            .iter()
            .find(|entry| entry["id"] == serde_json::json!(keyless.id))
            .expect("the keyless export entry");
        assert!(
            keyless_entry.get("api_key").is_none(),
            "a keyless record must export nothing, not the synthesized slot's orphan: {keyless_entry}"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review: the take-back's guard-read failure must keep the
    /// SAFE direction — no delete — and the entry survives; the failure must
    /// also be RETURNED as an in-band warning so the save error carries it
    /// (the CLI has no log sink). A guard that treats an unreadable backend
    /// as "still ours" would delete the just-written key blind, and reverting
    /// the warning return to a log-only `()` turns the warning assertion red.
    #[test]
    fn take_back_keeps_the_entry_when_the_guard_read_fails() {
        let (_lock, _env, home) = locked_provider_env("take-back-guard-fails");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let reference = CredentialReference::for_acp_provider("codex", "unit-take-back-guard");
        manager
            .credentials
            .set(&reference, "sk-mine")
            .expect("seed the just-written key");

        double.fail_get();
        let warning = manager
            .take_back_untouched_key(Some(&reference), Some("sk-mine"), None)
            .expect("a failed guard read must surface an in-band warning");
        assert!(
            warning.contains("authoritative read") && warning.contains("failed"),
            "the warning must name the failed guard read: {warning}"
        );

        let label = format!("{}:{}", reference.service, reference.account);
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-mine"),
            "an unreadable backend must not be deleted blind: the entry survives"
        );
        assert!(
            double.ops().iter().all(|op| !op.starts_with("delete:")),
            "no delete may run after a failed guard read: {:?}",
            double.ops()
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-51 review: a FAILED take-back delete must strand the orphan
    /// (with the warning the caller surfaces), not pretend it was
    /// reclaimed — the secret still sits at the reference no record names,
    /// the operator needs the truthful state, and the warning must come
    /// back in band (not log-only). Reverting the delete arm to swallow the
    /// error while returning None turns this pin red.
    #[test]
    fn take_back_strands_the_orphan_when_the_delete_fails() {
        let (_lock, _env, home) = locked_provider_env("take-back-delete-fails");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let reference = CredentialReference::for_acp_provider("codex", "unit-take-back-delete");
        manager
            .credentials
            .set(&reference, "sk-mine")
            .expect("seed the just-written key");

        double.fail_delete();
        let warning = manager
            .take_back_untouched_key(Some(&reference), Some("sk-mine"), None)
            .expect("a failed take-back delete must surface an in-band warning");
        assert!(
            warning.contains("could not delete"),
            "the warning must name the failed delete: {warning}"
        );

        let label = format!("{}:{}", reference.service, reference.account);
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-mine"),
            "the failed delete must leave the secret in place (the stranded-orphan truth)"
        );
        assert!(
            double.ops().iter().any(|op| op.starts_with("delete:")),
            "the take-back must have attempted the delete: {:?}",
            double.ops()
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// The pointer-following read lanes (`record_api_key`) must read the
    /// BACKEND, not the process cache: a cached answer survives a peer
    /// rotation and would inject/apply the stale key. This pins the
    /// cache-split path directly (the api_key() pin covers only the
    /// synthesized-slot helper).
    #[test]
    fn record_api_key_reads_the_backend_not_the_process_cache() {
        let (_lock, _env, home) = locked_provider_env("record-api-key-authoritative");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let reference = CredentialReference::for_acp_provider("codex", "unit-record-api-key");
        let label = format!("{}:{}", reference.service, reference.account);
        manager
            .credentials
            .set(&reference, "sk-own-write")
            .expect("seed this process's write");
        double.arm_peer_commit_after_set(&label, "sk-peer");
        manager
            .credentials
            .set(&reference, "sk-cached-write")
            .expect("own write followed by armed peer commit");
        assert_eq!(
            double.cached_value(&label).as_deref(),
            Some("sk-cached-write"),
            "precondition: the process cache still answers this process's own write"
        );

        let record = ProviderRecord {
            id: "unit-record-api-key".into(),
            name: "Record API Key".into(),
            base_url: "https://api.example.com/v1".into(),
            model: None,
            model_slots: None,
            context_window: None,
            wire_api: ProviderWireApi::Openai,
            credential: Some(reference.clone()),
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        assert_eq!(
            manager
                .record_api_key("codex", &record)
                .expect("authoritative pointer read")
                .as_deref(),
            Some("sk-peer"),
            "record_api_key must read the backend, not the stale process cache"
        );

        let mut keyless = record.clone();
        keyless.credential = None;
        let ops_before = double.ops().len();
        assert_eq!(
            manager
                .record_api_key("codex", &keyless)
                .expect("keyless read"),
            None,
            "a keyless record names no pointer and must contribute no key"
        );
        assert_eq!(
            double.ops().len(),
            ops_before,
            "a keyless record must not touch the keyring"
        );
        let _ = fs::remove_dir_all(&home);
    }

    use crate::platform::credential_store::CredentialError;

    /// Models `SystemCredentialStore`'s LAZY per-instance fallback tracking:
    /// `os_keyring_unreachable` answers false until THIS instance performs a
    /// backend operation. In `unreachable` mode reads/deletes hit a separate
    /// `file_fallback` double and `delete` returns `Ok(())`, leaving the
    /// OS-keyring secret in `os_backend` untouched — the exact behavior a
    /// pre-delete `os_keyring_unreachable` check misses.
    struct LazyProbeCredentialStore {
        os_backend: Arc<RecordingCredentialStore>,
        file_fallback: RecordingCredentialStore,
        unreachable: bool,
        probed: std::sync::atomic::AtomicBool,
    }

    impl LazyProbeCredentialStore {
        fn new(os_backend: Arc<RecordingCredentialStore>, unreachable: bool) -> Self {
            Self {
                os_backend,
                file_fallback: RecordingCredentialStore::new(),
                unreachable,
                probed: std::sync::atomic::AtomicBool::new(false),
            }
        }

        fn mark_probed(&self) {
            self.probed.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn probed(&self) -> bool {
            self.probed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl CredentialStore for LazyProbeCredentialStore {
        fn get(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, CredentialError> {
            self.mark_probed();
            if self.unreachable {
                self.file_fallback.get(reference)
            } else {
                self.os_backend.get(reference)
            }
        }

        fn get_authoritative(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, CredentialError> {
            self.mark_probed();
            if self.unreachable {
                self.file_fallback.get_authoritative(reference)
            } else {
                self.os_backend.get_authoritative(reference)
            }
        }

        fn set(
            &self,
            reference: &CredentialReference,
            value: &str,
        ) -> std::result::Result<(), CredentialError> {
            self.mark_probed();
            if self.unreachable {
                self.file_fallback.set(reference, value)
            } else {
                self.os_backend.set(reference, value)
            }
        }

        fn delete(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<(), CredentialError> {
            self.mark_probed();
            if self.unreachable {
                self.file_fallback.delete(reference)
            } else {
                self.os_backend.delete(reference)
            }
        }

        fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
            self.probed() && self.unreachable
        }
    }

    /// Regression: manager delete on a FRESH store instance (no prior ACP
    /// keyring read/probe on that instance) must still report an unreachable
    /// OS keyring in band. Checking `os_keyring_unreachable` before `delete`
    /// fails this test: the lazy flag is false, `delete` hits the file fallback
    /// and returns Ok, and `keyring_warning` comes back None while the secret
    /// survives in the OS backend.
    #[test]
    fn manager_delete_classifies_cold_instance_unreachable_keyring() {
        let (_lock, _env, home) = locked_provider_env("delete-cold-unreachable");
        let os_backend = Arc::new(RecordingCredentialStore::new());
        let bootstrap = ProviderManager::new_with_credential_store(os_backend.clone());
        let created = bootstrap
            .save(
                "codex",
                None,
                "Cold Unreachable".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-cold-unreachable".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        let label = format!("{}:{}", reference.service, reference.account);

        let lazy = Arc::new(LazyProbeCredentialStore::new(os_backend.clone(), true));
        assert!(!lazy.probed(), "fresh instance starts unprobed");
        let manager = ProviderManager::new_with_credential_store(lazy.clone());

        let removal = manager
            .delete("codex", &created.id)
            .expect("removal itself commits");
        assert!(removal.removed.is_some(), "provider record is removed");
        assert!(lazy.probed(), "delete must have triggered the lazy probe");
        let warning = removal
            .keyring_warning
            .expect("unreachable keyring delete must surface keyring_warning");
        assert!(
            warning.contains("OS keyring is unreachable") && warning.contains(&created.id),
            "warning must name the unreachable OS keyring and provider: {warning}"
        );
        assert_eq!(
            os_backend.cached_value(&label).as_deref(),
            Some("sk-cold-unreachable"),
            "the secret really remains in the unreachable OS backend"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Companion to the lazy-probe pin: on a REACHABLE backend a failed
    /// keyring `delete` still yields the delete-failed warning (not the
    /// unreachable wording), and a clean `delete` yields `None` — with a
    /// fresh lazy double per removal so each instance starts unprobed.
    #[test]
    fn manager_delete_reachable_failure_and_success_stay_distinct() {
        let (_lock, _env, home) = locked_provider_env("delete-reachable-classify");
        let os_backend = Arc::new(RecordingCredentialStore::new());
        let bootstrap = ProviderManager::new_with_credential_store(os_backend.clone());
        let clean_target = bootstrap
            .save(
                "codex",
                None,
                "Clean Remove".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-clean-remove".into()),
                CredentialEditAction::Replace,
            )
            .expect("first keyed create saves");
        let fail_target = bootstrap
            .save(
                "codex",
                None,
                "Failing Remove".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-failing-remove".into()),
                CredentialEditAction::Replace,
            )
            .expect("second keyed create saves");
        let clean_ref = CredentialReference::for_acp_provider("codex", &clean_target.id);
        let clean_label = format!("{}:{}", clean_ref.service, clean_ref.account);
        let fail_ref = CredentialReference::for_acp_provider("codex", &fail_target.id);
        let fail_label = format!("{}:{}", fail_ref.service, fail_ref.account);

        let clean_lazy = Arc::new(LazyProbeCredentialStore::new(os_backend.clone(), false));
        let clean_manager = ProviderManager::new_with_credential_store(clean_lazy.clone());
        let clean_removal = clean_manager
            .delete("codex", &clean_target.id)
            .expect("clean removal commits");
        assert!(clean_lazy.probed(), "clean delete ran on the lazy instance");
        assert_eq!(
            clean_removal.keyring_warning, None,
            "a successful delete on a reachable keyring carries no warning"
        );
        assert_eq!(os_backend.cached_value(&clean_label), None);

        os_backend.fail_delete();
        let fail_lazy = Arc::new(LazyProbeCredentialStore::new(os_backend.clone(), false));
        assert!(
            !fail_lazy.probed(),
            "second removal also uses a cold instance"
        );
        let fail_manager = ProviderManager::new_with_credential_store(fail_lazy.clone());
        let fail_removal = fail_manager
            .delete("codex", &fail_target.id)
            .expect("commit-first removal commits even when keyring delete fails");
        assert!(fail_lazy.probed());
        let warning = fail_removal
            .keyring_warning
            .expect("failed reachable delete must surface a warning");
        assert!(
            warning.contains("could not be deleted from the keyring")
                && warning.contains("injected delete failure")
                && !warning.contains("OS keyring is unreachable"),
            "reachable delete failure keeps its own wording: {warning}"
        );
        assert_eq!(
            os_backend.cached_value(&fail_label).as_deref(),
            Some("sk-failing-remove"),
            "the failed delete left the secret in place"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Review P2 parity with `current_save_applies_the_under_lock_rotated_value`:
    /// a switch must apply the key value read authoritatively under the section
    /// lock, not a value peeked before the lock on mere pointer equality. A
    /// peer Replace rotates the secret at the SAME pointer while the switch is
    /// parked before the section lock; switch must write the peer-rotated NEW
    /// key into the CLI config. Fails on any pre-lock value carry shortcut.
    #[test]
    fn switch_applies_the_under_lock_rotated_value() {
        let (_lock, _env, home) = locked_provider_env("switch-fresh-credential");
        let settings_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let bootstrap = ProviderManager::new(SystemCredentialStore::new()).expect("manager");
        let created = bootstrap
            .save(
                "claude",
                None,
                "Switch Fresh Credential".into(),
                "https://api.example.com/v1".into(),
                None,
                claude_pointer_test_slots(),
                None,
                ProviderWireApi::Openai,
                Some("sk-switch-prelock".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let reference = CredentialReference::for_acp_provider("claude", &created.id);

        let created_id = created.id.clone();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<Arc<DivergenceGate>>();
        let worker = std::thread::spawn(move || {
            let (worker_manager, gate) =
                ProviderManager::new_with_armed_divergence_gate(SystemCredentialStore::new());
            gate_tx.send(gate).unwrap();
            worker_manager.switch("claude", &created_id)
        });

        let gate = gate_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must hand over the gate");
        assert!(
            gate.wait_until_arrived(std::time::Duration::from_secs(10)),
            "the switch must reach the pre-section gate within the deadline"
        );
        SystemCredentialStore::new()
            .set(&reference, "sk-switch-peer-rotated")
            .expect("peer keychain rotation at the same pointer");
        gate.release();

        worker
            .join()
            .unwrap()
            .expect("the switch succeeds after peer rotation");
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            config["env"]["ANTHROPIC_AUTH_TOKEN"].as_str(),
            Some("sk-switch-peer-rotated"),
            "switch must apply the authoritative under-lock value, not a pre-lock peek: {config}"
        );
        assert_eq!(
            bootstrap.store().current_after_reload("claude").as_deref(),
            Some(created.id.as_str()),
            "switch persists the provider as current"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// A foreign-service stored pointer must never be read, exported into a
    /// view as a credential, kept by KeepExisting, or deleted by Delete.
    fn overwrite_stored_credential_pointer(
        home: &Path,
        provider_id: &str,
        pointer: &CredentialReference,
    ) {
        let store_path = home.join("acp-providers.json");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let rows = file["agents"]["codex"]["providers"]
            .as_array_mut()
            .expect("codex providers array");
        let row = rows
            .iter_mut()
            .find(|row| row["id"] == serde_json::json!(provider_id))
            .expect("target provider row");
        row["credential"] = serde_json::to_value(pointer).unwrap();
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    }

    #[test]
    fn foreign_pointer_is_ignored_by_reads_keeps_deletes_and_view_status() {
        let (_lock, _env, home) = locked_provider_env("foreign-pointer-lanes");
        let double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Foreign Pointer".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");

        let foreign = CredentialReference::for_model("m-foreign-victim");
        let foreign_label = format!("{}:{}", foreign.service, foreign.account);
        let canonical = CredentialReference::for_acp_provider("codex", &created.id);
        let canonical_label = format!("{}:{}", canonical.service, canonical.account);
        double.set(&foreign, "sk-foreign-victim").unwrap();
        double.set(&canonical, "sk-canonical-orphan").unwrap();

        overwrite_stored_credential_pointer(&home, &created.id, &foreign);
        manager.store().record_after_reload("codex", &created.id);

        let ops_before = double.ops().len();
        assert_eq!(
            manager.api_key("codex", &created.id).expect("api_key read"),
            None,
            "foreign-service pointer must not be read by api_key"
        );
        assert_eq!(
            double.ops().len(),
            ops_before,
            "foreign-pointer api_key and list must trigger zero credential-store ops"
        );
        let view = manager.list("codex").expect("list succeeds");
        let item = view
            .providers
            .iter()
            .find(|provider| provider.id == created.id)
            .expect("provider in view");
        assert!(
            !item.has_credential,
            "has_credential must be false for a foreign-service pointer"
        );
        assert_eq!(
            double.ops().len(),
            ops_before,
            "list() must not touch the credential store for a foreign pointer"
        );

        let kept = manager
            .save(
                "codex",
                Some(&created.id),
                "Foreign Pointer".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("KeepExisting without a new key saves");
        assert!(
            kept.credential.is_none(),
            "KeepExisting must not persist the foreign pointer, got {:?}",
            kept.credential
        );
        assert_eq!(
            double.ops().len(),
            ops_before,
            "KeepExisting on a foreign-pointer record must not touch the keyring"
        );

        overwrite_stored_credential_pointer(&home, &created.id, &foreign);
        manager.store().record_after_reload("codex", &created.id);
        let deleted = manager
            .save(
                "codex",
                Some(&created.id),
                "Foreign Pointer".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::Delete,
            )
            .expect("save Delete on a foreign-pointer record succeeds");
        assert!(deleted.credential.is_none());
        assert_eq!(
            double.ops().len(),
            ops_before,
            "save Delete must not read/delete the foreign slot or the canonical orphan"
        );
        assert_eq!(
            double.cached_value(&foreign_label).as_deref(),
            Some("sk-foreign-victim"),
            "foreign service's secret survives untouched"
        );
        assert_eq!(
            double.cached_value(&canonical_label).as_deref(),
            Some("sk-canonical-orphan"),
            "canonical orphan remains untracked, untouched by delete"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Provider save unreachable-keyring gates with first-key carve-outs:
    /// Replace and KeepExisting over a stored pointer fail closed on an
    /// ambiguous fallback miss (zero `set:` writes, prior secret intact);
    /// a keyless record's first key proceeds and writes to the file-fallback
    /// double (`set` succeeds).
    #[test]
    fn provider_save_unreachable_gates_and_first_key_carve_out() {
        let (_lock, _env, home) = locked_provider_env("provider-unreachable-save");
        let seed_double = Arc::new(RecordingCredentialStore::new());
        let bootstrap = ProviderManager::new_with_credential_store(seed_double.clone());
        let keyed = bootstrap
            .save(
                "codex",
                None,
                "Already Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-prior-keyed-secret".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let keyless = bootstrap
            .save(
                "codex",
                None,
                "Keyless Existing".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        let keyed_ref = CredentialReference::for_acp_provider("codex", &keyed.id);
        let keyed_label = format!("{}:{}", keyed_ref.service, keyed_ref.account);
        assert_eq!(
            seed_double.cached_value(&keyed_label).as_deref(),
            Some("sk-prior-keyed-secret")
        );

        // A fresh store instance with an unreachable OS keyring and an empty
        // file fallback: reads miss (`Ok(None)`) and os_keyring_unreachable is
        // true, matching a fallback miss on a provider whose key lives in the
        // unreachable OS keyring.
        let outage_double = Arc::new(RecordingCredentialStore::new());
        outage_double.set_keyring_unreachable();
        let manager = ProviderManager::new_with_credential_store(outage_double.clone());

        let replace_error = manager
            .save(
                "codex",
                Some(&keyed.id),
                "Already Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-must-not-write".into()),
                CredentialEditAction::Replace,
            )
            .expect_err("Replace over an existing key must refuse on unreachable keyring");
        assert!(
            format!("{replace_error:#}").contains("系统凭据库不可达"),
            "Replace refusal names the unreachable keyring: {replace_error:#}"
        );
        assert!(
            format!("{replace_error:#}").contains("拒绝覆盖"),
            "Replace must report the Replace arm (拒绝覆盖), not another arm: {replace_error:#}"
        );

        let keep_error = manager
            .save(
                "codex",
                Some(&keyed.id),
                "Already Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect_err("KeepExisting on a stored pointer must refuse on unreachable miss");
        assert!(
            format!("{keep_error:#}").contains("系统凭据库不可达"),
            "KeepExisting refusal names the unreachable keyring: {keep_error:#}"
        );
        assert!(
            outage_double
                .ops()
                .iter()
                .all(|op| !op.starts_with("set:") && !op.starts_with("delete:")),
            "refused save gates must perform no keyring writes or deletes: {:?}",
            outage_double.ops()
        );
        assert_eq!(
            outage_double
                .get_authoritative(&keyed_ref)
                .expect("fallback read of the keyed slot"),
            None,
            "the store manager uses holds no copied value at the keyed slot"
        );
        let on_disk = manager
            .store()
            .record_after_reload("codex", &keyed.id)
            .expect("keyed record still on disk");
        assert_eq!(on_disk.credential, Some(keyed_ref));

        let first_key = "sk-first-key-outage".to_string();
        let keyless_ref = CredentialReference::for_acp_provider("codex", &keyless.id);
        let saved = manager
            .save(
                "codex",
                Some(&keyless.id),
                "Keyless Existing".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some(first_key.clone()),
                CredentialEditAction::KeepExisting,
            )
            .expect("first key on a keyless record keeps its unreachable carve-out");
        assert_eq!(saved.credential, Some(keyless_ref.clone()));
        assert_eq!(
            outage_double
                .get_authoritative(&keyless_ref)
                .expect("fallback read"),
            Some(first_key),
            "first-key write landed in the file-fallback backend"
        );
        assert_eq!(
            outage_double
                .get(&keyless_ref)
                .expect("fallback cached read")
                .as_deref(),
            Some("sk-first-key-outage")
        );
        let _ = fs::remove_dir_all(&home);
    }

    struct FallbackHitUnreachableStore {
        inner: std::sync::Mutex<HashMap<String, String>>,
        set_ops: std::sync::Mutex<usize>,
    }

    impl FallbackHitUnreachableStore {
        fn empty() -> Self {
            Self {
                inner: std::sync::Mutex::new(HashMap::new()),
                set_ops: std::sync::Mutex::new(0),
            }
        }
    }

    impl CredentialStore for FallbackHitUnreachableStore {
        fn get(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, crate::platform::credential_store::CredentialError>
        {
            Ok(self
                .inner
                .lock()
                .unwrap()
                .get(&format!("{}:{}", reference.service, reference.account))
                .cloned())
        }
        fn get_authoritative(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, crate::platform::credential_store::CredentialError>
        {
            self.get(reference)
        }
        fn set(
            &self,
            reference: &CredentialReference,
            value: &str,
        ) -> std::result::Result<(), crate::platform::credential_store::CredentialError> {
            *self.set_ops.lock().unwrap() += 1;
            self.inner.lock().unwrap().insert(
                format!("{}:{}", reference.service, reference.account),
                value.to_string(),
            );
            Ok(())
        }
        fn delete(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<(), crate::platform::credential_store::CredentialError> {
            self.inner
                .lock()
                .unwrap()
                .remove(&format!("{}:{}", reference.service, reference.account));
            Ok(())
        }
        fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
            true
        }
    }

    #[test]
    fn fallback_some_on_unreachable_keyring_refuses_provider_replace_with_zero_writes() {
        let (_lock, _env, home) = locked_provider_env("fallback-some-provider");
        let shared = Arc::new(FallbackHitUnreachableStore::empty());
        let manager = ProviderManager::new_with_credential_store(shared.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-seed-key".into()),
                CredentialEditAction::Replace,
            )
            .expect("seed save on first-key carve-out succeeds");
        let pref_ref = created.validated_credential_pointer("codex").unwrap();
        // Simulate file fallback holding stale K1 while OS keyring (unreachable)
        // holds another K2: reads on this double serve file fallback Some(K1).
        shared.inner.lock().unwrap().clear();
        shared.inner.lock().unwrap().insert(
            format!("{}:{}", pref_ref.service, pref_ref.account),
            "sk-file-fallback-k1".to_string(),
        );
        *shared.set_ops.lock().unwrap() = 0;

        let err = manager
            .save(
                "codex",
                Some(&created.id),
                "Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-new-k3".into()),
                CredentialEditAction::Replace,
            )
            .expect_err("provider Replace over fallback Some with unreachable keyring must refuse");
        assert!(format!("{err:#}").contains("拒绝覆盖"), "{err:#}");
        assert_eq!(
            *shared.set_ops.lock().unwrap(),
            0,
            "refusal precedes any store.set"
        );
        assert_eq!(
            shared
                .inner
                .lock()
                .unwrap()
                .get(&format!("{}:{}", pref_ref.service, pref_ref.account))
                .map(String::as_str),
            Some("sk-file-fallback-k1"),
            "fallback prior value is not overwritten"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn classify_provider_key_refusal_downcasts_across_anyhow_context() {
        use crate::features::codex_acp::{ProviderKeyRefusalKind, classify_provider_key_refusal};
        let e: anyhow::Error = ProviderKeyUnavailableError("pv".into()).into();
        let wrapped = e.context("section lock read");
        assert_eq!(
            classify_provider_key_refusal(&wrapped),
            Some(ProviderKeyRefusalKind::Unavailable)
        );
        let m: anyhow::Error = ProviderKeyMissingError("pv".into()).into();
        assert_eq!(
            classify_provider_key_refusal(&m.context("switch")),
            Some(ProviderKeyRefusalKind::Missing)
        );
        let r: anyhow::Error = ProviderKeyReadError("read denied".into()).into();
        assert_eq!(
            classify_provider_key_refusal(&r.context("under-lock read")),
            Some(ProviderKeyRefusalKind::Unavailable)
        );
        assert_eq!(
            classify_provider_key_refusal(&anyhow::anyhow!("disk")),
            None
        );
    }

    #[test]
    fn switch_under_lock_failed_key_read_is_classified_unavailable() {
        use crate::features::codex_acp::{ProviderKeyRefusalKind, classify_provider_key_refusal};
        let (_lock, _env, home) = locked_provider_env("switch-failed-read-typed");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(store_double.clone());
        let keyed = manager
            .save(
                "codex",
                None,
                "Keyed".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-switch-key".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed seed saves");
        store_double.fail_get();
        let err = manager
            .switch("codex", &keyed.id)
            .expect_err("failing under-lock key read must fail switch");
        assert_eq!(
            classify_provider_key_refusal(&err),
            Some(ProviderKeyRefusalKind::Unavailable),
            "second/under-lock get_authoritative Err must classify as credential_unavailable: {err:#}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn switch_under_lock_missing_key_returns_typed_missing_error() {
        let (_lock, _env, home) = locked_provider_env("switch-typed-missing");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_with_credential_store(store_double);
        let keyless = manager
            .save(
                "codex",
                None,
                "Keyless".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless provider saves");
        let err = manager
            .switch("codex", &keyless.id)
            .expect_err("switch on keyless provider must fail");
        assert!(
            err.downcast_ref::<ProviderKeyMissingError>().is_some(),
            "switch missing-key refusal must be typed ProviderKeyMissingError, got: {err:#}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Absent-restore cleanup of the first-key carve-out when the store commit
    /// fails: the value this call wrote into the file fallback is removed by
    /// the shared peer-guarded Absent restore, not left orphaned. unix-only
    /// read-only home fault, self-skips when chmod is not enforced.
    #[cfg(unix)]
    #[test]
    fn save_unreachable_first_key_persist_failure_restores_absent_slot() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("unreachable-first-persist");
        let seed_double = Arc::new(RecordingCredentialStore::new());
        let bootstrap = ProviderManager::new_with_credential_store(seed_double);
        let keyless = bootstrap
            .save(
                "codex",
                None,
                "Keyless Persist Fault".into(),
                "https://api.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        let reference = CredentialReference::for_acp_provider("codex", &keyless.id);

        let outage_double = Arc::new(RecordingCredentialStore::new());
        outage_double.set_keyring_unreachable();
        let manager = ProviderManager::new_with_credential_store(outage_double.clone());

        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = manager.save(
            "codex",
            Some(&keyless.id),
            "Keyless Persist Fault".into(),
            "https://api.example.com/v1".into(),
            None,
            None,
            None,
            ProviderWireApi::Openai,
            Some("sk-first-key-rollback".into()),
            CredentialEditAction::KeepExisting,
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted first-key save must fail");
        assert_eq!(
            outage_double
                .get_authoritative(&reference)
                .expect("fallback read after rollback"),
            None,
            "the Absent restore deleted the first-key write from the fallback backend"
        );
        let _ = fs::remove_dir_all(&home);
    }

    fn cross_record_provider_fixture(
        id: &str,
        credential: Option<CredentialReference>,
    ) -> ProviderRecord {
        ProviderRecord {
            id: id.to_string(),
            name: id.to_string(),
            base_url: format!("https://{id}.example.com/v1"),
            model: None,
            model_slots: None,
            context_window: None,
            wire_api: ProviderWireApi::Openai,
            credential,
            created_at: "2026-12-23T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn validated_credential_pointer_rejects_empty_account_and_foreign_service() {
        let canonical = CredentialReference::for_acp_provider("codex", "pv-unit");
        let empty_account = ProviderRecord {
            credential: Some(CredentialReference {
                account: String::new(),
                ..canonical.clone()
            }),
            ..cross_record_provider_fixture("pv-unit", None)
        };
        assert_eq!(empty_account.validated_credential_pointer("codex"), None);

        let foreign_service = ProviderRecord {
            credential: Some(CredentialReference::for_model("pv-unit")),
            ..empty_account
        };
        assert_eq!(foreign_service.validated_credential_pointer("codex"), None);
    }

    /// Regression for the cross-record alias review finding: a hand-edited
    /// `acp-providers.json` where B's `credential` names A's canonical account,
    /// A's tracked noncanonical account, or an empty account must fall back to
    /// B's own canonical slot. B's read/export/Replace/Delete must never read,
    /// overwrite, or delete A's keyring entry.
    #[test]
    fn acp_shared_custom_pointer_keeps_original_owner_and_survives_persisting_mutators() {
        let root = section_test_dir("cross-record-owner-keep-");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());

        let a_custom = CredentialReference {
            service: CredentialReference::for_acp_provider("codex", "pv-a").service,
            account: "legacy:acp-owner-custom-a".to_string(),
            version: 1,
        };
        store_double.seed(
            &format!("{}:{}", a_custom.service, a_custom.account),
            "sk-a-real-custom-secret",
        );
        let a_canonical = CredentialReference::for_acp_provider("codex", "pv-a");
        store_double.seed(
            &format!("{}:{}", a_canonical.service, a_canonical.account),
            "sk-unrelated-orphan-at-a-canonical",
        );

        let mut agents = HashMap::new();
        agents.insert(
            "codex".to_string(),
            AgentProvidersState {
                current_provider_id: None,
                official_default_model: None,
                providers: vec![
                    cross_record_provider_fixture("pv-a", Some(a_custom.clone())),
                    cross_record_provider_fixture("pv-b", Some(a_custom.clone())),
                ],
            },
        );
        fs::write(
            &manager.store().path,
            serde_json::to_vec_pretty(&AcpProvidersFile {
                version: STORE_VERSION,
                agents,
            })
            .unwrap(),
        )
        .unwrap();

        manager.store().set_current("codex", Some("pv-b")).unwrap();

        let a_record = manager
            .store()
            .record_after_reload("codex", "pv-a")
            .expect("A record still present");
        assert_eq!(
            a_record.credential,
            Some(a_custom.clone()),
            "original owner's stored custom pointer is unchanged on disk"
        );
        assert_eq!(
            manager
                .record_api_key("codex", &a_record)
                .unwrap()
                .as_deref(),
            Some("sk-a-real-custom-secret"),
            "A still reads its real custom secret, never the orphan at its canonical slot"
        );
        let b_record = manager
            .store()
            .record_after_reload("codex", "pv-b")
            .expect("B record present");
        assert_eq!(
            b_record.validated_credential_pointer("codex"),
            Some(CredentialReference::for_acp_provider("codex", "pv-b")),
            "non-owner duplicate B falls back to its own canonical slot"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    fn acp_cross_record_pointer_falls_back_and_never_touches_sibling_secret() {
        let root = section_test_dir("cross-record-alias-");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());

        let a_canonical = CredentialReference::for_acp_provider("codex", "pv-a");
        let a_custom = CredentialReference {
            service: a_canonical.service.clone(),
            account: "legacy:acp-custom-a".to_string(),
            version: 1,
        };
        let b_canonical = CredentialReference::for_acp_provider("codex", "pv-b");
        let b_custom = CredentialReference {
            service: b_canonical.service.clone(),
            account: "legacy:acp-custom-b".to_string(),
            version: 1,
        };
        store_double.seed(
            &format!("{}:{}", a_canonical.service, a_canonical.account),
            "sk-a-canonical-secret",
        );
        store_double.seed(
            &format!("{}:{}", a_custom.service, a_custom.account),
            "sk-a-custom-secret",
        );
        store_double.seed(
            &format!("{}:{}", b_canonical.service, b_canonical.account),
            "sk-b-secret",
        );
        store_double.seed(
            &format!("{}:{}", b_custom.service, b_custom.account),
            "sk-b-custom-secret",
        );

        let write_raw_b = |b_pointer: Option<CredentialReference>| {
            let mut agents = HashMap::new();
            agents.insert(
                "codex".to_string(),
                AgentProvidersState {
                    current_provider_id: None,
                    official_default_model: None,
                    providers: vec![
                        cross_record_provider_fixture("pv-a", Some(a_custom.clone())),
                        cross_record_provider_fixture("pv-b", b_pointer),
                    ],
                },
            );
            let file = AcpProvidersFile {
                version: STORE_VERSION,
                agents,
            };
            fs::write(
                &manager.store().path,
                serde_json::to_vec_pretty(&file).expect("serialize store file"),
            )
            .expect("write hand-edited acp-providers.json");
        };

        let empty_ref = CredentialReference {
            account: String::new(),
            ..a_canonical.clone()
        };
        for aliased in [a_canonical.clone(), a_custom.clone(), empty_ref] {
            write_raw_b(Some(aliased));
            let b_record = manager
                .store()
                .record_after_reload("codex", "pv-b")
                .expect("B record present after reload");
            assert_eq!(
                b_record.validated_credential_pointer("codex"),
                Some(b_canonical.clone()),
                "B's validated pointer must fall back to B's own canonical slot"
            );
            assert_eq!(
                manager.api_key("codex", "pv-b").expect("B key read"),
                Some("sk-b-secret".to_string()),
                "B's read must return B's own key, never A's secret"
            );
            let exported = manager.export("codex").expect("export succeeds");
            let entries: Vec<serde_json::Value> =
                serde_json::from_str(&exported).expect("export is JSON array");
            let b_entry = entries
                .iter()
                .find(|entry| entry.get("id").and_then(|v| v.as_str()) == Some("pv-b"))
                .expect("B present in export");
            assert_eq!(
                b_entry.get("api_key").and_then(|v| v.as_str()),
                Some("sk-b-secret"),
                "export must export B's own key for B"
            );
        }

        // Unclaimed legacy noncanonical account on B is still honored (positive control).
        write_raw_b(Some(b_custom.clone()));
        let b_record = manager
            .store()
            .record_after_reload("codex", "pv-b")
            .expect("B record after reload");
        assert_eq!(
            b_record.validated_credential_pointer("codex"),
            Some(b_custom.clone()),
            "an unclaimed legacy noncanonical account must stay honored"
        );
        assert_eq!(
            manager.api_key("codex", "pv-b").expect("B custom read"),
            Some("sk-b-custom-secret".to_string())
        );

        // B holding A's canonical pointer: Replace writes B's canonical slot and
        // Delete deletes B's canonical slot — neither touches A's two slots.
        write_raw_b(Some(a_canonical.clone()));
        manager
            .save(
                "codex",
                Some("pv-b"),
                "Provider B".into(),
                "https://pv-b.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-b-replaced".into()),
                CredentialEditAction::Replace,
            )
            .expect("B Replace succeeds");
        assert_eq!(
            store_double
                .get_authoritative(&b_canonical)
                .unwrap()
                .as_deref(),
            Some("sk-b-replaced")
        );
        assert_eq!(
            store_double
                .get_authoritative(&a_canonical)
                .unwrap()
                .as_deref(),
            Some("sk-a-canonical-secret")
        );
        assert_eq!(
            store_double
                .get_authoritative(&a_custom)
                .unwrap()
                .as_deref(),
            Some("sk-a-custom-secret")
        );

        write_raw_b(Some(a_custom.clone()));
        let removal = manager.delete("codex", "pv-b").expect("B delete succeeds");
        assert!(removal.removed.is_some(), "B record removed from store");
        assert_eq!(
            store_double
                .get_authoritative(&a_canonical)
                .unwrap()
                .as_deref(),
            Some("sk-a-canonical-secret"),
            "deleting B must not delete A's canonical secret"
        );
        assert_eq!(
            store_double
                .get_authoritative(&a_custom)
                .unwrap()
                .as_deref(),
            Some("sk-a-custom-secret"),
            "deleting B must not delete A's tracked custom-slot secret"
        );
        assert!(
            store_double.ops().iter().all(|op| op
                != &format!("delete:{}:{}", a_canonical.service, a_canonical.account)
                && op != &format!("delete:{}:{}", a_custom.service, a_custom.account)),
            "no keyring delete op may target A's slots: {:?}",
            store_double.ops()
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// Export, `api_key`, and the reveal read (`record_api_key`) must fail closed
    /// on an unreachable-keyring file-fallback miss when the record names a
    /// validated pointer, while keyless records still answer `Ok(None)` without
    /// probing the keyring. Uses the two-backend `LazyProbeCredentialStore` so
    /// `os_backend` holds the real secret and `file_fallback` misses.
    #[test]
    fn export_api_key_and_reveal_hard_fail_on_unreachable_keyring_miss() {
        let root = section_test_dir("export-unreachable-");
        let os_backend = Arc::new(RecordingCredentialStore::new());
        let bootstrap = ProviderManager::new_for_test(&root, os_backend.clone());
        let keyed = bootstrap
            .save(
                "codex",
                None,
                "Keyed Provider".into(),
                "https://keyed.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-in-os-keyring".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let keyless = bootstrap
            .save(
                "codex",
                None,
                "Keyless Provider".into(),
                "https://keyless.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                None,
                CredentialEditAction::KeepExisting,
            )
            .expect("keyless create saves");
        let keyed_ref = CredentialReference::for_acp_provider("codex", &keyed.id);

        let lazy = Arc::new(LazyProbeCredentialStore::new(os_backend.clone(), true));
        let manager = ProviderManager::new_for_test(&root, lazy.clone());

        // Keyless reads never touch the keyring and return Ok(None) cleanly.
        assert_eq!(
            manager
                .api_key("codex", &keyless.id)
                .expect("keyless api_key read"),
            None
        );
        assert_eq!(
            manager
                .record_api_key("codex", &keyless)
                .expect("keyless record read"),
            None
        );
        assert!(
            !lazy.probed(),
            "a keyless read must not probe or mark the keyring instance"
        );

        let export_error = manager
            .export("codex")
            .expect_err("export must fail closed on unreachable keyring fallback miss");
        let export_message = format!("{export_error:#}");
        assert!(
            export_message.contains("OS keyring is unreachable")
                && export_message.contains(&keyed.id),
            "export error must name the unreachable keyring and provider: {export_message}"
        );

        let api_key_error = manager
            .api_key("codex", &keyed.id)
            .expect_err("api_key must fail closed on unreachable keyring fallback miss");
        assert!(
            format!("{api_key_error:#}").contains("OS keyring is unreachable"),
            "api_key error names unreachable keyring: {api_key_error:#}"
        );

        // Same read path `get_acp_provider_key` uses after `record_after_reload`.
        let fresh_keyed = manager
            .store()
            .record_after_reload("codex", &keyed.id)
            .expect("keyed record on disk");
        let reveal_error = manager
            .record_api_key("codex", &fresh_keyed)
            .expect_err("reveal must fail closed on unreachable keyring fallback miss");
        assert!(
            format!("{reveal_error:#}").contains("OS keyring is unreachable"),
            "reveal error names unreachable keyring: {reveal_error:#}"
        );
        assert_eq!(
            os_backend.get_authoritative(&keyed_ref).unwrap().as_deref(),
            Some("sk-in-os-keyring"),
            "the unreachable OS keyring secret must be left intact"
        );

        // A store containing ONLY a keyless provider still exports cleanly on outage.
        let keyless_root = section_test_dir("export-keyless-unreachable-");
        let keyless_lazy = Arc::new(LazyProbeCredentialStore::new(
            Arc::new(RecordingCredentialStore::new()),
            true,
        ));
        let keyless_only = ProviderManager::new_for_test(&keyless_root, keyless_lazy.clone());
        keyless_only
            .store()
            .upsert("codex", keyless.clone())
            .expect("seed keyless-only store");
        let keyless_export = keyless_only
            .export("codex")
            .expect("keyless-only export succeeds during keyring outage");
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&keyless_export).expect("export JSON array");
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0].get("api_key").is_none(),
            "keyless entry must omit api_key: {keyless_export}"
        );
        assert!(
            !keyless_lazy.probed(),
            "keyless export must not probe keyring"
        );

        // Positive control: a reachable OS keyring exports the real key normally.
        let reachable = Arc::new(LazyProbeCredentialStore::new(os_backend.clone(), false));
        let healthy = ProviderManager::new_for_test(&root, reachable);
        assert_eq!(
            healthy
                .api_key("codex", &keyed.id)
                .expect("healthy key read"),
            Some("sk-in-os-keyring".to_string())
        );
        let healthy_export = healthy.export("codex").expect("healthy export succeeds");
        assert!(
            healthy_export.contains("sk-in-os-keyring"),
            "reachable export includes the keyed provider's secret"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&keyless_root);
    }
}
