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

use crate::platform::credential_store::{
    CredentialEditAction, CredentialReference, CredentialStore, SystemCredentialStore,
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
        let agents = if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("读取 {} 失败", path.display()))?;
            serde_json::from_str::<AcpProvidersFile>(&raw)
                .with_context(|| format!("解析 {} 失败", path.display()))?
                .agents
        } else {
            HashMap::new()
        };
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
    credentials: SystemCredentialStore,
    claude_root: PathBuf,
    codex_root: PathBuf,
    kimi_root: PathBuf,
    /// per-agent 配置切换锁：apply 与 store 持久化之间互斥，防两个 switch 交错
    /// 导致 CLI 配置与 store.current 分裂（评审中危项）。按 agent 惰性建锁。
    switch_locks: Arc<parking_lot::Mutex<HashMap<String, Arc<parking_lot::Mutex<()>>>>>,
    /// Round-48 test seam: when armed (tests only), `save` parks here
    /// between its pre-lock record read and its under-lock fresh read — the
    /// exact window the credential-divergence guard re-validates, which is
    /// sub-millisecond in production and needs a rendezvous to inject a
    /// peer store write into. Production construction leaves the gate idle
    /// and the call is a no-op.
    #[cfg(test)]
    divergence_gate: Arc<DivergenceGate>,
}

/// Test-only rendezvous for the divergence-guard window (see the field doc
/// on [`ProviderManager`]). Lifecycle: the test arms the gate, hands it to
/// the worker's manager, awaits `Arrived` (the worker is now parked between
/// the two reads), lands the peer write, then `Release`s.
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

    /// Called from `save` under test: parks until the test releases, and is
    /// a no-op unless the gate was armed.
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
    /// deadline passes).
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
fn surviving_owner_under_lock(
    fresh_record: &Option<ProviderRecord>,
) -> Option<&CredentialReference> {
    fresh_record
        .as_ref()
        .and_then(|record| record.credential.as_ref())
}

impl ProviderManager {
    pub fn new(credentials: SystemCredentialStore) -> Result<Self> {
        let home = crate::platform::os::user_home_dir();
        Ok(Self {
            store: AcpProvidersStore::load_or_empty(),
            credentials,
            claude_root: home.join(".claude"),
            codex_root: home.join(".codex"),
            kimi_root: super::introspect::kimi_data_root(),
            switch_locks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(test)]
            divergence_gate: Arc::default(),
        })
    }

    /// Round-48 test-only constructor: pairs the manager with an ARMED
    /// divergence-window gate so a test can land a peer store write between
    /// `save`'s pre-lock read and its under-lock fresh read. Returns the
    /// gate for the test to await and release. (Constructs through
    /// `Self::new` instead of re-spelling the field list, so a new field
    /// cannot be forgotten here.)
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

    /// 取 Provider 的 API key（keyring）。配置了引用但取不到时按未配置处理。
    pub fn api_key(&self, agent: &str, provider_id: &str) -> Result<Option<String>> {
        let reference = CredentialReference::for_acp_provider(agent, provider_id);
        match self.credentials.get(&reference) {
            Ok(value) => Ok(value),
            Err(error) => {
                eprintln!(
                    "[pinvou3-app] read {} provider credential failed: {}",
                    agent, error
                );
                Ok(None)
            }
        }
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
                    has_credential: record.credential.is_some(),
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
    ) {
        if let (Some(wrote), Some(wrote_value)) = (wrote, wrote_value) {
            if surviving_owner == Some(wrote) {
                return;
            }
            // A skipped or failed take-back must be visible in the log: the
            // guard read error leaves this call's just-written key orphaned,
            // and a failed delete strands it — both are quieter than the
            // peer-clobber they prevent, but the operator still needs to
            // know the reference survived (round-4-4 review; the IMA
            // rollback logs its failures the same way).
            let current = match self.credentials.get_authoritative(wrote) {
                Ok(current) => current,
                Err(error) => {
                    log::warn!(
                        "credential take-back skipped after the failed save: the authoritative read of {wrote:?} failed: {error}"
                    );
                    return;
                }
            };
            if current.as_deref() == Some(wrote_value) {
                if let Err(error) = self.credentials.delete(wrote) {
                    log::warn!(
                        "credential take-back after the failed save could not delete {wrote:?}: {error}"
                    );
                }
            }
        }
    }

    /// Round-1 review M2: restores a pre-upsert DELETED key when the save
    /// failed and the surviving on-disk record still names the reference —
    /// the delete ran before the persist was attempted, so without this the
    /// record keeps advertising `has_credential: true` over an emptied
    /// keychain (the captured value is the only copy left). Fires only on
    /// the pointer the record actually names (`surviving_owner == Some(
    /// reference)`, the same ownership signal the take-back uses) AND only
    /// into a slot this call's delete actually emptied (round-2 M2: a peer
    /// write at the same reference owns the slot now); a keyless delete
    /// captured None and restores nothing. Returns the
    /// restore failure — if any — so the caller appends it to the error it
    /// is already propagating; a credential loss is never swallowed.
    fn restore_deleted_key_after_failed_save(
        &self,
        reference: &CredentialReference,
        deleted_key_value: Option<&str>,
        surviving_owner: Option<&CredentialReference>,
    ) -> Option<anyhow::Error> {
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
        // Round-40 review: track what THIS call wrote so the under-lock bail
        // below can take it back — the credential work runs before the
        // section lock (it can park on a keychain prompt), and a peer delete
        // landing in that window must not leave the just-written key in the
        // keychain under a reference no record names any more.
        let mut written_credential: Option<CredentialReference> = None;
        // The plaintext value THIS call wrote at `written_credential`. The
        // persist-failure take-back below re-reads the entry and only deletes
        // while it still holds this exact value (round-49 review).
        let mut written_key_value: Option<String> = None;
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
        let credential = match api_key_action {
            CredentialEditAction::Replace => {
                let key = api_key
                    .as_deref()
                    .with_context(|| "替换 Provider key 时 api_key 不能为空")?;
                self.credentials.set(&reference, key)?;
                written_credential = Some(reference.clone());
                written_key_value = Some(key.to_string());
                Some(reference.clone())
            }
            CredentialEditAction::KeepExisting => match self.credentials.get(&reference)? {
                Some(_) => Some(reference.clone()),
                None => match api_key {
                    Some(key) => {
                        self.credentials.set(&reference, &key)?;
                        written_credential = Some(reference.clone());
                        written_key_value = Some(key.to_string());
                        Some(reference.clone())
                    }
                    None => existing
                        .as_ref()
                        .and_then(|record| record.credential.clone()),
                },
            },
            CredentialEditAction::Delete => {
                // Round-6 review: capture the deleted value AUTHORITATIVELY.
                // The plain `get` is served from the process VALUE_CACHE: a
                // peer rotation landing after this process's last read stays
                // invisible there, so a failed persist would restore the
                // stale cached value over the real pre-delete secret. The
                // delete itself clears backend+cache afterwards.
                deleted_key_value = self.credentials.get_authoritative(&reference)?;
                self.credentials.delete(&reference).ok();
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
        // Round-44 review: the KeepExisting arms decide from the pre-lock
        // keychain read and the pre-lock record clone (the credential work
        // runs before the section lock because it can park on a keychain
        // prompt). A peer `--delete-key` landing in that window removes the
        // keychain entry AND clears the record's credential; re-derive the
        // carried reference from the fresh record under the held lock so
        // the upsert cannot resurrect a `has_credential: true` whose
        // keychain entry is already gone.
        let keep_existing_carry = matches!(api_key_action, CredentialEditAction::KeepExisting)
            && written_credential.is_none();
        // 编辑**生效中**的 Provider 必须同步重写 CLI 配置，否则 base_url/模型
        // 不生效、生效区展示陈旧（评审中危项）。与 switch 同锁防交错；current
        // 判定必须移入锁内（复审 N1）：否则「锁外判定 current==A → 并发 switch
        // 完成（config=B, current=B）→ 本线程持锁 apply A」会留下「CLI 配置=A、
        // store.current=B」的分裂态。
        let lock = self.switch_lock(agent);
        let _switch_guard = lock.lock();
        // Round-37 review MAJOR: one flock across the fresh `current` read,
        // the vendor-config apply AND the store persist — same split-brain
        // closure as `switch` (a peer switch landing between the read and
        // the persist used to leave config/store disagreeing).
        let _section = self.store.section_lock();
        // Round-39 review: the update pre-check ran outside this flock (the
        // credential work between the two locks can park on a keychain
        // prompt), so a peer delete landing in that window used to be
        // resurrected by `upsert_locked` — reporting `has_credential: true`
        // from the stale `existing` clone while the real credential was
        // already gone. Re-validate under the held lock: updating a record a
        // peer removed fails honestly instead.
        // Round-48 test seam: parks a test worker here — between the
        // pre-lock read above and the fresh re-read below — so the test can
        // land a peer store write inside the exact window this guard
        // re-validates. No-op unless the gate was armed by a test.
        #[cfg(test)]
        self.divergence_gate.wait_while_armed();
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
            self.take_back_untouched_key(
                written_credential.as_ref(),
                written_key_value.as_deref(),
                None,
            );
            anyhow::bail!("Provider 不存在: {}", record.id);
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
        if let (Some(wrote), Some(fresh)) = (&written_credential, fresh_record.as_ref()) {
            let existing_pointer = existing
                .as_ref()
                .and_then(|record| record.credential.clone());
            if fresh.credential != existing_pointer {
                // Round-49 review: the reference is deterministic, so a
                // genuine divergence only moves the pointer in one of two
                // directions. `Some → None` (a peer cleared it) must take
                // the written key back — the peer already deleted the
                // keychain entry, so ours would be an orphan. `None → Some`
                // is a peer FIRST-KEY save landing in this window: the entry
                // at the reference is now the peer's committed, live pointer,
                // and our value was clobbered anyway — deleting it would
                // leave the peer's record with `has_credential: true` over an
                // empty keychain, so the key SURVIVES this honest bail and
                // the retry re-reads the peer's record fresh.
                if fresh.credential.is_none() {
                    // Same narrowed read-compare-delete as the persist-failure
                    // arms: a peer rotation landing in the pre-lock window
                    // replaced the value and owns the entry, so it survives
                    // this bail. No surviving owner: the on-disk record's
                    // pointer is None (this branch's condition), so nothing
                    // names the reference.
                    self.take_back_untouched_key(Some(wrote), written_key_value.as_deref(), None);
                }
                anyhow::bail!(
                    "Provider {} 被并发修改（凭据已被另一端更改），请重试",
                    record.id
                );
            }
        }
        if keep_existing_carry {
            // Borrow, don't move (round-2 M1): the failure arms below derive
            // the surviving owner from this same fresh record.
            record.credential = fresh_record
                .as_ref()
                .and_then(|fresh| fresh.credential.clone());
        }
        if self.store.current_fresh_locked(agent).as_deref() == Some(record.id.as_str()) {
            // Round-46 note: this keychain read parks inside the section
            // when the keychain prompts. Moving it pre-lock would apply a
            // stale key value if a peer Replace landed in the window (the
            // reference is deterministic, so there is no pointer change to
            // re-validate against), so the read stays here; `spawn_blocking`
            // at the command boundary keeps it off the async runtime, and
            // the section-lock degrade remains the bounded safety valve.
            let key = self.api_key(agent, &record.id)?;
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
                let surviving_owner = surviving_owner_under_lock(&fresh_record);
                self.take_back_untouched_key(
                    written_credential.as_ref(),
                    written_key_value.as_deref(),
                    surviving_owner,
                );
                if let Some(restore_error) = self.restore_deleted_key_after_failed_save(
                    &reference,
                    deleted_key_value.as_deref(),
                    surviving_owner,
                ) {
                    return Err(anyhow::anyhow!(
                        "{error:#}; 且回写已删除的 key 失败（Provider 记录仍声明持有凭据）: {restore_error:#}"
                    ));
                }
                return Err(error);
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
                let surviving_owner = surviving_owner_under_lock(&fresh_record);
                self.take_back_untouched_key(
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
                    &reference,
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
                return match restore_error {
                    None => Err(reverted),
                    Some(restore_error) => Err(anyhow::anyhow!(
                        "{reverted:#}; 且回写已删除的 key 失败（Provider 记录仍声明持有凭据）: {restore_error:#}"
                    )),
                };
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
                let surviving_owner = surviving_owner_under_lock(&fresh_record);
                self.take_back_untouched_key(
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
                if let Some(restore_error) = self.restore_deleted_key_after_failed_save(
                    &reference,
                    deleted_key_value.as_deref(),
                    surviving_owner,
                ) {
                    return Err(anyhow::anyhow!(
                        "{error:#}; 且回写已删除的 key 失败（Provider 记录仍声明持有凭据）: {restore_error:#}"
                    ));
                }
                return Err(error);
            }
        }
        Ok(record)
    }

    /// 删除 Provider。若删除的是当前 Provider：**先回退 CLI 配置**（成功后才
    /// 删除 store 记录与凭据）——避免「配置残留 pv-* 但 store 已无记录、
    /// 无法再通过 App 恢复」的状态（M1 delete 路径）。
    pub fn delete(&self, agent: &str, provider_id: &str) -> Result<Option<ProviderRecord>> {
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
        if removed.is_some() {
            // Round-46 note: this keychain delete intentionally stays inside
            // the section. The reference is deterministic, so deleting it
            // after releasing the lock would race a peer re-creating the
            // same provider id — the peer's freshly set key would be
            // deleted by this stale call. The delete targets an
            // already-ACL'd item (no unlock prompt class), and the
            // section-lock degrade remains the bounded safety valve.
            let reference = CredentialReference::for_acp_provider(agent, provider_id);
            self.credentials.delete(&reference).ok();
        }
        Ok(removed)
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
        // Round-37 review MAJOR: the cross-process flock now spans the WHOLE
        // decision section — fresh reads, the vendor-config apply AND the
        // store persist. Under one flock per store primitive, a peer
        // process could land its own apply between this switch's apply and
        // its persist: config.toml pointed at the peer's target while
        // `store.current` recorded ours (the existence re-check could not
        // catch it — the target still existed), and the next spawn injected
        // this target's key into the peer's endpoint. The `*_locked` store
        // primitives reuse the held flock instead of re-acquiring.
        //
        // Round-46 review MAJOR: the keychain read below used to run inside
        // the section flock, so a parked keychain prompt (locked keychain,
        // ACL re-authorization) held the flock for minutes and drove every
        // peer past SECTION_LOCK_TIMEOUT into the proceed-unlocked degrade
        // — the lost-update window the flock exists to close. The reference
        // is deterministic (`for_acp_provider`), so the read needs no store
        // state: fetch the key BEFORE the section and reuse it under the
        // lock. Residual: a peer Replace landing inside the sub-second
        // peek→lock window leaves this switch applying the previous key
        // value; the next switch/save converges it (a visible 401, never a
        // silent lost update).
        let peek_key = self.api_key(agent, provider_id)?;
        let _section = self.store.section_lock();
        // Fresh read under the section lock: a stale in-memory record could
        // apply a provider a peer process already removed (the CLI's boot
        // can be hours old); the persist-side existence re-check below is
        // the second half of the same guard.
        let record = self
            .store
            .record_fresh_locked(agent, provider_id)
            .with_context(|| format!("Provider 不存在: {provider_id}"))?;
        let key =
            peek_key.with_context(|| "Provider 未配置 API key，无法切换；请先保存 API key")?;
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
                api_key: self.api_key(agent, &record.id)?,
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
                let _ = self.credentials.delete(&reference);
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
        manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);
        assert_eq!(
            SystemCredentialStore::new().get(&reference).expect("get"),
            None,
            "the matching entry must be taken back"
        );

        // A peer rotation replaced the value first: the peer's entry survives.
        manager.credentials.set(&reference, "sk-peer").expect("set");
        manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);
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
        manager.take_back_untouched_key(Some(&reference), Some("sk-peer"), Some(&other));
        assert_eq!(
            SystemCredentialStore::new().get(&reference).expect("get"),
            None,
            "an entry the surviving owner does not name is still reclaimed"
        );

        // The `None` arms (nothing written / no recorded value) are no-ops.
        manager.credentials.set(&reference, "sk-peer").expect("set");
        manager.take_back_untouched_key(None, Some("sk-peer"), None);
        manager.take_back_untouched_key(Some(&reference), None, None);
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

        manager.take_back_untouched_key(Some(&reference), Some("sk-mine"), None);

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
            &reference,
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
        // The slot must hold THIS call's value — live and usable, never
        // emptied (the original was already overwritten before the persist
        // ran; there is nothing to roll back to).
        assert_eq!(
            manager
                .api_key("codex", &created.id)
                .expect("keychain read")
                .as_deref(),
            Some("sk-persist-fault-replacement"),
            "the persist-failed Replace must not empty the slot its surviving record names",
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
            Some("sk-persist-fault-replacement"),
            "the persist-failed Replace must not empty the slot its surviving record names",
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

    /// Round-2 review M1 regression pin: the round-1 Delete restore derived
    /// its ownership signal from the pre-lock `existing` snapshot, and a
    /// Delete skips the divergence guard (`written_credential` is None) — so
    /// a peer `--delete-key` clearing the pointer inside the parked window
    /// plus a persist failure made the restore resurrect a key the
    /// surviving record no longer names (an invisible orphan a later
    /// KeepExisting save would silently re-adopt). The owner must come from
    /// the under-lock fresh record, so the restore stays silent. Gate seam
    /// + chmod fault, same shape as the peer-clear and fault pins (unix-only,
    /// self-skip when the mode is not enforced).
    #[cfg(unix)]
    #[test]
    fn save_skips_the_delete_restore_when_a_peer_clears_the_pointer() {
        use std::os::unix::fs::PermissionsExt;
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
            // The worker's Delete parks between its pre-lock read (which
            // saw the keyed record) and the under-lock fresh read — after
            // it already captured and destroyed the keychain entry.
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
        // is cleared on disk (the keychain entry is already gone — the
        // worker's own delete removed it).
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        file["agents"]["codex"]["providers"][0]["credential"] = serde_json::Value::Null;
        fs::write(&store_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        // Fault the metadata persist while the worker is still parked, then
        // let it proceed into the failing upsert.
        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        gate.release();

        let result = worker.join().unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted delete must fail");
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read"),
            None,
            "a peer-cleared pointer must not be resurrected by the Delete restore",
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

    /// Round-2 review M2 regression pin: the round-1 Delete restore was an
    /// unconditional `set` — a peer Replace committing inside the parked
    /// window (its write lands at the same deterministic reference, so the
    /// pointer never moves and no divergence guard sees it) plus our
    /// persist failure made the stale captured value silently revert the
    /// peer's committed rotation. The restore must only fill a slot this
    /// call's delete actually emptied (read-compare-write, the mirror of
    /// the take-back's read-compare-delete).
    #[cfg(unix)]
    #[test]
    fn save_skips_the_delete_restore_when_a_peer_owns_the_slot() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, home) = locked_provider_env("peer-replace-delete-restore");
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
            // The worker's Delete parks after capturing and destroying the
            // keychain entry, before the under-lock fresh read.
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
        // The peer's Replace completes inside the window: it writes its new
        // key into the slot the worker's delete just emptied, and its
        // successful save leaves the on-disk pointer unchanged (the same
        // deterministic reference) — which is exactly why no divergence
        // guard observes the peer.
        let reference = CredentialReference::for_acp_provider("codex", &created.id);
        SystemCredentialStore::new()
            .set(&reference, "sk-round2-peer-rotation")
            .expect("peer keychain write");
        let original_mode = fs::metadata(&home).unwrap().permissions().mode();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
        let fault_induced = fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        gate.release();

        let result = worker.join().unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(original_mode)).unwrap();
        if !fault_induced {
            let _ = fs::remove_dir_all(&home);
            return;
        }

        result.expect_err("the persist-faulted delete must fail");
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read")
                .as_deref(),
            Some("sk-round2-peer-rotation"),
            "the restore must not clobber a peer's committed key",
        );
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
        let record = &file["agents"]["codex"]["providers"][0];
        assert_eq!(
            record["credential"]["account"],
            format!("codex:{}", created.id).as_str(),
            "the surviving record keeps advertising the credential the peer owns",
        );
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn save_takes_back_the_written_key_when_a_peer_clears_the_pointer() {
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
            // record) and the under-lock fresh read — the exact window the
            // guard re-validates.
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
        // is already gone).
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
        // Release only AFTER the rewrite is on disk: the worker's fresh
        // re-read must observe it.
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
            "the save must take back the key it wrote"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Round-49 review, the mirror direction of the peer-clear test: a peer
    /// FIRST-KEY save landing in the same parked window moves the pointer
    /// `None → Some`, so the entry at the deterministic reference is now the
    /// PEER's committed, live pointer. The save must still refuse honestly,
    /// but must NOT take back the key it wrote — deleting it would leave the
    /// peer's record with `has_credential: true` over an empty keychain (our
    /// value was clobbered by the peer's write anyway).
    #[test]
    fn save_keeps_the_written_key_when_a_peer_commits_a_first_key() {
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
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<Arc<DivergenceGate>>();
        let worker = std::thread::spawn(move || {
            // Same parked window as the peer-clear test: the worker's save
            // has written its key and read the keyless record, then parks
            // before the under-lock fresh read.
            let (worker_manager, gate) =
                ProviderManager::new_with_armed_divergence_gate(SystemCredentialStore::new());
            gate_tx.send(gate).unwrap();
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

        // The peer lands its FIRST-KEY save inside the parked window: the
        // keychain entry at the reference now holds the PEER's value and the
        // store file carries the peer's committed `Some(reference)` pointer.
        let gate = gate_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must hand over the gate");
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
        // Release only AFTER the peer writes are on disk: the worker's fresh
        // re-read must observe them.
        gate.release();

        let result = worker.join().unwrap();
        let error = result.expect_err("the diverged save must fail honestly");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("被并发修改"),
            "the refusal must name the concurrent modification, got: {rendered}"
        );
        assert_eq!(
            SystemCredentialStore::new()
                .get(&reference)
                .expect("keychain read")
                .as_deref(),
            Some("sk-round49-peer-first-key"),
            "the peer's live key must survive the refused save"
        );
        let _ = fs::remove_dir_all(&home);
    }
}
