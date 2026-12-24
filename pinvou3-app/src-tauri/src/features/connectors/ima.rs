//! Tencent ima OpenAPI connector and model-facing tool.
//!
//! Credentials stay in the local credential store. The model can only choose
//! from an exact API-path allowlist; it cannot supply a host, URL, headers, or
//! credentials.

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};

use deepseek_tui::tools::spec::{ToolCapability, ToolContext, ToolError, ToolResult, ToolSpec};

use crate::features::marketplace::skill_marketplace::SkillMarketplaceManager;
use crate::platform::credential_store::{
    CredentialReference, CredentialStore, SystemCredentialStore, redact_secret,
};
use crate::platform::prefs::{
    CredentialRestore, CredentialRestoreFailure, restore_credential_after_failed_commit,
};

const CLIENT_ID_SECRET: &str = "client_id";
const API_KEY_SECRET: &str = "api_key";
/// `pub`（经 `features::mod` 越界，见其 re-export 注释）：CLI 的 connectors
/// ima 通道与 plugins readiness 表直接引用，替代各自的手抄镜像。
pub const IMA_SKILL_ID: &str = "ima-skills";
const IMA_BASE_URL: &str = "https://ima.qq.com";
/// `pub`（经 `features::mod` 越界）：CLI 的 ima_connect 查询把它作为
/// `skill_version` 上报 —— 曾经是 CLI 侧的无对齐护栏手抄镜像（round-9 review
/// n2），与 IMA_SKILL_ID 同一批单一真相源。
pub const IMA_SKILL_VERSION: &str = "1.1.8";
/// 响应体安全上限：`read_json_response` 按 `bytes_stream` 流式累计，超过即
/// 中止读取，内存峰值始终 ≤ 本上限（1 → 16 MiB 把单次工具调用可返回的文档
/// 体量与缓冲上界一起抬高了 16 倍——get_doc_content 的长文档合法超过
/// 1 MiB，代价是有意的）。
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

const READ_API_PATHS: &[&str] = &[
    "openapi/check_skill_update",
    "openapi/note/v1/search_note",
    "openapi/note/v1/list_notebook",
    "openapi/note/v1/list_note",
    "openapi/note/v1/get_doc_content",
    "openapi/wiki/v1/search_knowledge_base",
    "openapi/wiki/v1/get_knowledge_base",
    "openapi/wiki/v1/get_knowledge_list",
    "openapi/wiki/v1/search_knowledge",
    "openapi/wiki/v1/get_addable_knowledge_base_list",
    "openapi/wiki/v1/get_media_info",
];

const WRITE_API_PATHS: &[&str] = &[
    "openapi/note/v1/import_doc",
    "openapi/note/v1/append_doc",
    "openapi/wiki/v1/import_urls",
    "openapi/wiki/v1/add_knowledge",
];

/// ima 连接状态（`pub` + 经 `features::mod` 越界：CLI 的 readiness 表消费
/// 同一计算结果，仅保留其降级包装）。
#[derive(Debug, Clone, Serialize)]
pub struct ImaConnectorStatus {
    pub connected: bool,
    pub credentials_present: bool,
    pub skill_installed: bool,
}

fn client_id_ref() -> CredentialReference {
    CredentialReference::for_ima_secret(CLIENT_ID_SECRET)
}

fn api_key_ref() -> CredentialReference {
    CredentialReference::for_ima_secret(API_KEY_SECRET)
}

fn credentials<S: CredentialStore>(store: &S) -> Result<Option<(String, String)>, String> {
    let client_id = store.get(&client_id_ref()).map_err(|e| e.user_message())?;
    let api_key = store.get(&api_key_ref()).map_err(|e| e.user_message())?;
    Ok(match (client_id, api_key) {
        (Some(client_id), Some(api_key))
            if !client_id.trim().is_empty() && !api_key.trim().is_empty() =>
        {
            Some((client_id, api_key))
        }
        _ => None,
    })
}

/// `pub`（经 `features::mod` 越界）：CLI 的 readiness 表复用本判定，替代其
/// `ima_readiness_parts` 手抄镜像（CLI 侧仅保留凭证读取失败时的降级包装）。
pub fn status_with_store<S: CredentialStore>(store: &S) -> Result<ImaConnectorStatus, String> {
    let credentials_present = credentials(store)?.is_some();
    let skill_installed = SkillMarketplaceManager::new()
        .list_skills()
        .into_iter()
        .any(|skill| skill.id == IMA_SKILL_ID && skill.installed);
    Ok(ImaConnectorStatus {
        connected: credentials_present && skill_installed,
        credentials_present,
        skill_installed,
    })
}

fn is_allowed_api_path(api_path: &str) -> bool {
    READ_API_PATHS.contains(&api_path) || WRITE_API_PATHS.contains(&api_path)
}

fn is_read_api_path(api_path: &str) -> bool {
    READ_API_PATHS.contains(&api_path)
}

async fn read_json_response(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("读取 IMA 响应失败: {e}"))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            // 上限数值从常量推导（r8 审）：常量再调整时错误文案不再说谎。
            return Err(format!(
                "IMA 响应超过 {} MiB 安全上限。",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(format!("IMA 请求失败，HTTP 状态码 {status}。"));
    }
    serde_json::from_slice(&bytes).map_err(|_| "IMA 响应不是合法 JSON，请稍后重试。".to_string())
}

async fn request_ima(
    client_id: &str,
    api_key: &str,
    api_path: &str,
    body: &Value,
) -> Result<Value, String> {
    if !is_allowed_api_path(api_path) {
        return Err("不支持的 IMA API 路径。".to_string());
    }
    if !body.is_object() {
        return Err("IMA 请求 body 必须是 JSON object。".to_string());
    }

    // Process-wide shared client: building a Client per call re-creates the
    // TLS config/connection pool, wasting all keep-alive/h2 reuse against
    // the same host (ima.qq.com). The timeout moves to per-request
    // (reqwest::RequestBuilder::timeout), keeping the same 30s.
    // Two OnceLock caveats:
    // 1. reqwest enables system-proxy detection by default; the proxy
    // config is snapshotted at first build and never re-read for the
    // process lifetime — changing the system proxy mid-session needs an
    // app restart to take effect.
    // 2. A build failure (TLS/system config unavailable) is cached
    // process-wide as Err with no per-call retry (retrying an identical
    // failure is pointless; Client::default() panics on the same failure
    // and is not a usable fallback). Request-level errors (connection
    // refused/timeout) are unaffected by the cache and still propagate
    // per call.
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .build()
                .map_err(|e| format!("创建 IMA 客户端失败: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let response = client
        .post(format!("{IMA_BASE_URL}/{api_path}"))
        .timeout(std::time::Duration::from_secs(30))
        .header("ima-openapi-clientid", client_id)
        .header("ima-openapi-apikey", api_key)
        .header(
            "ima-openapi-ctx",
            format!("skill_version={IMA_SKILL_VERSION}"),
        )
        .json(body)
        .send()
        .await
        .map_err(|e| format!("连接 IMA 失败，请检查网络或代理: {e}"))?;
    read_json_response(response).await
}

async fn validate_credentials(client_id: &str, api_key: &str) -> Result<(), String> {
    if client_id.trim().is_empty() || api_key.trim().is_empty() {
        return Err("请填写 IMA Client ID 和 API Key。".to_string());
    }

    let parsed = request_ima(
        client_id.trim(),
        api_key.trim(),
        "openapi/check_skill_update",
        &json!({ "version": IMA_SKILL_VERSION }),
    )
    .await?;
    let code = parsed
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| "IMA 校验响应缺少 code 字段，请稍后重试。".to_string())?;
    if code != 0 {
        let message = parsed
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("IMA OpenAPI 鉴权失败，请确认 Client ID / API Key。");
        return Err(redact_secret(message));
    }
    Ok(())
}

/// Model-facing IMA tool. It owns no credential or endpoint input surface.
pub struct ImaOpenApiTool;

impl ImaOpenApiTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ToolSpec for ImaOpenApiTool {
    fn name(&self) -> &str {
        "ima_openapi"
    }

    fn description(&self) -> &str {
        "调用腾讯 ima 官方 OpenAPI，操作用户已连接的 ima 笔记与知识库。\
         仅接受受控的 api_path 和 JSON body；凭据由 Pinvou 从本机系统凭据读取，\
         不要询问、传入或输出 Client ID、API Key、请求头。"
    }

    fn input_schema(&self) -> Value {
        let paths: Vec<&str> = READ_API_PATHS
            .iter()
            .chain(WRITE_API_PATHS.iter())
            .copied()
            .collect();
        json!({
            "type": "object",
            "properties": {
                "api_path": {
                    "type": "string",
                    "enum": paths,
                    "description": "要调用的 ima OpenAPI 路径"
                },
                "body": {
                    "type": "object",
                    "description": "发送给 ima OpenAPI 的 JSON 请求体"
                }
            },
            "required": ["api_path", "body"],
            "additionalProperties": false
        })
    }

    fn capabilities(&self) -> Vec<ToolCapability> {
        vec![ToolCapability::Network]
    }

    fn is_read_only_for(&self, input: &Value) -> bool {
        input
            .get("api_path")
            .and_then(Value::as_str)
            .is_some_and(is_read_api_path)
    }

    fn supports_parallel_for(&self, input: &Value) -> bool {
        self.is_read_only_for(input)
    }

    async fn execute(&self, input: Value, _context: &ToolContext) -> Result<ToolResult, ToolError> {
        let api_path = input
            .get("api_path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::missing_field("api_path"))?
            .trim();
        if !is_allowed_api_path(api_path) {
            return Err(ToolError::invalid_input("不支持的 IMA API 路径。"));
        }
        let body = input
            .get("body")
            .ok_or_else(|| ToolError::missing_field("body"))?;
        if !body.is_object() {
            return Err(ToolError::invalid_input(
                "IMA 请求 body 必须是 JSON object。",
            ));
        }

        let credentials = tokio::task::spawn_blocking(|| {
            credentials(&SystemCredentialStore::new())
                .map_err(|e| redact_secret(&e))?
                .ok_or_else(|| {
                    "未找到 IMA 凭据。请先在 Pinvou 插件中心连接「腾讯 ima」。".to_string()
                })
        })
        .await
        .map_err(|e| ToolError::execution_failed(format!("读取 IMA 凭据失败: {e}")))?
        .map_err(ToolError::execution_failed)?;

        let response = request_ima(&credentials.0, &credentials.1, api_path, body)
            .await
            .map_err(|e| ToolError::execution_failed(redact_secret(&e)))?;
        let response = serde_json::to_string(&response)
            .map_err(|e| ToolError::execution_failed(format!("序列化 IMA 响应失败: {e}")))?;
        Ok(ToolResult::success(redact_known_credentials(
            response,
            &credentials.0,
            &credentials.1,
        )))
    }
}

pub async fn ima_status() -> Result<Value, String> {
    tokio::task::spawn_blocking(|| {
        let status = status_with_store(&SystemCredentialStore::new())?;
        serde_json::to_value(status).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))?
}

pub async fn ima_connect(client_id: String, api_key: String) -> Result<Value, String> {
    validate_credentials(&client_id, &api_key).await?;

    tokio::task::spawn_blocking(move || {
        ima_connect_sync_with_store(client_id, api_key, &SystemCredentialStore::new())
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))?
}

/// Testable connect core (injected store, mirrors `status_with_store`): tests
/// pass a `MemoryCredentialStore` so no thread ever touches the real system
/// credential vault.
fn ima_connect_sync_with_store<S: CredentialStore>(
    client_id: String,
    api_key: String,
    store: &S,
) -> Result<Value, String> {
    // Deny-first: register the deny entry BEFORE
    // the credentials are touched or the skill content is replaced —
    // a refusal aborts with nothing changed at all. A connect
    // re-runs `install` over an existing skill, so an uninstall-based
    // rollback here would destroy the user's pre-existing copy.
    // A new skill joins the DenyAll scopes' (currently code) deny sets by
    // default — external capabilities stay explicitly opted in; the
    // online-session composed catalogs are rewritten by the command layer
    // (connectors::ima_connect).
    // Note: reference marketplace::scope (the persistence layer), not
    // assistant: that would form a connectors → assistant dependency
    // cycle (architecture guard rust_feature_cycles).
    // The sync itself skips known bundles, so a reconnect of the
    // already-installed ima skill never re-runs the consent write and
    // never needs the lock.
    crate::features::marketplace::scope::sync_deny_all_scopes_after_install(IMA_SKILL_ID)?;

    // The rollback below restores what was committed BEFORE this connect, so
    // both captures read the BACKEND (`get_authoritative`), never the plain
    // `get`: the process VALUE_CACHE can still hold a value a peer has since
    // replaced, and restoring that stale capture would silently revert a
    // committed rotation.
    let previous_client_id = store
        .get_authoritative(&client_id_ref())
        .map_err(|e| e.user_message())?;
    let previous_api_key = store
        .get_authoritative(&api_key_ref())
        .map_err(|e| e.user_message())?;

    // Whether each of this connect's own writes actually landed: a reference
    // this call never committed to holds nothing of ours, so the rollback
    // must leave whatever is there alone.
    let mut wrote_client_id = false;
    let mut wrote_api_key = false;
    let result = (|| -> Result<(), String> {
        store
            .set(&client_id_ref(), client_id.trim())
            .map_err(|e| e.user_message())?;
        wrote_client_id = true;
        store
            .set(&api_key_ref(), api_key.trim())
            .map_err(|e| e.user_message())?;
        wrote_api_key = true;
        SkillMarketplaceManager::new().install(IMA_SKILL_ID)?;
        Ok(())
    })();

    if let Err(err) = result {
        // Credentials are restored to their previous values; the skill is
        // left as found for every refusal this closure itself can raise
        // (deny-first above already refused before anything was replaced,
        // and the install's own pre-landing validations abort without
        // touching the destination). One pre-existing corner lies outside
        // that contract: install's delete-old-then-rename can fail after
        // partially removing the previous copy (the installer's own message:
        // the previous directory may be partially removed) — the
        // old skill dir may then be damaged on disk. That is the skill
        // installer's disclosed semantics, not a rollback defect.
        // A rollback failure must not replace the primary error (which carries
        // the consent-guidance copy and the frontend marker) nor skip the
        // second rollback — attempt both, log each failure, and append the
        // rollback failure(s) to the primary error the way the CLI mirror
        // does, so the operator is actually told the credential may be left
        // partially rolled back.
        let mut rollback_failures = Vec::new();
        if let Err(e) = rollback_secret(
            store,
            &client_id_ref(),
            previous_client_id,
            wrote_client_id,
            client_id.trim(),
        ) {
            log::warn!("[ima] rolling back the client id secret failed: {e}");
            rollback_failures.push(e);
        }
        if let Err(e) = rollback_secret(
            store,
            &api_key_ref(),
            previous_api_key,
            wrote_api_key,
            api_key.trim(),
        ) {
            log::warn!("[ima] rolling back the API key secret failed: {e}");
            rollback_failures.push(e);
        }
        if !rollback_failures.is_empty() {
            return Err(format!(
                "{err}；凭据回滚也失败：{}",
                rollback_failures.join("；")
            ));
        }
        return Err(err);
    }

    Ok(json!({ "ok": true, "connected": true }))
}

/// Rolls one secret back to what this connect found before it wrote.
///
/// Peer guard: the decision reads the BACKEND (`get_authoritative`), never
/// the plain `get` — this connect's own `set` populated the process cache,
/// so a cached read always answers `written`, the guard could never fire,
/// and the restore would silently clobber a peer process's committed secret.
/// A read error aborts the restore: an unverifiable reference is never
/// overwritten. `wrote` is false when this connect's own `set` never
/// landed — nothing of ours is in the slot, so a value present now belongs
/// to someone else and is left alone.
///
/// Residuals (shared with the CLI mirror): the snapshot→own-write window is
/// NOT covered by this guard (a peer connect completing between our
/// snapshot and our write is overwritten by our write, and a later rollback
/// restores our older snapshot because the guard sees only our value), and
/// the guard is value-blind to a peer writing the byte-identical value.
/// The guard-read→restore-write sub-window is also unclosed on both
/// surfaces because neither connect holds the settings flock across the
/// connect.
fn rollback_secret<S: CredentialStore>(
    store: &S,
    reference: &CredentialReference,
    previous: Option<String>,
    wrote: bool,
    written: &str,
) -> Result<(), String> {
    if !wrote {
        return Ok(());
    }
    let restore = CredentialRestore::for_write(reference.clone(), previous, written.to_string());
    let result = restore_credential_after_failed_commit(store, &restore);
    result.map_err(|failure| match failure {
        CredentialRestoreFailure::PeerCheck(message) => format!(
            "校验失败写入的凭据也失败（{message}）；已跳过凭据回滚，钥匙串中可能仍保留本次写入的凭据"
        ),
        CredentialRestoreFailure::Restore(message) => {
            format!("恢复原有凭据失败：{message}")
        }
        CredentialRestoreFailure::Delete(message) => {
            format!("删除本次新写入的凭据失败：{message}")
        }
    })
}

pub async fn ima_logout() -> Result<Value, String> {
    tokio::task::spawn_blocking(|| {
        let store = SystemCredentialStore::new();
        ima_logout_sync_with_store(&store)
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))?
}

/// Testable logout core (injected store, mirrors `ima_connect_sync_with_store`):
/// tests pass a `MemoryCredentialStore` so no thread ever touches the real
/// system credential vault.
fn ima_logout_sync_with_store<S: CredentialStore>(store: &S) -> Result<Value, String> {
    let client_result = store.delete(&client_id_ref());
    let api_key_result = store.delete(&api_key_ref());
    // Ordering: the credentials are deleted BEFORE the uninstall attempt, so
    // a failed uninstall leaves an on-disk skill without credentials
    // (fail-closed). The DenyAll entries are kept on every non-teardown
    // outcome: a failed or vacuous uninstall leaves the skill on disk, and
    // clearing the entries would silently re-enable it (fail-open); keeping
    // them converges on the next connect/uninstall (vacuous contract on
    // `SkillMarketplaceManager::uninstall`). On success the strip runs
    // inside `uninstall_and_strip_scope`, under the per-id import lock.
    match SkillMarketplaceManager::new().uninstall_and_strip_scope(IMA_SKILL_ID) {
        Ok(true) => {
            // Strip already ran inside the helper (a refused strip is logged
            // there and keeps the entries, fail-closed).
        }
        Ok(false) => {
            log::warn!(
                "[ima] logout: {IMA_SKILL_ID} was not installed; \
                 keeping its DenyAll entries (nothing legitimate to clear)"
            );
        }
        Err(error) => {
            // Fail-closed entries (see above). Returning Ok: the credentials
            // are already gone, so a retried logout cannot differ — recovery
            // runs through the marketplace skill-uninstall lane.
            log::warn!(
                "[ima] logout: uninstall of {IMA_SKILL_ID} failed ({error}); \
                 keeping its DenyAll entries so the on-disk skill stays off"
            );
        }
    }
    client_result.map_err(|e| e.user_message())?;
    api_key_result.map_err(|e| e.user_message())?;
    Ok(json!({ "ok": true, "connected": false }))
}

fn redact_known_credentials(mut text: String, client_id: &str, api_key: &str) -> String {
    for secret in [client_id, api_key] {
        if secret.is_empty() {
            continue;
        }
        if let Ok(json_secret) = serde_json::to_string(secret) {
            text = text.replace(&json_secret, "\"[REDACTED]\"");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::credential_store::{MemoryCredentialStore, RecordingCredentialStore};

    #[test]
    fn ima_response_cap_stays_at_16mib() {
        // Mutation tripwire: the CLI mirrors this constant by value (the
        // const is module-private, so the CLI crate cannot import it), so
        // pin the shipped value here too — a silent 16→1 revert turns red
        // on both sides of the mirror (r5 review).
        assert_eq!(MAX_RESPONSE_BYTES, 16 * 1024 * 1024);
    }

    /// Initialize the code scope with the given deny ids while the scope lock
    /// still works (the DenyAll sync then requires a real write). Routes onto
    /// the canonical seed helper in scope.rs.
    fn init_code_scope(ids: &[&str]) {
        crate::features::marketplace::scope::seed_initialized_code_scope_for_test(ids);
    }

    #[test]
    fn status_requires_both_credentials() {
        let store = MemoryCredentialStore::default();
        assert!(!status_with_store(&store).unwrap().credentials_present);
        store.set(&client_id_ref(), "client").unwrap();
        assert!(!status_with_store(&store).unwrap().credentials_present);
        store.set(&api_key_ref(), "api-key").unwrap();
        assert!(status_with_store(&store).unwrap().credentials_present);
    }

    /// Final semantics for a FRESH ima connect (#517 deny-first): the
    /// consent-gate registration is refused when the scope lock is
    /// unavailable, and the refusal must abort BEFORE the credentials are
    /// touched or any skill content lands.
    #[test]
    fn connect_refused_sync_aborts_before_anything_lands() {
        crate::platform::test_support::with_temp_home("pinvou3-ima-connect", || {
            let store = MemoryCredentialStore::default();

            // Initialize the code scope (makes the DenyAll sync a required
            // write), then make the lock file unopenable so the sync refuses.
            init_code_scope(&["seed-bundle"]);
            crate::features::marketplace::scope::break_scope_lock_for_test();

            let error =
                ima_connect_sync_with_store("client-v2".to_string(), "key-v2".to_string(), &store)
                    .unwrap_err();
            assert!(
                error.contains("disabled_bundles.lock"),
                "refusal must name the lock failure: {error}"
            );
            assert!(
                store.get(&client_id_ref()).unwrap().is_none(),
                "credentials must never be written on a refused connect"
            );
            assert!(
                store.get(&api_key_ref()).unwrap().is_none(),
                "credentials must never be written on a refused connect"
            );
            assert!(
                SkillMarketplaceManager::new()
                    .find_skill_dir(IMA_SKILL_ID)
                    .is_none(),
                "the skill must never land on a refused connect"
            );
        });
    }

    /// A RE-connect of
    /// the already-installed ima skill is a known-bundle operation — the
    /// consent gate skips the write entirely (even with the scope lock
    /// unavailable), so the reconnect proceeds and the recorded consent
    /// state stays untouched. The old unconditional re-registration would
    /// have re-denied the enabled skill, and a post-gate failure then left
    /// it disabled with no recovery path.
    #[test]
    fn ima_reconnect_of_installed_skill_preserves_consent_state() {
        crate::platform::test_support::with_temp_home("pinvou3-ima-connect", || {
            let store = MemoryCredentialStore::default();
            store.set(&client_id_ref(), "client-v1").unwrap();
            store.set(&api_key_ref(), "key-v1").unwrap();
            let skills = SkillMarketplaceManager::new();
            skills
                .install(IMA_SKILL_ID)
                .expect("skill install must succeed while the lock works");
            let skill_md = skills
                .find_skill_dir(IMA_SKILL_ID)
                .expect("precondition: ima skill installed")
                .join("SKILL.md");

            // Initialize the code scope (ima stays absent = enabled), then
            // break the lock to prove the reconnect needs no scope write.
            init_code_scope(&["seed-bundle"]);
            crate::features::marketplace::scope::break_scope_lock_for_test();

            ima_connect_sync_with_store("client-v2".to_string(), "key-v2".to_string(), &store)
                .expect("a known bundle's reconnect must not need the consent-gate write");
            assert_eq!(
                store.get(&client_id_ref()).unwrap().as_deref(),
                Some("client-v2"),
                "the reconnect must update the credentials"
            );
            assert_eq!(
                store.get(&api_key_ref()).unwrap().as_deref(),
                Some("key-v2"),
                "the reconnect must update the credentials"
            );
            assert!(
                skill_md.is_file(),
                "the reconnected skill must still be on disk"
            );
            assert!(
                !crate::features::marketplace::load_disabled_bundles_for(
                    crate::features::marketplace::ConnectorScope::Code
                )
                .iter()
                .any(|id| id == "ima"),
                "the reconnect must not re-deny the enabled skill"
            );
        });
    }

    #[test]
    fn api_path_allowlist_rejects_host_and_traversal_inputs() {
        assert!(is_allowed_api_path("openapi/note/v1/search_note"));
        assert!(is_allowed_api_path("openapi/wiki/v1/import_urls"));
        assert!(!is_allowed_api_path(
            "https://example.com/openapi/note/v1/search_note"
        ));
        assert!(!is_allowed_api_path("openapi/../admin"));
        assert!(!is_allowed_api_path("openapi/note/v1/unknown"));
    }

    #[test]
    fn read_only_classification_matches_operation() {
        let tool = ImaOpenApiTool::new();
        assert!(
            tool.is_read_only_for(&json!({"api_path": "openapi/note/v1/search_note", "body": {}}))
        );
        assert!(
            !tool.is_read_only_for(&json!({"api_path": "openapi/note/v1/append_doc", "body": {}}))
        );
    }

    #[test]
    fn tool_schema_exposes_only_allowlisted_path_and_body() {
        let tool = ImaOpenApiTool::new();
        let schema = tool.input_schema();
        assert_eq!(tool.name(), "ima_openapi");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["properties"].get("base_url").is_none());
        assert!(schema["properties"].get("client_id").is_none());
        assert!(schema["properties"].get("api_key").is_none());
    }

    #[test]
    fn rollback_restores_previous_secret() {
        let store = MemoryCredentialStore::default();
        let reference = client_id_ref();
        store.set(&reference, "old").unwrap();
        // `wrote` + `written`: this call committed "old" and no peer moved
        // the reference since, so the guard must let the restore through.
        rollback_secret(&store, &reference, Some("prev".into()), true, "old").unwrap();
        assert_eq!(store.get(&reference).unwrap().as_deref(), Some("prev"));
        rollback_secret(&store, &reference, None, true, "prev").unwrap();
        assert_eq!(store.get(&reference).unwrap(), None);
    }

    /// The rollback's peer guard must read the BACKEND
    /// (`get_authoritative`), never the plain `get`: this connect's own
    /// `set` populated the process cache, so a cached read always answers
    /// the value this call wrote, the guard could never fire, and the
    /// restore would silently clobber a peer process's committed secret.
    /// `RecordingCredentialStore` models the cache/backend split and arms the
    /// peer commit right after this call's own write — the window no
    /// externally-timed call can hit.
    #[test]
    fn rollback_leaves_a_peer_committed_secret_alone() {
        let store = RecordingCredentialStore::new();
        let reference = client_id_ref();
        let label = format!("{}:{}", reference.service, reference.account);
        store.seed(&label, "client-v1");
        store.arm_peer_commit_after_set(&label, "client-peer");
        // This call writes its own value; the peer commits right after it.
        store.set(&reference, "client-v2").unwrap();

        rollback_secret(
            &store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap();

        assert!(
            !store.ops().contains(&format!("set:{label}=client-v1")),
            "the peer guard must skip the stale restore: {:?}",
            store.ops()
        );
        assert_eq!(
            store.get_authoritative(&reference).unwrap().as_deref(),
            Some("client-peer"),
            "the peer's committed secret must survive the rollback"
        );
    }

    /// The Absent arm (nothing was stored before this connect) must not
    /// delete a peer's committed secret either.
    #[test]
    fn rollback_absent_arm_leaves_a_peer_committed_secret_alone() {
        let store = RecordingCredentialStore::new();
        let reference = api_key_ref();
        let label = format!("{}:{}", reference.service, reference.account);
        store.arm_peer_commit_after_set(&label, "key-peer");
        store.set(&reference, "key-v2").unwrap();

        rollback_secret(&store, &reference, None, true, "key-v2").unwrap();

        assert!(
            !store.ops().iter().any(|op| op.starts_with("delete:")),
            "the Absent arm's guard must skip the delete once a peer has committed: {:?}",
            store.ops()
        );
        assert_eq!(
            store.get_authoritative(&reference).unwrap().as_deref(),
            Some("key-peer"),
            "the peer's committed secret must survive the rollback"
        );
    }

    /// An unverifiable reference is never overwritten: a guard read failure
    /// aborts the restore instead of falling through to a blind write.
    #[test]
    fn rollback_read_failure_never_overwrites() {
        let store = RecordingCredentialStore::new();
        let reference = client_id_ref();
        let label = format!("{}:{}", reference.service, reference.account);
        store.seed(&label, "client-v2");
        store.fail_get();

        let error = rollback_secret(
            &store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap_err();
        assert!(
            error.contains("校验失败写入的凭据也失败")
                && error.contains("已跳过凭据回滚")
                && !error.contains("verifying the failed save"),
            "peer check failure must use the localized clause: {error}"
        );
        assert!(
            !store
                .ops()
                .iter()
                .any(|op| op.starts_with("set:") || op.starts_with("delete:")),
            "an unverifiable reference must not be written: {:?}",
            store.ops()
        );
    }

    /// Restore and delete failures on the rollback arms use the Chinese
    /// clauses matching the surrounding `凭据回滚也失败` prefix, and a failed
    /// restore/delete never overwrites or removes the slot.
    #[test]
    fn rollback_failure_clauses_are_localized_for_restore_and_delete() {
        let restore_store = RecordingCredentialStore::new();
        let reference = client_id_ref();
        let label = format!("{}:{}", reference.service, reference.account);
        restore_store.seed(&label, "client-v2");
        restore_store.fail_set();

        let restore_error = rollback_secret(
            &restore_store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap_err();
        assert!(
            restore_error.contains("恢复原有凭据失败：injected set failure")
                && !restore_error.contains("删除本次新写入的凭据失败"),
            "Previous arm must use the Chinese restore clause: {restore_error}"
        );
        assert_eq!(
            restore_store.get(&reference).unwrap().as_deref(),
            Some("client-v2"),
            "the failed restore must leave the slot's secret unchanged"
        );

        let delete_store = RecordingCredentialStore::new();
        delete_store.seed(&label, "client-v3");
        delete_store.fail_delete();

        let delete_error =
            rollback_secret(&delete_store, &reference, None, true, "client-v3").unwrap_err();
        assert!(
            delete_error.contains("删除本次新写入的凭据失败：injected delete failure")
                && !delete_error.contains("恢复原有凭据失败"),
            "Absent arm must use the Chinese delete clause: {delete_error}"
        );
        assert_eq!(
            delete_store.get(&reference).unwrap().as_deref(),
            Some("client-v3"),
            "the failed delete must leave the slot's secret in place"
        );
    }

    /// A write of this connect that never landed leaves nothing of ours in
    /// the slot, so the rollback must not touch whatever is there now.
    /// The seed deliberately EQUALS `written`: only the `wrote` flag can
    /// then prevent the delete — any other seed lets the value-mismatch
    /// guard absorb the case and this pin could never fail (review r2).
    #[test]
    fn rollback_skips_a_reference_this_call_never_wrote() {
        let store = RecordingCredentialStore::new();
        let reference = api_key_ref();
        let label = format!("{}:{}", reference.service, reference.account);
        store.seed(&label, "key-v2");

        rollback_secret(&store, &reference, None, false, "key-v2").unwrap();

        assert!(
            !store
                .ops()
                .iter()
                .any(|op| op.starts_with("set:") || op.starts_with("delete:")),
            "a reference this call never wrote must be left alone even when the slot holds exactly what this call would have written: {:?}",
            store.ops()
        );
        assert_eq!(
            store.get_authoritative(&reference).unwrap().as_deref(),
            Some("key-v2")
        );
    }

    #[test]
    fn validation_error_redacts_secret_like_message() {
        let redacted = redact_secret("apikey 鉴权失败 sk-secret-token-1234567890");
        assert!(!redacted.contains("sk-secret-token"));
    }

    #[test]
    fn tool_response_redacts_exact_credentials_without_corrupting_other_text() {
        let response = r#"{"client_id":"client-secret","api_key":"api-secret","data":"available"}"#
            .to_string();
        let redacted = redact_known_credentials(response, "client-secret", "api-secret");
        assert_eq!(
            redacted,
            r#"{"client_id":"[REDACTED]","api_key":"[REDACTED]","data":"available"}"#
        );
    }

    /// A logout must keep the deny entries whenever the uninstall does not
    /// actually tear down an installed skill — both arms:
    /// (1) a VACUOUS uninstall (the skill was never installed): keeps them
    /// per the vacuous-`Ok(false)` contract on
    /// `SkillMarketplaceManager::uninstall`;
    /// (2) a FAILED uninstall (here: the bundle store is unreadable, which
    /// `SkillMarketplaceManager::uninstall` refuses fail-closed): the
    /// on-disk skill (if any) would otherwise be silently re-enabled in
    /// initialized DenyAll scopes. The injected-store core makes both arms
    /// reachable without touching the real system credential vault.
    #[test]
    fn ima_logout_vacuous_and_failed_uninstall_keeps_deny_entries() {
        crate::platform::test_support::with_temp_home("pinvou3-ima-connect", || {
            // Phase 1: vacuous uninstall.
            init_code_scope(&[IMA_SKILL_ID]);

            let store = MemoryCredentialStore::default();
            ima_logout_sync_with_store(&store).expect("a vacuous logout must succeed");

            assert!(
                crate::features::marketplace::scope::load_disabled_bundles_for(
                    crate::features::marketplace::ConnectorScope::Code
                )
                .contains(&"ima".to_string()),
                "a vacuous logout must not strip the deny-first entry"
            );

            // Phase 2: failed uninstall — make the bundle store unreadable
            // (bundles.json becomes a directory, so the uninstall's
            // fail-closed read refuses).
            let bundles_json = crate::features::marketplace::store::BundleStore::new().file_path();
            if bundles_json.is_file() {
                std::fs::remove_file(&bundles_json).unwrap();
            }
            std::fs::create_dir_all(&bundles_json).unwrap();

            ima_logout_sync_with_store(&store)
                .expect("logout must still succeed when only the skill teardown fails");

            assert!(
                crate::features::marketplace::scope::load_disabled_bundles_for(
                    crate::features::marketplace::ConnectorScope::Code
                )
                .contains(&"ima".to_string()),
                "a failed uninstall must keep the deny entries (fail-closed)"
            );
        });
    }

    /// Happy-path end-state pin for a FRESH connect on a working lock:
    /// the deny-first entry lands in the initialized Code scope
    /// ("ima-skills" normalizes to its owner-package id "ima" on save) and
    /// the credentials round-trip.
    #[test]
    fn fresh_connect_lands_deny_entry_and_credentials() {
        crate::platform::test_support::with_temp_home("pinvou3-ima-connect", || {
            init_code_scope(&["seed-bundle"]);

            let store = MemoryCredentialStore::default();
            ima_connect_sync_with_store("client".to_string(), "key".to_string(), &store)
                .expect("a fresh connect must succeed while the lock works");

            assert!(
                crate::features::marketplace::scope::load_disabled_bundles_for(
                    crate::features::marketplace::ConnectorScope::Code,
                )
                .contains(&"ima".to_string()),
                "the fresh connect must register the deny-first entry"
            );
            assert_eq!(
                store.get(&client_id_ref()).unwrap().as_deref(),
                Some("client"),
                "the connect must write the credentials"
            );
            assert_eq!(
                store.get(&api_key_ref()).unwrap().as_deref(),
                Some("key"),
                "the connect must write the credentials"
            );
        });
    }
}
