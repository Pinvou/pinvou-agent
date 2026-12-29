use codewhale_secrets::{
    DefaultKeyringStore, LEGACY_SECRET_BACKEND_ENV, SECRET_BACKEND_ENV, Secrets, SecretsError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(test)]
use std::thread;
use std::time::Instant;

const MODEL_API_KEY_SERVICE: &str = "pinvou3-model-api-key";

/// 进程级凭据值缓存(键 = `(service, account)`,值 = 缓存的凭据,`None` 表示"已知不存在")。
///
/// **目的**:缓解 macOS ad-hoc 签名下 Keychain 反复弹窗(#175)。macOS Keychain 的 ACL
/// 以应用代码签名身份(designated requirement)识别可信应用;社区版 DMG 是 ad-hoc 签名
/// (`signingIdentity = "-"`),只有 cdhash、无稳定证书身份,无法建立持久 ACL —— 导致
/// "始终允许"无效、每次访问 keychain item 都重新判定为未授权应用并弹窗。`keyring` crate
/// 的 macOS 后端用经典 `SecKeychainAddGenericPassword` API,创建 item 时不设自定义 ACL,
/// 完全依赖默认访问控制,ad-hoc 下默认访问控制无法稳定放行。
///
/// 缓存让同一凭据在一次进程生命周期内只访问 Keychain 一次:首次 `get` 触发授权弹窗
/// (用户点"允许"后本次成功读取并缓存),之后命中缓存即不触碰 Keychain,应用使用期间不再
/// 反复弹窗。重启应用后首次访问仍会弹一次(详见 `docs/macos-keychain-弹窗说明.md`)。
///
/// **并发正确性**:Keychain 读取可能因授权弹窗阻塞数秒至数分钟。若 `get` 在"读缓存未命中
/// → 访问 Keychain → 回写缓存"期间释放锁,并发场景会出两类问题:① 多线程同时未命中同一
/// key → 都访问 Keychain → 都弹窗(重复弹窗);② 线程 A 读到旧值阻塞中、线程 B `set` 新值
/// 已更新缓存,A 读完后用旧值覆盖缓存 → 此后进程持续返回陈旧密钥(凭据正确性 bug)。为此
/// `KEY_LOCKS` 为每个 `(service, account)` 维护一把 `Arc<Mutex<()>>`,`get`/`set`/`delete`
/// 在"访问 Keychain + 读写值缓存"整段持有对应 key 的锁,串行化同一凭据的所有操作;不同 key
/// 互不阻塞。锁内部从不嵌套 `value_cache`/`KEY_LOCKS` 之外的锁,无死锁风险。
/// Sole exception: after a successful `delete`, the lock registration is
/// removed only when no in-flight thread still holds the old lock handle
/// (`Arc::strong_count` gate); otherwise the registration stays and
/// converges on the next `delete`, so mutual exclusion never breaks.
///
/// **安全权衡**:缓存值为明文 secret,仅在进程内存(不落盘),与本 crate 内其他明文 secret
/// 在内存中的驻留(如 bridge 注入给引擎的 api_key、marketplace 经进程内注册表下发的 mcp
/// secret)同等敏感等级,均仅驻留进程内存、不落盘。Keychain 仍是单一真相源:`set`/`delete`
/// 同步更新缓存;环境变量路径不经过此缓存。仅 `Ok` 结果缓存(含 `Ok(None)`),`Err` 不缓存,
/// 允许临时性 Keychain 故障(或用户在授权弹窗上点"拒绝")后下次重试自愈。
///
/// **陈旧边界**:`Ok(None)`("已知不存在")会缓存整个进程生命周期;若运行期间用户经"钥匙串
/// 访问"App 或其它进程新增了该 item,本应用在重启前仍读到 `None`(设置页误显示"未配置")。
/// 这是进程级内存缓存的固有边界,正常改 keychain 的路径走应用 UI(经 `set`/`delete` 同步
/// updating the cache synchronously), so the impact is limited. The
/// symmetric cost: after a successful `delete` the `None` placeholder is no
/// longer kept (preventing unbounded accumulation for dynamic keys), so the
/// first `get` after a delete touches the keyring backend once more — under
/// macOS ad-hoc signing this can surface one extra authorization prompt;
/// this trades "at most one backend access per delete" for cache
/// correctness and does not affect #175's "no repeated prompts during use"
/// goal.
static VALUE_CACHE: OnceLock<Mutex<HashMap<(String, String), Option<String>>>> = OnceLock::new();

fn value_cache() -> &'static Mutex<HashMap<(String, String), Option<String>>> {
    VALUE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 每个 `(service, account)` 一把锁,串行化同一凭据的"访问 Keychain + 读写值缓存",
/// 消除并发下的重复弹窗与陈旧覆盖(见 `VALUE_CACHE` 的"并发正确性"小节)。不同 key 互不阻塞。
static KEY_LOCKS: OnceLock<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>> = OnceLock::new();

fn key_locks() -> &'static Mutex<HashMap<(String, String), Arc<Mutex<()>>>> {
    KEY_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取(或惰性创建)某 `(service, account)` 对应的 per-key 锁。锁句柄为 `Arc`,克隆后
/// 在释放 `key_locks` 自身锁的前提下被调用方持有,确保"取锁"不与"持锁"嵌套、无死锁。
fn key_lock_for(service: &str, account: &str) -> Arc<Mutex<()>> {
    let key = (service.to_string(), account.to_string());
    // Only take the lock handle; a holder panic must not take down sessions:
    // follow the repo-wide poisoned-lock recovery convention.
    let mut locks = key_locks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}
const SEARCH_API_KEY_SERVICE: &str = "pinvou3-search-api-key";
const MCP_SECRET_SERVICE: &str = "pinvou3-mcp-secret";
const IMA_SECRET_SERVICE: &str = "pinvou3-ima-secret";
const ACP_PROVIDER_KEY_SERVICE: &str = "pinvou3-acp-provider-key";
const REMOTE_KNOWLEDGE_TOKEN_SERVICE: &str = "pinvou3-remote-knowledge-token";
const SHARED_KNOWLEDGE_BACKUP_SERVICE: &str = "pinvou3-shared-knowledge-backup";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialReference {
    pub service: String,
    pub account: String,
    pub version: u32,
}

impl CredentialReference {
    pub fn for_model(model_id: &str) -> Self {
        Self {
            service: MODEL_API_KEY_SERVICE.to_string(),
            account: format!("model:{model_id}"),
            version: 1,
        }
    }

    pub fn for_search_provider(provider: &str) -> Self {
        Self {
            service: SEARCH_API_KEY_SERVICE.to_string(),
            account: format!("search:{provider}"),
            version: 1,
        }
    }

    pub fn for_mcp_secret(tool_id: &str, target: &str, secret_name: &str) -> Self {
        Self {
            service: MCP_SECRET_SERVICE.to_string(),
            account: format!("mcp:{tool_id}:{target}:{secret_name}"),
            version: 1,
        }
    }
    pub fn for_ima_secret(secret_name: &str) -> Self {
        Self {
            service: IMA_SECRET_SERVICE.to_string(),
            account: format!("ima:{secret_name}"),
            version: 1,
        }
    }

    /// ACP Provider（第三方中转）的 API key 引用。`agent` 使用 AgentBackend 的
    /// `agent_id()` 值（"codex"/"claude"/"kimi"）。
    pub fn for_acp_provider(agent: &str, provider_id: &str) -> Self {
        Self {
            service: ACP_PROVIDER_KEY_SERVICE.to_string(),
            account: format!("{agent}:{provider_id}"),
            version: 1,
        }
    }

    pub fn for_remote_knowledge(server_id: &str) -> Self {
        Self {
            service: REMOTE_KNOWLEDGE_TOKEN_SERVICE.to_string(),
            account: format!("server:{server_id}"),
            version: 1,
        }
    }

    pub fn for_remote_knowledge_join(request_id: &str) -> Self {
        Self {
            service: REMOTE_KNOWLEDGE_TOKEN_SERVICE.to_string(),
            account: format!("join:{request_id}"),
            version: 1,
        }
    }

    pub fn for_shared_knowledge_backup() -> Self {
        Self {
            service: SHARED_KNOWLEDGE_BACKUP_SERVICE.to_string(),
            account: "local-restore-identity".to_string(),
            version: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum CredentialState {
    #[default]
    Missing,
    Configured,
    EnvOverride,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CredentialEditAction {
    KeepExisting,
    Replace,
    Delete,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialMigrationResult {
    pub migrated_count: usize,
    pub skipped_count: usize,
    pub failed_model_ids: Vec<String>,
    pub failed_search_providers: Vec<String>,
    pub settings_sanitized: bool,
    /// Search-provider credentials the migration marked removed without
    /// deleting their keyring secret. The migration runs inside
    /// `UserPrefs::update_transaction` closures (and transaction-free on
    /// load, where callers drop the deferral), so deleting there would
    /// destroy the secret before the save committed — a later failure in the
    /// same transaction aborts with disk prefs untouched and the provider
    /// left configured-but-secretless. Callers must delete these references
    /// only after their save committed, via
    /// `UserPrefs::update_transaction_with_post_commit` so the delete stays
    /// inside the prefs-lock critical section (a delete that ran after the
    /// lock was released could destroy a secret a concurrent replacement of
    /// the same deterministic reference had just committed), where a failed
    /// delete merely orphans the credential (the benign direction).
    #[serde(default)]
    pub deferred_search_deletes: Vec<CredentialReference>,
}

impl CredentialMigrationResult {
    /// Whether any plaintext→keychain migration failed (a model or a search
    /// provider). The gate every persisting caller refuses at: a failed
    /// migration leaves the plaintext key in memory only, and the sanitize
    /// on a subsequent save would erase it from its only durable location.
    pub fn has_failures(&self) -> bool {
        !self.failed_model_ids.is_empty() || !self.failed_search_providers.is_empty()
    }
}

/// The refusal text every persisting caller returns when
/// [`CredentialMigrationResult::has_failures`] is true: the plaintext key
/// exists in memory only, and a save would sanitize it out of settings.json.
/// Defined once so the prefs transaction gate and the GUI settings command
/// return (and tests assert) one identical string.
pub(crate) const CREDENTIAL_STORE_UNAVAILABLE_ERROR: &str =
    "credential store unavailable; please reconfigure API Key";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialError {
    message: String,
}

impl CredentialError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: redact_secret(&message.into()),
        }
    }

    pub fn user_message(&self) -> String {
        self.message.clone()
    }
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CredentialError {}

pub trait CredentialStore {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError>;
    /// Authoritative read for transactional snapshots (review P2): must
    /// reflect the SHARED backend state rather than any process-local
    /// cache. `SystemCredentialStore` overrides this to skip VALUE_CACHE
    /// (its process-local cache survives other processes' committed
    /// writes, so a cached capture would restore a stale value over the
    /// last committed one on rollback); stores without a cache boundary
    /// keep the default, which is authoritative by construction.
    fn get_authoritative(
        &self,
        reference: &CredentialReference,
    ) -> Result<Option<String>, CredentialError> {
        self.get(reference)
    }
    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError>;
    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError>;
    /// Whether `reference.service`'s reads are currently served by the
    /// file-backed fallback because the OS keyring could not be reached. In
    /// that state a `get` miss cannot distinguish "never stored" from
    /// "stored in the OS keyring we cannot reach", so secret-classification
    /// callers must treat a miss as a store read failure (skip now, retry on
    /// the next startup / fail the install loudly) instead of an absent
    /// credential. `false` by default: stores without a fallback path have no
    /// such ambiguity.
    fn os_keyring_unreachable(&self, reference: &CredentialReference) -> bool {
        let _ = reference;
        false
    }
}

fn secrets_error(err: SecretsError) -> CredentialError {
    CredentialError::new(format!(
        "credential store access failed; please reconfigure API Key or repair system credential access: {err}"
    ))
}

/// 复用底座 codewhale-secrets,但**按 `reference.service` 选 keyring 命名空间**:
/// keyring 条目 = `(reference.service, reference.account)`,与历史命名空间
/// (`pinvou3-model-api-key` / `pinvou3-mcp-secret`)**保持一致** —— 升级不丢已存凭据。
/// OS keyring 优先,不可用(无 D-Bus / headless 服务器)自动回退 FileKeyringStore。
/// 每个 service 一个 `Secrets`,首次用到时惰性构造并缓存。
#[derive(Clone, Default)]
pub struct SystemCredentialStore {
    cache: Arc<Mutex<HashMap<String, Arc<Secrets>>>>,
    /// Services whose cached `Secrets` is the file fallback because the OS
    /// keyring `probe()` failed (see `secrets_for`). Read through
    /// `os_keyring_unreachable`: under fallback, a `get` miss may be a
    /// credential sitting in the unreachable OS keyring, so it must be
    /// classified as a store failure rather than an absent credential.
    /// Write-once per store instance and sticky for its lifetime — a healed
    /// keyring is re-probed when the next process constructs a fresh store
    /// (a process can hold several instances, e.g. one per feature, each
    /// probing independently).
    fallback_services: Arc<Mutex<HashMap<String, ()>>>,
}

/// Whether the ambient environment explicitly selects the file-backed secret
/// store: `CODEWHALE_SECRET_BACKEND` (or, when the primary variable is unset
/// or blank, its legacy alias) set to one of the facade's file values
/// (`file`/`local`/`json`). Mirrors the facade's `auto_detect` selection
/// precedence and value matching; unset, blank, system aliases and unknown
/// values all read `false`, leaving the keyring-first policy in `secrets_for`
/// untouched.
fn secret_backend_selection_is_file() -> bool {
    let configured = std::env::var(SECRET_BACKEND_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var(LEGACY_SECRET_BACKEND_ENV).ok());
    let Some(value) = configured
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    matches!(
        value.to_ascii_lowercase().as_str(),
        "file" | "local" | "json"
    )
}

impl SystemCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取(或惰性构造 + 缓存)某 keyring service 对应的 Secrets 后端。
    ///
    /// 所有桌面平台策略一致:优先系统凭据存储(macOS Keychain / Windows Credential
    /// Manager / Linux Secret Service),只有 `probe()` 明确失败时才回退文件存储。
    ///
    /// macOS ad-hoc 构建的签名身份不稳定,可能让 Keychain 再次请求授权,但这不应成为
    /// 默认降级成明文存储的理由；稳定签名可改善授权体验,安全默认值仍应保持 Keychain。
    fn secrets_for(&self, service: &str) -> Arc<Secrets> {
        let started_at = Instant::now();
        log::info!(
            "[credential_store] secrets_for lock wait start service={}",
            service
        );
        // On a cache miss the backend is rebuilt and the entry replaced as a
        // whole, with no partial writes; poisoned-lock recovery keeps consistency.
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        log::info!(
            "[credential_store] secrets_for lock acquired service={} elapsed_ms={}",
            service,
            started_at.elapsed().as_millis()
        );
        if let Some(existing) = cache.get(service) {
            log::info!(
                "[credential_store] secrets_for cache hit service={} elapsed_ms={}",
                service,
                started_at.elapsed().as_millis()
            );
            return existing.clone();
        }
        log::info!(
            "[credential_store] secrets_for cache miss service={}",
            service
        );
        // An explicit file-backend selection (`CODEWHALE_SECRET_BACKEND=file`,
        // the CodeWhale facade's documented knob — also the knob the CLI
        // contract suites set to sandbox credential reads) must not be
        // silently ignored by the keyring-first policy below. Any other value
        // (unset / system aliases / unknown) keeps that policy unchanged.
        if secret_backend_selection_is_file() {
            log::info!(
                "[credential_store] explicit file backend selected service={} elapsed_ms={}",
                service,
                started_at.elapsed().as_millis()
            );
            let arc = Arc::new(Secrets::file_backed());
            cache.insert(service.to_string(), arc.clone());
            return arc;
        }
        // Test hermeticity valve (marketplace reconcile hang, 2026-10-03):
        // placed AFTER the per-store cache consult above so the fake-backend
        // tests (inject_fake_secrets) are unaffected, and BEFORE the OS
        // keyring is probed. Harnesses that redirect PINVOU3_HOME cannot make
        // the OS keyring hermetic — on macOS a real-keyring read from an
        // ad-hoc-signed test binary can block indefinitely inside
        // SecKeychainFindGenericPassword on the ACL consent dialog
        // (rebuild_local_mcp_entry's placeholder resolution hung the whole
        // suite locally; Linux CI never sees it because its keyring probe
        // fails fast into the file fallback). Production builds never read
        // the flag.
        #[cfg(test)]
        if std::env::var_os("PINVOU3_TEST_KEYRING_FILE_FALLBACK").is_some() {
            log::info!(
                "[credential_store] test file-fallback flag set; using file keyring without probing the OS keyring"
            );
            return Arc::new(Secrets::file_backed());
        }
        let store = DefaultKeyringStore::new(service);
        log::info!("[credential_store] keyring probe start service={}", service);
        let secrets = match store.probe() {
            Ok(()) => {
                log::info!(
                    "[credential_store] keyring probe ok service={} elapsed_ms={}",
                    service,
                    started_at.elapsed().as_millis()
                );
                // No `fallback_services.remove` here: a backend is probed and
                // cached exactly once per store instance, so the flag can
                // never be set when this arm runs. The flag is deliberately
                // sticky for the instance's lifetime — a healed OS keyring is
                // picked up on the next process start, when a fresh store
                // re-probes.
                Secrets::new(Arc::new(store))
            }
            Err(err) => {
                log::warn!(
                    "[credential_store] keyring probe failed service={} elapsed_ms={} error={}",
                    service,
                    started_at.elapsed().as_millis(),
                    err
                );
                log::warn!("OS keyring 不可用({err}),改用文件回退凭证存储");
                self.fallback_services
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(service.to_string(), ());
                Secrets::file_backed()
            }
        };

        let arc = Arc::new(secrets);
        cache.insert(service.to_string(), arc.clone());
        log::info!(
            "[credential_store] secrets_for cached service={} elapsed_ms={}",
            service,
            started_at.elapsed().as_millis()
        );
        arc
    }

    /// Services whose OS-keyring probe failed in this store instance, so
    /// their credentials are served by (and would be written to) the
    /// plaintext file fallback. The GUI routes through
    /// [`CredentialStore::os_keyring_unreachable`] per reference; the CLI
    /// (round-47 review) calls this once per command instead — its binary
    /// installs no `log` implementation, so the fallback's own
    /// `log::warn!` never reached a terminal and a user could store an API
    /// key into the file fallback with no notice at all.
    pub fn os_keyring_fallback_services(&self) -> Vec<String> {
        self.fallback_services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Shared read path: `bypass_cache = false` keeps the prompt-avoidance
    /// cache semantics (fast path + double-check); `true` skips both cache
    /// lookups and reads the shared backend directly (the authoritative
    /// snapshot the transactional capture needs), while still taking the
    /// per-key lock and writing the observed value back so the cache ends
    /// up coherent with the backend.
    fn get_with_cache_policy(
        &self,
        reference: &CredentialReference,
        bypass_cache: bool,
    ) -> Result<Option<String>, CredentialError> {
        let cache_key = (reference.service.clone(), reference.account.clone());
        // 快路径:命中进程级缓存(含"已知不存在"的 None)即直接返回,不触碰 Keychain —— 这是
        // macOS ad-hoc 签名下避免反复弹窗的关键(见 VALUE_CACHE 注释)。
        if !bypass_cache {
            let cache = value_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(&cache_key) {
                log::info!(
                    "[credential_store] get cache hit service={} account={}",
                    reference.service,
                    reference.account
                );
                return Ok(cached.clone());
            }
        }
        // 未命中:取 per-key 锁,在持锁临界区内"再次检查缓存(double-check)→ 访问 Keychain
        // → 回写缓存",串行化同一凭据的所有并发 get/set/delete(见 VALUE_CACHE 并发小节)。
        let lock = key_lock_for(&reference.service, &reference.account);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        // double-check:另一线程可能刚把结果写入缓存,命中即避免重复访问 Keychain/重复弹窗。
        if !bypass_cache {
            let cache = value_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(&cache_key) {
                log::info!(
                    "[credential_store] get cache hit (double-check) service={} account={}",
                    reference.service,
                    reference.account
                );
                return Ok(cached.clone());
            }
        }
        let started_at = Instant::now();
        log::info!(
            "[credential_store] get start service={} account={}",
            reference.service,
            reference.account
        );
        let secrets = self.secrets_for(&reference.service);
        log::info!(
            "[credential_store] get backend ready service={} account={} elapsed_ms={}",
            reference.service,
            reference.account,
            started_at.elapsed().as_millis()
        );
        let result = secrets.get(&reference.account).map_err(secrets_error);
        log::info!(
            "[credential_store] get returned service={} account={} ok={} elapsed_ms={}",
            reference.service,
            reference.account,
            result.is_ok(),
            started_at.elapsed().as_millis()
        );
        // 仅缓存 Ok 结果(含 Ok(None));Err 不缓存,允许下次重试自愈。
        // 文件回退中的 None 可能只是 OS keyring 不可达,不能用它覆盖
        // 进程里仍可用的旧凭据。
        if let Ok(value) = &result {
            if value.is_some() || !self.os_keyring_unreachable(reference) {
                let mut cache = value_cache()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                cache.insert(cache_key, value.clone());
            }
        }
        result
    }
}

impl std::fmt::Debug for SystemCredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemCredentialStore").finish()
    }
}

impl CredentialStore for SystemCredentialStore {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        self.get_with_cache_policy(reference, false)
    }

    /// Authoritative override (review P2): skips both VALUE_CACHE lookups —
    /// the process-local cache survives other processes' committed writes
    /// (GUI and CLI share the persisted credential reference against the
    /// same backend), so a cached capture would let a failed commit's
    /// recovery restore a stale locally-observed value over the last
    /// committed one. The backend read itself keeps the per-key lock and
    /// writes the observed value back into the cache, so the cache ends up
    /// coherent with the shared backend after an authoritative read.
    fn get_authoritative(
        &self,
        reference: &CredentialReference,
    ) -> Result<Option<String>, CredentialError> {
        self.get_with_cache_policy(reference, true)
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        let started_at = Instant::now();
        log::info!(
            "[credential_store] set start service={} account={}",
            reference.service,
            reference.account
        );
        // 持 per-key 锁覆盖"访问 Keychain + 回写值缓存"整段,与 get/delete 采用同一锁范围,
        // 串行化同一凭据的所有并发写。若仅在缓存回写时加锁而后端写入在锁外,并发 set 的
        // 后端完成顺序与缓存回写顺序可能错位,导致缓存值与 Keychain 不一致(lost-update)。
        // 失败时不更新缓存,保留既有自愈语义(见 VALUE_CACHE 并发正确性小节)。
        let lock = key_lock_for(&reference.service, &reference.account);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let secrets = self.secrets_for(&reference.service);
        log::info!(
            "[credential_store] set backend ready service={} account={} elapsed_ms={}",
            reference.service,
            reference.account,
            started_at.elapsed().as_millis()
        );
        let result = secrets
            .set(&reference.account, value)
            .map_err(secrets_error);
        log::info!(
            "[credential_store] set returned service={} account={} ok={} elapsed_ms={}",
            reference.service,
            reference.account,
            result.is_ok(),
            started_at.elapsed().as_millis()
        );
        // 写入成功后同步更新缓存(仍在同一 per-key 临界区内),后续 get 命中即不再访问 Keychain。
        if result.is_ok() {
            let mut cache = value_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.insert(
                (reference.service.clone(), reference.account.clone()),
                Some(value.to_string()),
            );
        }
        result
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        let started_at = Instant::now();
        log::info!(
            "[credential_store] delete start service={} account={}",
            reference.service,
            reference.account
        );
        // 持 per-key 锁覆盖"访问 Keychain + 回写值缓存"整段,锁范围与 get/set 一致
        // (见 VALUE_CACHE 并发正确性小节)。失败时不更新缓存。
        let lock = key_lock_for(&reference.service, &reference.account);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let secrets = self.secrets_for(&reference.service);
        let result = secrets.delete(&reference.account).map_err(secrets_error);
        log::info!(
            "[credential_store] delete returned service={} account={} ok={} elapsed_ms={}",
            reference.service,
            reference.account,
            result.is_ok(),
            started_at.elapsed().as_millis()
        );
        // After a successful delete, remove the cache entry and the
        // per-key lock registration outright (still inside the same
        // critical section): the None placeholder in the value cache and
        // KEY_LOCKS entries would otherwise accumulate forever under
        // dynamic keys (e.g. remote-knowledge's per-join request_id) with
        // no query value after deletion — "known absent" is expressible by
        // a missing entry. The lock registration is removed only when no
        // in-flight handle remains (map holds 1 + this function's local
        // 1 = 2): if a get/set still held the old handle, deregistering
        // would let later operations create a second lock and lose mutual
        // exclusion with the in-flight operation (cache and backend
        // effects could reorder); a leftover registration converges on the
        // next delete.
        if result.is_ok() {
            // Poison recovery is load-bearing here: a silent skip would leave
            // the DELETED credential's cached value in place, and every later
            // `get` would serve it from the cache until restart even though
            // the backend no longer has it.
            let mut cache = value_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.remove(&(reference.service.clone(), reference.account.clone()));
            drop(cache);
            let mut locks = key_locks()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if Arc::strong_count(&lock) == 2 {
                locks.remove(&(reference.service.clone(), reference.account.clone()));
            }
        }
        result
    }

    fn os_keyring_unreachable(&self, reference: &CredentialReference) -> bool {
        let unreachable = self
            .fallback_services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&reference.service);
        if unreachable {
            log::info!(
                "[credential_store] os keyring unreachable for service={} (file fallback active)",
                reference.service
            );
        }
        unreachable
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub struct MemoryCredentialStore {
    values: Arc<Mutex<HashMap<(String, String), String>>>,
    fail: Arc<Mutex<Option<String>>>,
}

#[cfg(test)]
impl MemoryCredentialStore {
    pub fn fail_with(&self, message: impl Into<String>) {
        *self.fail.lock().expect("memory credential fail lock") = Some(message.into());
    }

    fn maybe_fail(&self) -> Result<(), CredentialError> {
        if let Some(message) = self
            .fail
            .lock()
            .expect("memory credential fail lock")
            .clone()
        {
            return Err(CredentialError::new(message));
        }
        Ok(())
    }
}

#[cfg(test)]
impl CredentialStore for MemoryCredentialStore {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        self.maybe_fail()?;
        Ok(self
            .values
            .lock()
            .expect("memory credential values lock")
            .get(&(reference.service.clone(), reference.account.clone()))
            .cloned())
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        self.maybe_fail()?;
        self.values
            .lock()
            .expect("memory credential values lock")
            .insert(
                (reference.service.clone(), reference.account.clone()),
                value.to_string(),
            );
        Ok(())
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        self.maybe_fail()?;
        self.values
            .lock()
            .expect("memory credential values lock")
            .remove(&(reference.service.clone(), reference.account.clone()));
        Ok(())
    }
}

pub fn redact_secret(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut offset = 0;
    let mut redact_next = false;
    while offset < input.len() {
        let whitespace = input[offset..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        let end = input[offset..]
            .char_indices()
            .find_map(|(index, character)| {
                (index > 0 && character.is_whitespace() != whitespace).then_some(offset + index)
            })
            .unwrap_or(input.len());
        let part = &input[offset..end];
        if whitespace {
            output.push_str(part);
        } else if redact_next || is_secret_like(part) {
            output.push_str("[REDACTED]");
            redact_next = false;
        } else {
            output.push_str(part);
            redact_next = part
                .trim_matches(|character: char| matches!(character, '"' | '\'' | ',' | ';' | ':'))
                .eq_ignore_ascii_case("bearer");
        }
        offset = end;
    }
    output
}

/// AWS key shapes (`AKIA`/`ASIA` + 16 uppercase alphanumerics, 20 chars):
/// the prefix matches case-insensitively, the 16-byte body is uppercase or
/// digits, and any remainder is non-alphanumeric. The tail clause is what an
/// exact-length gate could not say: a key at the end of a clause
/// (`…credentials: AKIA…EXAMPLE.`) keeps its trailing punctuation and must
/// still match, while a longer alphanumeric word (`akia-notes.txt` minus the
/// dash, a brand) must not.
fn aws_key_shape(trimmed: &str, prefix: &str) -> bool {
    if trimmed.len() < 20 {
        return false;
    }
    let Some(body) = trimmed.get(4..20) else {
        return false;
    };
    trimmed
        .get(..4)
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        && body
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && trimmed
            .get(20..)
            .is_some_and(|tail| tail.chars().all(|c| !c.is_ascii_alphanumeric()))
}

fn has_prefixed_token_shape(
    trimmed: &str,
    prefix: &str,
    min_len: usize,
    allow_separators: bool,
) -> bool {
    if trimmed.len() < min_len {
        return false;
    }
    let Some(head) = trimmed.get(..prefix.len()) else {
        return false;
    };
    if !head.eq_ignore_ascii_case(prefix) {
        return false;
    }
    let Some(body) = trimmed.get(prefix.len()..) else {
        return false;
    };
    body.chars()
        .all(|c| c.is_ascii_alphanumeric() || (allow_separators && matches!(c, '-' | '_')))
}

/// PyPI API tokens are long base64url strings (`pypi-...`); requiring a
/// digit/uppercase/separator (or a long lower-case body) keeps ordinary
/// lowercase package specs such as `pypi-attestations` visible.
fn is_pypi_token_shape(trimmed: &str) -> bool {
    if trimmed.len() < 12 {
        return false;
    }
    let Some(head) = trimmed.get(..5) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("pypi-") {
        return false;
    }
    let Some(body) = trimmed.get(5..) else {
        return false;
    };
    body.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && (body
            .chars()
            .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase() || matches!(c, '-' | '_'))
            || body.len() >= 16)
}

/// npm legacy tokens are `npm_` + an alphanumeric body; requiring a digit or a
/// long body keeps env-var names (`npm_config_registry`) and ordinary words
/// such as `npm_install` visible.
fn is_npm_token_shape(trimmed: &str) -> bool {
    if trimmed.len() < 8 {
        return false;
    }
    let Some(head) = trimmed.get(..4) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("npm_") {
        return false;
    }
    let Some(body) = trimmed.get(4..) else {
        return false;
    };
    body.chars().all(|c| c.is_ascii_alphanumeric())
        && (body.chars().any(|c| c.is_ascii_digit()) || body.len() >= 16)
}

/// Google API keys start `AIza`; the length floor and body charset avoid
/// redacting ordinary words that merely begin with those letters.
fn is_google_api_key_shape(trimmed: &str) -> bool {
    trimmed.len() >= 12
        && trimmed.starts_with("AIza")
        && trimmed.get(4..).is_some_and(|body| {
            body.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        })
}

/// A bare JWT: three base64url segments with a `eyJ` header and enough length
/// per segment to avoid matching package/wheel names that happen to start
/// `eyJ`. Trailing sentence punctuation is not part of the shape.
fn is_jwt_shape(value: &str) -> bool {
    let trimmed = value.trim_end_matches('.');
    if trimmed.len() < 24 || !trimmed.starts_with("eyJ") {
        return false;
    }
    let mut segments = trimmed.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return false;
    };
    header.len() >= 8
        && payload.len() >= 8
        && signature.len() >= 8
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_known_secret_shape(value: &str) -> bool {
    let trimmed = value.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == ';');
    if trimmed.len() < 8 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("ak-")
        || lower.starts_with("bce-v3/")
        || lower.starts_with("tvly-")
        || lower.starts_with("mgp")
        // Token shapes with fixed, low-false-positive prefixes (GitHub
        // PATs/app tokens, GitLab PATs, AWS access keys, Slack tokens,
        // HuggingFace/npm/PyPI/Google API keys, bare JWTs). Prefix families
        // are shape/length gated so ordinary package specs, wheel names and
        // traceback paths survive.
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("ghs_")
        || lower.starts_with("ghu_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("glpat-")
        // AWS access keys are AKIA + 16 uppercase alphanumerics (20 chars):
        // the shape gate keeps the family without redacting every
        // whitespace-delimited word that merely begins with "akia"
        // (`akia-notes.txt`, the bird, a brand). The shape is checked on the
        // FIRST 20 bytes with any remainder confined to non-alphanumerics:
        // an exact-20 gate is defeated by trailing punctuation, and a key at
        // the end of a clause (`…credentials: AKIA…EXAMPLE.`) is the most
        // common leak rendering. `ASIA` (STS temporary credentials) shares
        // the shape.
        || ["akia", "asia"].iter().any(|prefix| aws_key_shape(trimmed, prefix))
        || lower.starts_with("ghr_")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || lower.starts_with("xoxa-")
        || lower.starts_with("xoxs-")
        || lower.starts_with("xoxe-")
        // Slack refresh tokens rotate through this prefix too (round-38
        // review: the family claimed Slack shapes but skipped it).
        || lower.starts_with("xoxr-")
        || lower.starts_with("xapp-")
        || has_prefixed_token_shape(trimmed, "hf_", 8, false)
        || is_npm_token_shape(trimmed)
        || is_pypi_token_shape(trimmed)
        || is_google_api_key_shape(trimmed)
        || is_jwt_shape(trimmed)
}

/// The generic length+digit heuristic (a >=24-char word with both a digit and
/// a letter) is appropriate for short credential-bearing error fields, but far
/// too blunt for diagnostic logs: it redacts package specs
/// (`opencv-python-headless==4.10.0.84`), wheel filenames and traceback paths.
fn is_generic_secret_like(value: &str) -> bool {
    let trimmed = value.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == ';');
    trimmed.len() >= 24
        && trimmed.chars().any(|c| c.is_ascii_digit())
        && trimmed.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_secret_like(value: &str) -> bool {
    is_known_secret_shape(value) || is_generic_secret_like(value)
}

/// Redacts bare JWT tokens before the boundary tokenizer splits on `.` (a
/// JWT's own segment separator).
fn redact_jwt_shapes(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut search = 0;
    while let Some(relative) = input[search..].find("eyJ") {
        let start = search + relative;
        let boundary = start == 0
            || input[..start]
                .chars()
                .next_back()
                .is_some_and(|prev| !prev.is_ascii_alphanumeric() && !matches!(prev, '_' | '-'));
        if !boundary {
            search = start + 3;
            continue;
        }
        let end = input[start..]
            .char_indices()
            .find_map(|(index, ch)| {
                (!(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
                    .then_some(start + index)
            })
            .unwrap_or(input.len());
        let mut token_end = end;
        while token_end > start && input.as_bytes()[token_end - 1] == b'.' {
            token_end -= 1;
        }
        if is_jwt_shape(&input[start..token_end]) {
            output.push_str(&input[cursor..start]);
            output.push_str("[REDACTED]");
            cursor = token_end;
            search = token_end;
        } else {
            search = start + 3;
        }
    }
    output.push_str(&input[cursor..]);
    output
}

/// Like [`redact_secret`], but applies only fixed-prefix/shape and `Bearer`
/// token rules (never the generic length+digit heuristic), and tokenizes on
/// punctuation boundaries too so a secret glued after a delimiter — e.g.
/// `https://host/simple,ghp_...`, `foo=ghp_...`, `path:ghp_...`,
/// `Authorization:Bearer token` — is still caught. A bare JWT is recognized
/// before the `.` boundary split. Intended for diagnostic text (pip output)
/// where ordinary package names, wheel filenames and paths must stay legible;
/// use [`redact_secret`] for credential-bearing error fields that need the
/// broad fallback.
pub(crate) fn redact_secret_known_shapes(input: &str) -> String {
    fn is_boundary(ch: char) -> bool {
        ch.is_whitespace()
            || matches!(
                ch,
                ',' | ';'
                    | '\''
                    | '"'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | '='
                    | '/'
                    | ':'
                    | '?'
                    | '&'
                    | '|'
                    | '.'
            )
    }

    let jwt_redacted = redact_jwt_shapes(input);
    let mut output = String::with_capacity(jwt_redacted.len());
    let mut word_start: Option<usize> = None;
    let mut redact_next = false;
    let flush = |word: &str, output: &mut String, redact_next: &mut bool| {
        if word.eq_ignore_ascii_case("redacted") && *redact_next {
            // Preserve an existing `[REDACTED]` marker after `Bearer` so a
            // second pass stays idempotent.
            output.push_str(word);
            *redact_next = false;
        } else if *redact_next || is_known_secret_shape(word) {
            output.push_str("[REDACTED]");
            *redact_next = false;
        } else {
            output.push_str(word);
            *redact_next = word
                .trim_matches(|character: char| matches!(character, '"' | '\'' | ',' | ';' | ':'))
                .eq_ignore_ascii_case("bearer");
        }
    };
    for (index, ch) in jwt_redacted.char_indices() {
        if is_boundary(ch) {
            if let Some(start) = word_start.take() {
                flush(&jwt_redacted[start..index], &mut output, &mut redact_next);
            }
            output.push(ch);
        } else if word_start.is_none() {
            word_start = Some(index);
        }
    }
    if let Some(start) = word_start {
        flush(&jwt_redacted[start..], &mut output, &mut redact_next);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内存 `KeyringStore` 兼 spy:记录 `get` 调用次数,用于断言"命中缓存后不再触底层"。
    /// 仅用于测试;不触碰真实 Keychain。
    struct FakeKeyringStore {
        values: Mutex<HashMap<String, String>>,
        get_count: AtomicU64,
    }

    impl FakeKeyringStore {
        fn new() -> Self {
            Self {
                values: Mutex::new(HashMap::new()),
                get_count: AtomicU64::new(0),
            }
        }

        fn get_count(&self) -> u64 {
            self.get_count.load(Ordering::Relaxed)
        }

        fn seed(&self, key: &str, value: &str) {
            self.values
                .lock()
                .expect("fake store values lock")
                .insert(key.to_string(), value.to_string());
        }
    }

    impl codewhale_secrets::KeyringStore for FakeKeyringStore {
        fn get(&self, key: &str) -> Result<Option<String>, SecretsError> {
            self.get_count.fetch_add(1, Ordering::Relaxed);
            Ok(self
                .values
                .lock()
                .expect("fake store values lock")
                .get(key)
                .cloned())
        }

        fn set(&self, key: &str, value: &str) -> Result<(), SecretsError> {
            self.values
                .lock()
                .expect("fake store values lock")
                .insert(key.to_string(), value.to_string());
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<(), SecretsError> {
            self.values
                .lock()
                .expect("fake store values lock")
                .remove(key);
            Ok(())
        }

        fn backend_name(&self) -> &'static str {
            "in-memory (test)"
        }
    }

    /// 把一个 fake `Secrets` 注入 store 的 service 缓存,使 `secrets_for` 命中它而不
    /// 触碰真实 Keychain。借此可断言"缓存命中后不再访问底层后端"。
    fn inject_fake_secrets(store: &SystemCredentialStore, service: &str, fake: Arc<Secrets>) {
        store
            .cache
            .lock()
            .expect("credential store cache lock")
            .insert(service.to_string(), fake);
    }

    /// 核心契约:首次 `get` 访问底层后端并缓存结果;第二次 `get` 命中缓存,
    /// **不再触碰底层后端**(这正是缓解反复弹窗的关键)。
    #[test]
    fn system_store_second_get_hits_cache_without_touching_backend() {
        let backend = Arc::new(FakeKeyringStore::new());
        backend.seed("model:cache-hit-probe", "sk-cached-1234567890");
        let store = SystemCredentialStore::new();
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = CredentialReference::for_model("cache-hit-probe");
        // 首次:未命中缓存,触达底层后端。
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-cached-1234567890")
        );
        assert_eq!(backend.get_count(), 1, "首次 get 应访问后端一次");
        // 第二次:命中进程级缓存,不再访问后端。
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-cached-1234567890")
        );
        assert_eq!(
            backend.get_count(),
            1,
            "第二次 get 命中缓存,后端访问次数不应增加"
        );
    }

    /// `set` 成功后同步更新缓存,使得后续 `get` 命中缓存而不再访问后端。
    #[test]
    fn system_store_set_updates_cache_so_subsequent_get_skips_backend() {
        let backend = Arc::new(FakeKeyringStore::new());
        let store = SystemCredentialStore::new();
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = CredentialReference::for_model("set-sync-probe");
        store.set(&reference, "sk-new-9999999999").unwrap();
        assert_eq!(backend.get_count(), 0, "set 不应触发后端 get");
        // set 已更新缓存,后续 get 命中缓存,不触后端。
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-new-9999999999")
        );
        assert_eq!(backend.get_count(), 0, "set 后 get 应命中缓存,不访问后端");
    }

    /// After a successful `delete`, the cache entry and the per-key lock
    /// registration are both removed (dynamic keys such as
    /// remote-knowledge's request_id leave no residue); a later `get` takes
    /// the cache-miss path → the backend confirms "absent" and still
    /// returns None.
    #[test]
    fn system_store_delete_removes_cache_and_lock_entries() {
        let backend = Arc::new(FakeKeyringStore::new());
        backend.seed("model:delete-probe", "sk-will-be-deleted-12345");
        let store = SystemCredentialStore::new();
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = CredentialReference::for_model("delete-probe");
        // 先填充缓存(首次 get 触达后端)。
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-will-be-deleted-12345")
        );
        let count_before_delete = backend.get_count();
        // After the delete the cache entry is removed rather than left as a None placeholder.
        store.delete(&reference).unwrap();
        // Poison-tolerant reads: a sibling test in this binary poisons the
        // globals to simulate a panicking guard holder, and these assertions
        // must hold on the recovered map regardless of execution order.
        assert!(
            !value_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(&(reference.service.clone(), reference.account.clone())),
            "after delete the cache entry must be removed, not kept as a None placeholder"
        );
        assert!(
            !key_locks()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(&(reference.service.clone(), reference.account.clone())),
            "after delete the per-key lock registration must be removed"
        );
        // A later get re-touches the backend (the entry is gone) and confirms absence.
        assert_eq!(store.get(&reference).unwrap(), None);
        assert_eq!(
            backend.get_count(),
            count_before_delete + 1,
            "after delete the cache entry is gone and get re-touches the backend to confirm absence"
        );
        // A second delete still succeeds (idempotent; the backend no longer has the entry).
        store.delete(&reference).unwrap();
    }

    /// A poisoned `VALUE_CACHE`/`KEY_LOCKS` guard holder (e.g. a panicking
    /// custom log impl under the lock) must not silently disable the cache:
    /// every site follows the module's poisoned-lock recovery convention, so
    /// a poisoned cache keeps working (get/set/delete + `delete`'s
    /// `cache.remove`). Before the fix the six `if let Ok(...)` sites skipped
    /// silently — worst case, `delete` left the cached value in place and
    /// every later `get` served a DELETED credential until restart.
    #[test]
    fn poisoned_value_cache_lock_recovers_and_delete_still_removes_entry() {
        let backend = Arc::new(FakeKeyringStore::new());
        backend.seed("model:poison-cache-probe", "sk-poison-1234567890");
        let store = SystemCredentialStore::new();
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        // Simulate a panic unwinding through the value-cache lock: the guard
        // drops during unwind, which poisons the mutex (same recipe as the
        // EnvVarGuard unwind test in platform::paths).
        let cache = value_cache();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            panic!("simulate a panic while the value cache lock is held");
        }));
        assert!(panicked.is_err(), "the simulation must actually panic");
        assert!(
            cache.is_poisoned(),
            "the unwound guard must poison the cache"
        );

        let reference = CredentialReference::for_model("poison-cache-probe");
        // With recovery, the first get misses the cache (nothing cached yet),
        // reads the backend, and writes the value back through the poisoned
        // lock; pre-fix the insert was skipped silently.
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-poison-1234567890")
        );
        assert_eq!(backend.get_count(), 1);
        // The recovered cache now serves the value without touching the
        // backend again — the prompt-avoidance cache survives the poison.
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-poison-1234567890")
        );
        assert_eq!(
            backend.get_count(),
            1,
            "second get must hit the recovered cache, not the backend"
        );

        // delete must still remove the cache entry under the poisoned lock:
        // the next get misses the cache and reaches the backend (pre-fix it
        // served the cached value forever, without ever touching the
        // backend again). The fake backend's delete removes the value, so
        // the confirming get observes absence — what matters is that it
        // RE-TOUCHES the backend instead of serving the stale cache entry.
        store.delete(&reference).unwrap();
        assert_eq!(store.get(&reference).unwrap(), None);
        assert_eq!(
            backend.get_count(),
            2,
            "post-delete get must miss the cache and touch the backend"
        );

        // Leave no residue for sibling tests (the mutex itself stays poisoned
        // for the rest of the process — reads recover via into_inner).
        value_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(reference.service.clone(), reference.account.clone()));
        key_locks()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(reference.service.clone(), reference.account.clone()));
    }

    /// 缓存按 `(service, account)` 隔离:一个凭据的缓存不影响另一凭据的后端访问。
    #[test]
    fn system_store_cache_isolates_services() {
        let model_backend = Arc::new(FakeKeyringStore::new());
        model_backend.seed("model:isolate-probe", "sk-model-isolated-123");
        let search_backend = Arc::new(FakeKeyringStore::new());
        search_backend.seed("search:isolate-probe", "mk-search-isolated-123");

        let store = SystemCredentialStore::new();
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(model_backend.clone())),
        );
        inject_fake_secrets(
            &store,
            SEARCH_API_KEY_SERVICE,
            Arc::new(Secrets::new(search_backend.clone())),
        );

        let model_ref = CredentialReference::for_model("isolate-probe");
        let search_ref = CredentialReference::for_search_provider("isolate-probe");

        // 各自首次 get 触达各自后端。
        assert_eq!(
            store.get(&model_ref).unwrap().as_deref(),
            Some("sk-model-isolated-123")
        );
        assert_eq!(
            store.get(&search_ref).unwrap().as_deref(),
            Some("mk-search-isolated-123")
        );
        assert_eq!(model_backend.get_count(), 1);
        assert_eq!(search_backend.get_count(), 1);

        // 再次 get 均命中各自缓存,两个后端访问次数都不增加。
        store.get(&model_ref).unwrap();
        store.get(&search_ref).unwrap();
        assert_eq!(model_backend.get_count(), 1, "model 后端不应被重复访问");
        assert_eq!(search_backend.get_count(), 1, "search 后端不应被重复访问");
    }

    /// 并发契约:多个线程同时对同一凭据 `get`(缓存未命中),只应访问后端**一次**。
    /// per-key 锁串行化 + 持锁后 double-check 保证后续线程命中缓存,不再触碰后端(不再弹窗)。
    /// 此为缓解反复弹窗的核心契约;移除 per-key 锁或 double-check 均会使 `get_count` > 1。
    #[test]
    fn system_store_concurrent_gets_access_backend_once() {
        let backend = Arc::new(FakeKeyringStore::new());
        backend.seed("model:concurrent-get-probe", "sk-concurrent-1234567890");
        let store = Arc::new(SystemCredentialStore::new());
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = Arc::new(CredentialReference::for_model("concurrent-get-probe"));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let store = store.clone();
                let reference = reference.clone();
                thread::spawn(move || {
                    store
                        .get(&reference)
                        .unwrap()
                        .as_deref()
                        .map(str::to_string)
                })
            })
            .collect();
        for handle in handles {
            assert_eq!(
                handle.join().unwrap().as_deref(),
                Some("sk-concurrent-1234567890"),
                "所有并发 get 应返回同一正确值"
            );
        }
        assert_eq!(
            backend.get_count(),
            1,
            "16 个并发 get 应只访问后端一次(per-key 锁 + double-check)"
        );
    }

    /// 并发契约:多个线程并发 `set` 同一凭据后,缓存值须与后端最终值一致。
    /// per-key 锁串行化"后端写入 + 缓存回写",消除 lost-update 导致的缓存陈旧。
    #[test]
    fn system_store_concurrent_sets_keep_cache_consistent_with_backend() {
        let backend = Arc::new(FakeKeyringStore::new());
        let store = Arc::new(SystemCredentialStore::new());
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = Arc::new(CredentialReference::for_model("concurrent-set-probe"));
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = store.clone();
                let reference = reference.clone();
                thread::spawn(move || {
                    store
                        .set(&reference, &format!("sk-value-{i}-1234567890"))
                        .unwrap()
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        // 并发写结束后,缓存值(get 命中缓存)须与后端最终值一致。
        let backend_value = backend
            .values
            .lock()
            .expect("fake store values lock")
            .get("model:concurrent-set-probe")
            .cloned();
        let cache_value = store.get(&reference).unwrap();
        assert_eq!(
            cache_value, backend_value,
            "并发 set 后缓存值须与后端最终值一致"
        );
    }

    /// 并发契约:`set` 与 `delete` 并发后,缓存的存在性须与后端一致。
    /// per-key 锁串行化两种操作,避免"后端已删除但缓存仍有旧值"的不一致。
    #[test]
    fn system_store_concurrent_set_and_delete_keep_cache_consistent() {
        let backend = Arc::new(FakeKeyringStore::new());
        backend.seed("model:concurrent-sd-probe", "sk-initial-1234567890");
        let store = Arc::new(SystemCredentialStore::new());
        inject_fake_secrets(
            &store,
            MODEL_API_KEY_SERVICE,
            Arc::new(Secrets::new(backend.clone())),
        );

        let reference = Arc::new(CredentialReference::for_model("concurrent-sd-probe"));
        // 预热缓存,使后续 set/delete 走"缓存已存在"路径。
        store.get(&reference).unwrap();

        let mut handles = Vec::new();
        for _ in 0..4 {
            let store = store.clone();
            let reference = reference.clone();
            handles.push(thread::spawn(move || {
                store.set(&reference, "sk-set-1234567890").unwrap()
            }));
        }
        for _ in 0..4 {
            let store = store.clone();
            let reference = reference.clone();
            handles.push(thread::spawn(move || store.delete(&reference).unwrap()));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let backend_has = backend
            .values
            .lock()
            .expect("fake store values lock")
            .contains_key("model:concurrent-sd-probe");
        let cache_has = store.get(&reference).unwrap().is_some();
        assert_eq!(
            cache_has, backend_has,
            "并发 set/delete 后缓存存在性须与后端一致"
        );
    }

    #[test]
    fn memory_store_roundtrip_and_delete() {
        let store = MemoryCredentialStore::default();
        let reference = CredentialReference::for_model("m1");
        assert_eq!(store.get(&reference).unwrap(), None);
        store.set(&reference, "sk-test-secret").unwrap();
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-test-secret")
        );
        store.delete(&reference).unwrap();
        assert_eq!(store.get(&reference).unwrap(), None);
    }

    #[test]
    fn credential_error_redacts_secret_like_content() {
        let err = CredentialError::new("write failed for sk-test-secret-1234567890");
        assert!(!err.user_message().contains("sk-test-secret"));
        assert!(err.user_message().contains("[REDACTED]"));
    }

    #[test]
    fn fixed_prefix_token_shapes_are_redacted() {
        // The fixed low-false-positive prefixes (GitHub/GitLab/AWS/Slack
        // token shapes): a bare leaked token in an error chain is caught
        // regardless of its length, unlike the length-plus-alnum heuristic.
        // Bare tokens: the redactor tokenizes on whitespace, so a glued
        // `token=…` prefix would take the length heuristic instead of the
        // fixed-prefix rule this test owns. Tails are short on purpose —
        // the rule is prefix-only (the <8-char floor is the only length
        // gate) — and realistic full-length shapes would trip the secret
        // scanner on synthetic values.
        for token in [
            "ghp_shortexample",
            "gho_shortexample",
            "ghs_shortexample",
            "ghu_shortexample",
            "ghr_shortexample",
            "github_pat_shortexample",
            "glpat-shortexample",
            // The canonical AWS docs example key: the akia family is
            // shape-gated (AKIA + 16 uppercase alphanumerics), so the
            // fixture must carry the real 20-char shape.
            "AKIAIOSFODNN7EXAMPLE",
            // STS temporary credentials share the 20-char shape.
            "ASIAIOSFODNN7EXAMPLE",
            "xoxb-shortexample",
            "xoxp-shortexample",
            "xoxa-shortexample",
            "xoxs-shortexample",
            "xoxe-shortexample",
            "xoxr-shortexample",
            "xapp-shortexample",
        ] {
            let redacted = super::redact_secret(token);
            assert_ne!(
                redacted, token,
                "fixed-prefix token must be redacted: {redacted}"
            );
            assert!(redacted.contains("[REDACTED]"), "{redacted}");
        }
        // Ordinary words must not trip the fixed prefixes.
        assert_eq!(
            super::redact_secret("ghp is an abbreviation"),
            "ghp is an abbreviation"
        );
        // The akia shape gate: a word that merely begins with "akia" (a
        // filename, a brand, the bird) stays visible — over-redacting every
        // akia-prefixed word made GUI error strings unusable.
        for benign in ["akia-notes.txt", "akiapolaau", "AkiaCorp-v2"] {
            assert_eq!(
                super::redact_secret(benign),
                benign,
                "an akia-shaped non-key must stay visible: {benign}"
            );
        }
        // The shape gate checks the first 20 bytes and lets trailing
        // punctuation through: keys at the end of a clause are the most
        // common leak rendering, and an exact-length gate missed them.
        for leaked in [
            "AKIAIOSFODNN7EXAMPLE.",
            "AKIAIOSFODNN7EXAMPLE:",
            "invalid credentials: AKIAIOSFODNN7EXAMPLE: signature mismatch",
            "ASIAIOSFODNN7EXAMPLE.",
        ] {
            let redacted = super::redact_secret(leaked);
            assert_ne!(
                redacted, leaked,
                "a punctuation-trailed AWS key must be redacted: {redacted}"
            );
        }
        // A longer alphanumeric word is not a key even with the prefix
        // (22 chars, so the >=24 generic heuristic cannot catch it either —
        // the shape gate itself must reject the alphanumeric tail).
        assert_eq!(
            super::redact_secret("akiaIOSFODNN7EXAMPLExy"),
            "akiaIOSFODNN7EXAMPLExy",
            "an alphanumeric tail past the 20-char shape is not a key"
        );
    }

    #[test]
    fn known_shape_redactor_scans_subtokens_after_separators() {
        let ghp = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let hf = "hf_abcdefghijklmnopqrstuvwxyz0123456789";
        let google = "AIzaSyA1234567890abcdefghijklmnopqrstuv";
        let pypi = "pypi-AgEIcHlwaS5vcmc1234567890abcdef";
        let npm = "npm_abcdefghijklmnopqrstuvwxyz0123456789";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let cases = [
            (format!("foo={ghp}"), ghp),
            (format!("path:{ghp}"), ghp),
            (format!("Authorization:Bearer {ghp}"), ghp),
            (
                "Authorization:Bearer tokenvalue123".to_string(),
                "tokenvalue123",
            ),
            (format!("a/{ghp}"), ghp),
            (format!("x?{ghp}"), ghp),
            (format!("a&{ghp}"), ghp),
            (format!("a|{ghp}"), ghp),
            (format!("a.{ghp}"), ghp),
            (format!("foo={hf}"), hf),
            (format!("foo={google}"), google),
            (format!("foo={pypi}"), pypi),
            (format!("foo={npm}"), npm),
            ("foo=hf_abc12345".to_string(), "hf_abc12345"),
            ("foo=AIzaSyDummy12345".to_string(), "AIzaSyDummy12345"),
            ("foo=pypi-secret123".to_string(), "pypi-secret123"),
            ("foo=npm_abc12345".to_string(), "npm_abc12345"),
            (format!("foo={jwt}"), jwt),
            (format!("path:{jwt}."), jwt),
        ];
        for (case_index, (input, forbidden)) in cases.into_iter().enumerate() {
            let redacted = super::redact_secret_known_shapes(&input);
            assert!(
                !redacted.contains(forbidden),
                "known-shape redactor leaked a fixture value in case {case_index}"
            );
            assert!(
                redacted.contains("[REDACTED]"),
                "case {case_index} must emit the redaction marker"
            );
            assert_eq!(
                super::redact_secret_known_shapes(&redacted),
                redacted,
                "known-shape redaction must be idempotent in case {case_index}"
            );
        }
    }

    #[test]
    fn known_shape_redactor_preserves_ordinary_diagnostics() {
        for (case_index, benign) in [
            "ERROR: No matching distribution found for opencv-python-headless==4.10.0.84",
            "Could not find a version that satisfies the requirement sentence-transformers==3.0.1",
            "Using cached torch-2.5.1-cp312-cp312-manylinux_2_17_aarch64.whl",
            "File \"/home/alice/.venv/lib/python3.12/site-packages/pip/_internal/resolution/resolvelib/resolver.py\", line 123, in resolve",
            "pypi-attestations==1.0.0",
            "npm_config_registry=https://registry.npmjs.org",
            "hf_hub_offline=1",
            "https://files.pythonhosted.org/packages/ab/cd/demo-1.0-py3-none-any.whl",
            "eyJexample-1.0.0-py3-none-any.whl",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                super::redact_secret_known_shapes(benign),
                benign,
                "ordinary diagnostic content must survive in case {case_index}"
            );
        }
    }

    #[test]
    fn mcp_reference_uses_separate_service() {
        let reference = CredentialReference::for_mcp_secret("iwencai", "env", "IWENCAI_API_KEY");
        assert_eq!(reference.service, "pinvou3-mcp-secret");
        assert_eq!(reference.account, "mcp:iwencai:env:IWENCAI_API_KEY");
        assert_eq!(reference.version, 1);
    }

    /// Round-39 review (M3): `secrets_for` must honor an explicit
    /// `CODEWHALE_SECRET_BACKEND=file` selection instead of silently probing
    /// the OS keyring — the knob the facade documents and the CLI contract
    /// suites set to sandbox credential reads. Discriminated via the backend
    /// label, so the test never touches the real keychain.
    #[test]
    fn secrets_for_honors_explicit_file_backend_selection() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "CODEWHALE_SECRET_BACKEND",
            "DEEPSEEK_SECRET_BACKEND",
            "CODEWHALE_HOME",
        ]);
        let home = std::env::temp_dir().join(format!(
            "pinvou3-secret-selection-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // SAFETY: locked_env holds platform::paths::tests::ENV_LOCK; env
        // writes are serialized in-process.
        unsafe {
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
            std::env::set_var("CODEWHALE_HOME", &home);
        }

        let store = SystemCredentialStore::new();
        let secrets = store.secrets_for("pinvou3-file-selection-probe");
        assert!(
            secrets.store.backend_name().contains("file-based"),
            "an explicit file selection must select the file backend, got: {}",
            secrets.store.backend_name()
        );

        // The legacy alias selects the file backend too.
        // SAFETY: locked_env holds platform::paths::tests::ENV_LOCK.
        unsafe {
            std::env::remove_var("CODEWHALE_SECRET_BACKEND");
            std::env::set_var("DEEPSEEK_SECRET_BACKEND", "local");
        }
        let store = SystemCredentialStore::new();
        let secrets = store.secrets_for("pinvou3-file-selection-probe-legacy");
        assert!(
            secrets.store.backend_name().contains("file-based"),
            "the legacy alias must select the file backend too, got: {}",
            secrets.store.backend_name()
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The transactional capture must read AUTHORITATIVE backend state, not
    /// the process-local VALUE_CACHE (review P2): the GUI and CLI are
    /// separate processes sharing the persisted credential reference and
    /// the same backend. Sequence: this process warms the cache with A,
    /// an external writer commits B straight into the shared backend (its
    /// own process cache, our shared file), and only then does this
    /// process's replacement capture run — `get` still answers stale A
    /// while `get_authoritative` reads B. Verified absence: an external
    /// delete must read back as None (not the cached stale Some) so the
    /// fail-closed capture treats the reference as genuinely absent.
    #[test]
    fn authoritative_capture_reads_the_backend_not_the_process_cache() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "CODEWHALE_SECRET_BACKEND",
            "CODEWHALE_HOME",
        ]);
        let home = std::env::temp_dir().join(format!(
            "pinvou3-authoritative-capture-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // SAFETY: locked_env holds platform::paths::tests::ENV_LOCK; env
        // writes are serialized in-process.
        unsafe {
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
            std::env::set_var("CODEWHALE_HOME", &home);
        }

        let reference = CredentialReference::for_model("authoritative-capture");
        let store = SystemCredentialStore::new();
        // Warm the process cache with A (set writes the backend AND the cache).
        store.set(&reference, "A").expect("warm set succeeds");

        // The external writer commits B straight into the shared backend,
        // bypassing THIS process's VALUE_CACHE entirely (separate process).
        let external = codewhale_secrets::Secrets::file_backed();
        external
            .set(&reference.account, "B")
            .expect("external write succeeds");

        // The plain get answers from the process cache (stale A).
        assert_eq!(
            store.get(&reference).expect("cached get succeeds"),
            Some("A".to_string()),
            "the warmed cache must serve the stale locally observed value"
        );
        // The transactional capture reads the authoritative committed value.
        assert_eq!(
            store
                .get_authoritative(&reference)
                .expect("authoritative get succeeds"),
            Some("B".to_string()),
            "the capture must read the last committed value, not the process cache"
        );

        // Verified absence: the authoritative read above wrote B back into
        // the cache, so the external delete makes THAT value stale — the
        // plain get still answers B while the authoritative read reports
        // the verified absence.
        external
            .delete(&reference.account)
            .expect("external delete succeeds");
        assert_eq!(
            store.get(&reference).expect("cached get succeeds"),
            Some("B".to_string()),
            "the refreshed cache serves the pre-delete value"
        );
        assert_eq!(
            store
                .get_authoritative(&reference)
                .expect("authoritative get succeeds"),
            None,
            "verified absence must read as None, not the cached stale Some"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ambiguous_fallback_miss_preserves_the_cached_secret() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "CODEWHALE_SECRET_BACKEND",
            "CODEWHALE_HOME",
        ]);
        let home = std::env::temp_dir().join(format!(
            "pinvou3-fallback-cache-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // SAFETY: locked_env holds platform::paths::tests::ENV_LOCK.
        unsafe {
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
            std::env::set_var("CODEWHALE_HOME", &home);
        }
        let reference = CredentialReference::for_model("fallback-cache");
        let store = SystemCredentialStore::new();
        store.set(&reference, "working").expect("warm set succeeds");
        codewhale_secrets::Secrets::file_backed()
            .delete(&reference.account)
            .expect("external delete succeeds");
        store
            .fallback_services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(reference.service.clone(), ());

        assert_eq!(
            store
                .get_authoritative(&reference)
                .expect("fallback read succeeds"),
            None,
            "the fallback cannot see the OS-keyring secret"
        );
        assert_eq!(
            store.get(&reference).expect("cached get succeeds"),
            Some("working".to_string()),
            "an ambiguous miss must not discard the usable cached secret"
        );

        store
            .fallback_services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&reference.service);
        assert_eq!(
            store
                .get_authoritative(&reference)
                .expect("authoritative read succeeds"),
            None
        );
        assert_eq!(
            store.get(&reference).expect("cached get succeeds"),
            None,
            "a verified absence still clears the cache"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ima_reference_uses_separate_service() {
        let reference = CredentialReference::for_ima_secret("api_key");
        assert_eq!(reference.service, "pinvou3-ima-secret");
        assert_eq!(reference.account, "ima:api_key");
        assert_eq!(reference.version, 1);
    }

    #[test]
    fn search_reference_uses_separate_service() {
        let reference = CredentialReference::for_search_provider("metaso");
        assert_eq!(reference.service, "pinvou3-search-api-key");
        assert_eq!(reference.account, "search:metaso");
        assert_eq!(reference.version, 1);
    }

    #[test]
    fn credential_error_redacts_mcp_bearer_tokens() {
        let err =
            CredentialError::new("request failed Authorization Bearer qcc-secret-token-1234567890");
        let message = err.user_message();
        assert!(!message.contains("qcc-secret-token"));
        assert!(message.contains("[REDACTED]"));
    }

    #[test]
    fn redaction_preserves_user_visible_whitespace() {
        assert_eq!(
            redact_secret("visible\n  Bearer short-token\nnext"),
            "visible\n  Bearer [REDACTED]\nnext"
        );
    }

    #[test]
    fn failing_memory_store_returns_redacted_errors() {
        let store = MemoryCredentialStore::default();
        store.fail_with("cannot read sk-secret-value-123456789");
        let err = store
            .get(&CredentialReference::for_model("m1"))
            .expect_err("store should fail");
        assert!(!err.user_message().contains("sk-secret-value"));
    }
}

/// Test double that records every operation, so tests can assert whether a
/// store call happened at all (e.g. a last-model rejection must not reach the
/// keyring) and in which order relative to other effects.
#[cfg(test)]
pub struct RecordingCredentialStore {
    ops: std::sync::Mutex<Vec<String>>,
    fail_set: std::sync::Mutex<bool>,
    fail_delete: std::sync::Mutex<bool>,
    fail_get: std::sync::Mutex<bool>,
    keyring_unreachable: std::sync::Mutex<bool>,
    // Pre-existing keyring entries for `get` (label → value): lets a test
    // exercise the Replace arm's previous-secret capture without a real
    // keyring.
    seeded: std::sync::Mutex<Vec<(String, String)>>,
}

#[cfg(test)]
impl RecordingCredentialStore {
    pub fn new() -> Self {
        Self {
            ops: std::sync::Mutex::new(Vec::new()),
            fail_set: std::sync::Mutex::new(false),
            fail_delete: std::sync::Mutex::new(false),
            fail_get: std::sync::Mutex::new(false),
            keyring_unreachable: std::sync::Mutex::new(false),
            seeded: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub fn ops(&self) -> Vec<String> {
        self.ops.lock().expect("recording ops lock").clone()
    }

    /// Seeds an existing keyring entry so a later `get` observes it (the
    /// Replace arm's previous-secret capture lane).
    pub fn seed(&self, label: &str, value: &str) {
        self.seeded
            .lock()
            .expect("recording seed lock")
            .push((label.to_string(), value.to_string()));
    }

    /// Makes every `set` fail, so tests can force a mid-transaction failure
    /// after a delete has been deferred (a sibling provider whose keyring
    /// write fails the whole prefs save).
    pub fn fail_set(&self) {
        *self.fail_set.lock().expect("recording fail lock") = true;
    }

    /// Injects a `get` read failure (the Replace arm's previous-secret
    /// capture lane must refuse the replacement instead of treating the
    /// unreadable secret as absent).
    pub fn fail_get(&self) {
        *self.fail_get.lock().expect("recording fail lock") = true;
    }

    pub fn fail_delete(&self) {
        *self.fail_delete.lock().expect("recording fail lock") = true;
    }

    pub fn set_keyring_unreachable(&self) {
        *self
            .keyring_unreachable
            .lock()
            .expect("recording fail lock") = true;
    }

    fn label(reference: &CredentialReference) -> String {
        format!("{}:{}", reference.service, reference.account)
    }
}

#[cfg(test)]
impl CredentialStore for RecordingCredentialStore {
    /// Records the authoritative lane separately so caller pins can assert
    /// the transactional capture goes through it (the cache-bypass wiring).
    fn get_authoritative(
        &self,
        reference: &CredentialReference,
    ) -> Result<Option<String>, CredentialError> {
        self.ops
            .lock()
            .expect("recording ops lock")
            .push("get_authoritative".to_string());
        self.get(reference)
    }

    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        self.ops
            .lock()
            .expect("recording ops lock")
            .push("get".to_string());
        if *self.fail_get.lock().expect("recording fail lock") {
            return Err(CredentialError::new("injected get failure"));
        }
        let label = Self::label(reference);
        Ok(self
            .seeded
            .lock()
            .expect("recording seed lock")
            .iter()
            .find(|(seeded_label, _)| *seeded_label == label)
            .map(|(_, value)| value.clone()))
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        self.ops.lock().expect("recording ops lock").push(format!(
            "set:{}={}",
            Self::label(reference),
            value
        ));
        if *self.fail_set.lock().expect("recording fail lock") {
            return Err(CredentialError::new("injected set failure"));
        }
        Ok(())
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        self.ops
            .lock()
            .expect("recording ops lock")
            .push(format!("delete:{}", Self::label(reference)));
        if *self.fail_delete.lock().expect("recording fail lock") {
            return Err(CredentialError::new("injected delete failure"));
        }
        Ok(())
    }

    fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
        *self
            .keyring_unreachable
            .lock()
            .expect("recording fail lock")
    }
}
