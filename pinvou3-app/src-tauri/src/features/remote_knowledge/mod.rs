//! 远程知识库连接域：只持久化服务器元数据，设备令牌始终进入系统凭据库。

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::join_all;
use parking_lot::RwLock;
use pinvou_knowledge::client::{
    KnowledgeClient, NewJoinCredentials, RemoteKnowledgeProbe, ca_fingerprint, identity_code,
    new_join_credentials, normalize_private_user_endpoint, normalize_stored_endpoint,
    normalize_user_endpoint, parse_share,
};
use pinvou_knowledge::model::{
    AccessScope, Collection, CreateCollectionRequest, DeviceGrant, Document, JoinRequestRecord,
    JoinRequestStatus, ModelStatus, PairResponse, SearchHit, SearchRequest, ShareCreateRequest,
    ShareCreated, ShareRecord, SourceWindow, SourceWindowRequest, TrashedDocument,
    UpdateDeviceRequest,
};
use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

use crate::platform::credential_store::{
    CredentialReference, CredentialStore, SystemCredentialStore,
};
use crate::platform::prefs::{
    CredentialRestore, CredentialRestoreFailure, PreviousCredential, capture_previous_credential,
    restore_credential_after_failed_commit,
};

const CONNECTIONS_SCHEMA_VERSION: u32 = 3;
const MAX_FOLDER_IMPORT_FILES: usize = 10_000;
const SKIPPED_FOLDER_NAMES: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    ".cache",
    ".pinvou3",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFolderDiscovery {
    pub paths: Vec<String>,
    pub skipped: usize,
    pub limit_exceeded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnection {
    pub server_id: String,
    pub name: String,
    pub endpoint: String,
    pub scope: AccessScope,
    pub device_id: String,
    #[serde(default)]
    pub tls_ca: String,
    /// `true` only for a pre-v2 HTTP FQDN retained during migration. Such a
    /// connection remains visible/removable, but its bearer token is never sent.
    #[serde(default)]
    pub legacy_insecure_http: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnectionStatus {
    #[serde(flatten)]
    pub connection: RemoteConnection,
    pub online: bool,
    pub ready: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingJoin {
    pub request_id: String,
    pub server_id: String,
    pub server_identity: String,
    pub server_name: String,
    #[serde(default)]
    pub tls_ca: String,
    pub endpoint: String,
    pub device_name: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinOutcome {
    pub status: JoinRequestStatus,
    pub request: JoinRequestRecord,
    pub connection: Option<RemoteConnection>,
    pub pending: Option<PendingJoin>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteKnowledgeIdentity {
    pub server_id: String,
    pub ca_fingerprint: String,
    pub identity_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingJoinSecrets {
    device_token: String,
    claim_secret: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionsFile {
    version: u32,
    connections: Vec<RemoteConnection>,
}

pub struct RemoteKnowledgeService {
    path: PathBuf,
    pending_path: PathBuf,
    connections: RwLock<Vec<RemoteConnection>>,
    pending_joins: RwLock<Vec<PendingJoin>>,
    credentials: Arc<dyn CredentialStore + Send + Sync>,
    pairing: tokio::sync::Mutex<()>,
    persistence: parking_lot::Mutex<()>,
}

pub fn discover_folder_files(roots: &[String]) -> Result<RemoteFolderDiscovery, String> {
    if roots.is_empty() {
        return Ok(RemoteFolderDiscovery {
            paths: Vec::new(),
            skipped: 0,
            limit_exceeded: false,
        });
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0usize;
    let mut limit_exceeded = false;

    'roots: for root in roots {
        let root = Path::new(root);
        if !root.is_dir() {
            return Err(format!("不是可读取的文件夹：{}", root.display()));
        }
        let entries = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(keep_folder_entry);
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if !entry.file_type().is_file() || hidden_name(&entry) {
                continue;
            }
            let path = entry.path();
            let Some(path_text) = path.to_str() else {
                skipped += 1;
                continue;
            };
            let identity = crate::platform::os::filesystem_path_identity_key(path_text);
            if !seen.insert(identity) {
                continue;
            }
            if !pinvou_knowledge::is_supported_document_path(path) {
                skipped += 1;
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if metadata.len() == 0 || metadata.len() > pinvou_knowledge::MAX_UPLOAD_BYTES as u64 {
                skipped += 1;
                continue;
            }
            if paths.len() == MAX_FOLDER_IMPORT_FILES {
                limit_exceeded = true;
                break 'roots;
            }
            paths.push(path_text.to_string());
        }
    }
    paths.sort_by_key(|path| crate::platform::os::filesystem_path_identity_key(path));
    Ok(RemoteFolderDiscovery {
        paths,
        skipped,
        limit_exceeded,
    })
}

/// Probe a shared-knowledge endpoint's identity. The first request accepts
/// any certificate to learn the server's CA, and a second request pinned to
/// that CA checks that the identity did not change mid-probe. The returned
/// CA is still untrusted: the caller must show its fingerprint and get
/// explicit confirmation before joining. A free function because the
/// headless CLI depends on this crate but not on `pinvou_knowledge`; the
/// GUI's `remote_kb_probe_private_endpoint` command routes through here.
pub async fn probe_private_identity(source: &str) -> Result<RemoteKnowledgeProbe, String> {
    KnowledgeClient::probe_private_identity(source).await
}

fn keep_folder_entry(entry: &DirEntry) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    !name.starts_with('.') && !SKIPPED_FOLDER_NAMES.contains(&name.as_ref())
}

fn hidden_name(entry: &DirEntry) -> bool {
    entry.file_name().to_string_lossy().starts_with('.')
}

impl RemoteKnowledgeService {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        Self::load_with_credentials(path, Arc::new(SystemCredentialStore::new()))
    }

    fn load_with_credentials(
        path: PathBuf,
        credentials: Arc<dyn CredentialStore + Send + Sync>,
    ) -> Result<Self, String> {
        let connections = load_connections(&path)?;
        let pending_path = path.with_file_name("pending-shared-knowledge-joins.json");
        let pending_joins = load_pending_joins(&pending_path)?;
        Ok(Self {
            path,
            pending_path,
            connections: RwLock::new(connections),
            pending_joins: RwLock::new(pending_joins),
            credentials,
            pairing: tokio::sync::Mutex::new(()),
            persistence: parking_lot::Mutex::new(()),
        })
    }

    pub fn default_path() -> PathBuf {
        crate::platform::paths::pinvou3_home()
            .join("knowledge")
            .join("remote-connections.json")
    }

    pub fn configured_connections(&self) -> Vec<RemoteConnection> {
        self.connections.read().clone()
    }

    pub fn has_connections(&self) -> bool {
        !self.connections.read().is_empty()
    }

    /// 不依赖 managed state 的连接存在性检查（knowledge 模型首帧门控用）：
    /// 直接读默认路径的连接文件。knowledge 不能依赖本类型（feature 间会形成
    /// 循环依赖），且首帧门控调用点只有磁盘可看；文件缺失/解析失败按「无
    /// 连接」处理（保守跳过模型加载，用户连上远程库后热加载钩子会补上）。
    pub fn remote_connections_present() -> bool {
        load_connections(&Self::default_path())
            .map(|connections| !connections.is_empty())
            .unwrap_or(false)
    }

    pub fn shared_backup_identity(&self) -> Result<Option<String>, String> {
        self.credentials
            .get(&CredentialReference::for_shared_knowledge_backup())
            .map_err(|error| error.user_message())
    }

    pub fn set_shared_backup_identity(&self, value: &str) -> Result<(), String> {
        self.credentials
            .set(&CredentialReference::for_shared_knowledge_backup(), value)
            .map_err(|error| error.user_message())
    }

    pub async fn statuses(&self) -> Result<Vec<RemoteConnectionStatus>, String> {
        let connections = self.configured_connections();
        // Probe independent servers concurrently. A dead connection should cost one
        // timeout window, not one timeout window per configured server.
        let probed = join_all(
            connections
                .into_iter()
                .map(|connection| self.status_for_connection(connection)),
        )
        .await;
        let mut statuses = Vec::with_capacity(probed.len());
        let mut scope_updates = Vec::new();
        for (status, scope_update) in probed {
            statuses.push(status);
            if let Some(update) = scope_update {
                scope_updates.push(update);
            }
        }
        self.apply_scope_updates(&scope_updates)?;
        Ok(statuses)
    }

    async fn status_for_connection(
        &self,
        mut connection: RemoteConnection,
    ) -> (
        RemoteConnectionStatus,
        Option<(String, String, AccessScope)>,
    ) {
        let client = match self.client_for(&connection.server_id) {
            Ok(client) => client,
            Err(error) => {
                return (
                    RemoteConnectionStatus {
                        connection,
                        online: false,
                        ready: false,
                        error: Some(redact_error(&error)),
                    },
                    None,
                );
            }
        };
        let info = match client.health().await {
            Ok(info) => info,
            Err(error) => {
                return (
                    RemoteConnectionStatus {
                        connection,
                        online: false,
                        ready: false,
                        error: Some(redact_error(&error)),
                    },
                    None,
                );
            }
        };
        match client.access().await {
            Ok(Some(grant)) if grant.id != connection.device_id => (
                RemoteConnectionStatus {
                    connection,
                    online: true,
                    ready: false,
                    error: Some("服务器返回的设备授权与本地连接不匹配".to_string()),
                },
                None,
            ),
            Ok(Some(grant)) => {
                let scope_update = (grant.scope != connection.scope).then(|| {
                    connection.scope = grant.scope;
                    (
                        connection.server_id.clone(),
                        connection.device_id.clone(),
                        connection.scope,
                    )
                });
                (
                    RemoteConnectionStatus {
                        ready: info.ready,
                        connection,
                        online: true,
                        error: None,
                    },
                    scope_update,
                )
            }
            Ok(None) => (
                RemoteConnectionStatus {
                    ready: info.ready,
                    connection,
                    online: true,
                    error: None,
                },
                None,
            ),
            Err(error) => (
                RemoteConnectionStatus {
                    connection,
                    online: true,
                    ready: false,
                    error: Some(redact_error(&error)),
                },
                None,
            ),
        }
    }

    pub async fn register_local_owner(
        &self,
        endpoint: &str,
        token: &str,
    ) -> Result<RemoteConnection, String> {
        let _pairing = self.pairing.lock().await;
        let endpoint = normalize_user_endpoint(endpoint)?;
        let server = KnowledgeClient::bootstrap_identity(&endpoint).await?;
        let client =
            KnowledgeClient::new_pinned(&endpoint, token, &server.tls_ca, &server.server_id)?;
        let grant = client
            .access()
            .await?
            .ok_or_else(|| "服务端不支持所有者凭据校验".to_string())?;
        if !grant.scope.is_owner() {
            return Err("服务端未授予本机所有者权限".to_string());
        }
        self.persist_local_owner_connection(endpoint, server, grant, token)
    }

    /// 把新的所有者连接原位写进连接列表并持久化 + 同步内存副本：按 server_id
    /// 命中原槽位则替换；未命中时 `insert_missing=true` 追加新连接（register
    /// 首次授权），否则如实报错（rebind 只允许更新既有所有者连接，静默新建会
    /// 掩盖「连接列表已被并发改动」）。最后按名称排序落盘。
    ///
    /// `_persistence`：调用方必须已持有的 persistence 锁——register 的凭据写入
    /// 与连接落盘须在同一原子区间（落盘失败要回滚凭据），借 guard 证明锁在持、
    /// 也避免 helper 内重复加锁死锁。
    fn upsert_owner_connection(
        &self,
        connection: RemoteConnection,
        insert_missing: bool,
        _persistence: &parking_lot::MutexGuard<'_, ()>,
    ) -> Result<RemoteConnection, String> {
        let mut next = self.configured_connections();
        if let Some(slot) = next
            .iter_mut()
            .find(|item| item.server_id == connection.server_id)
        {
            *slot = connection.clone();
        } else if insert_missing {
            next.push(connection.clone());
        } else {
            return Err("本机共享知识库连接已发生变化，请重试".to_string());
        }
        next.sort_by(|left, right| left.name.cmp(&right.name));
        save_connections(&self.path, &next)?;
        *self.connections.write() = next;
        Ok(connection)
    }

    /// 写入新凭据并在连接落盘失败时回滚：读旧值 → set 新值 → `persist` →
    /// 失败则恢复旧值（旧值为空则删除），回滚也失败时在错误里带上回滚失败
    /// 原因。register/rebind 与配对两条持久化路径共用；`_persistence` 由
    /// 调用方持有（凭据写入与连接落盘须在同一原子区间，见
    /// `upsert_owner_connection`）。
    fn set_credential_with_rollback(
        &self,
        reference: &CredentialReference,
        token: &str,
        error_prefix: &str,
        fresh_slot: bool,
        persist: impl FnOnce() -> Result<RemoteConnection, String>,
        _persistence: &parking_lot::MutexGuard<'_, ()>,
    ) -> Result<RemoteConnection, String> {
        // Shared credential save contract: capture the previous value
        // AUTHORITATIVELY (a cached read could restore a stale value over a
        // peer rotation), fail closed on an unreadable/unverifiable previous
        // secret before any keyring effect, and undo the write through the
        // shared peer-guarded restore (restore previous / delete verified
        // absence / leave a peer's committed value alone).
        //
        // `fresh_slot` carries the same first-key carve-out as the search
        // and model lanes: a brand-new connection has nothing stored to
        // verify, so an unreachable OS keyring (auto file fallback active)
        // must not refuse its first write. Only a REPLACEMENT over an
        // existing connection fails closed on an ambiguous miss.
        // Same sticky-fallback caveat as `pending_join_secrets`: once this
        // instance selected the file fallback, retrying in-process cannot
        // pick up a healed OS keyring, so the refusal must ask for a restart
        // alongside the access fix (round-32 review).
        let unverified_message = "系统凭据库不可达，无法确认现有远程知识库凭据，拒绝覆盖；请恢复系统凭据访问并重启应用后重试";
        let previous = match capture_previous_credential(self.credentials.as_ref(), reference) {
            PreviousCredential::Present(value) => {
                if !fresh_slot && self.credentials.os_keyring_unreachable(reference) {
                    return Err(unverified_message.to_string());
                }
                Some(value)
            }
            PreviousCredential::Absent => None,
            PreviousCredential::Unreachable if fresh_slot => None,
            PreviousCredential::Unreachable => {
                return Err(unverified_message.to_string());
            }
            PreviousCredential::ReadFailed(message) => {
                return Err(format!("读取远程知识库现有凭据失败：{message}"));
            }
        };
        self.credentials
            .set(reference, token)
            .map_err(|error| error.user_message())?;
        let restore = CredentialRestore::for_write(reference.clone(), previous, token.to_string());
        let result = persist();
        if let Err(error) = &result {
            let rollback =
                restore_credential_after_failed_commit(self.credentials.as_ref(), &restore)
                    .err()
                    .map(credential_restore_failure_message);
            return Err(match rollback {
                None => error.clone(),
                Some(rollback) => format!("{error_prefix}（{error}）；{rollback}"),
            });
        }
        result
    }

    fn persist_local_owner_connection(
        &self,
        endpoint: String,
        server: pinvou_knowledge::model::ServerInfo,
        grant: DeviceGrant,
        token: &str,
    ) -> Result<RemoteConnection, String> {
        let connection = RemoteConnection {
            server_id: server.server_id,
            name: server.name,
            endpoint,
            scope: grant.scope,
            device_id: grant.id,
            tls_ca: server.tls_ca,
            legacy_insecure_http: false,
        };
        let _persistence = self.persistence.lock();
        let reference = credential_reference(&connection.server_id);
        let fresh_slot = !self
            .configured_connections()
            .iter()
            .any(|item| item.server_id == connection.server_id);
        self.set_credential_with_rollback(
            &reference,
            token,
            "保存本机所有者连接失败",
            fresh_slot,
            || self.upsert_owner_connection(connection.clone(), true, &_persistence),
            &_persistence,
        )
    }

    /// Rebinds an already authorized local owner after the bundled host moves
    /// from a legacy transport or rotates its leaf certificate. The server CA
    /// and identity are verified before any connection metadata is replaced.
    pub async fn rebind_local_owner(&self, endpoint: &str) -> Result<RemoteConnection, String> {
        let _pairing = self.pairing.lock().await;
        let endpoint = normalize_user_endpoint(endpoint)?;
        let server = KnowledgeClient::bootstrap_identity(&endpoint).await?;
        let existing = self
            .configured_connections()
            .into_iter()
            .find(|item| item.server_id == server.server_id && item.scope.is_owner())
            .ok_or_else(|| "本机共享知识库的所有者连接不存在".to_string())?;
        let reference = credential_reference(&server.server_id);
        let token = self
            .credentials
            .get(&reference)
            .map_err(|error| error.user_message())?
            .ok_or_else(|| "本机共享知识库的所有者凭据不存在".to_string())?;
        let grant =
            KnowledgeClient::new_pinned(&endpoint, &token, &server.tls_ca, &server.server_id)?
                .access()
                .await?
                .ok_or_else(|| "服务端不支持所有者凭据校验".to_string())?;
        if !grant.scope.is_owner() || grant.id != existing.device_id {
            return Err("本机共享知识库的所有者凭据与服务身份不一致".to_string());
        }

        let connection = RemoteConnection {
            server_id: server.server_id.clone(),
            name: server.name,
            endpoint,
            scope: grant.scope,
            device_id: grant.id,
            tls_ca: server.tls_ca,
            legacy_insecure_http: false,
        };
        let _persistence = self.persistence.lock();
        self.upsert_owner_connection(connection, false, &_persistence)
    }

    pub fn pending_joins(&self) -> Vec<PendingJoin> {
        self.pending_joins.read().clone()
    }

    pub async fn request_join(
        &self,
        source: &str,
        device_name: &str,
    ) -> Result<JoinOutcome, String> {
        let _pairing = self.pairing.lock().await;
        let source = source.trim();
        let device_name = device_name.trim();
        if source.is_empty() || device_name.is_empty() {
            return Err("请输入共享链接或服务器地址，并填写姓名".to_string());
        }
        let share = parse_share(source).map_err(|_| {
            "首次加入必须使用所有者生成的共享链接，以安全验证服务器身份".to_string()
        })?;
        let endpoints = share.endpoints;
        let tls_ca = share.tls_ca;
        let share_secret = Some(share.secret);
        let expected_server = Some(share.server_id);
        let expected_identity = Some(share.identity);
        // Reject a second address for an already connected server before the
        // server creates a pending join request. The post-response check below
        // remains as a race guard, but must not be the normal duplicate path.
        if let Some(server_id) = expected_server.as_deref() {
            self.ensure_server_id_not_connected(server_id)?;
        }
        let credentials = new_join_credentials();
        let mut failures = Vec::new();
        for endpoint in endpoints {
            self.ensure_endpoint_not_connected(&endpoint)?;
            match KnowledgeClient::request_join(
                &endpoint,
                &tls_ca,
                expected_server.as_deref().unwrap_or_default(),
                device_name,
                share_secret.as_deref(),
                &credentials,
            )
            .await
            {
                Ok(receipt) => {
                    if expected_server
                        .as_deref()
                        .is_some_and(|expected| expected != receipt.server.server_id)
                        || expected_identity
                            .as_deref()
                            .is_some_and(|expected| expected != receipt.server.identity)
                    {
                        let _ = KnowledgeClient::cancel_join_request(
                            &endpoint,
                            &tls_ca,
                            expected_server.as_deref().unwrap_or_default(),
                            &receipt.request.id,
                            &credentials.claim_secret,
                        )
                        .await;
                        failures.push(format!("{endpoint}: 服务器身份与共享链接不一致"));
                        continue;
                    }
                    self.ensure_server_id_not_connected(&receipt.server.server_id)?;
                    return self
                        .persist_join_outcome(
                            endpoint,
                            tls_ca.clone(),
                            device_name,
                            credentials,
                            receipt,
                        )
                        .await;
                }
                Err(error) => failures.push(format!("{endpoint}: {error}")),
            }
        }
        Err(format!("无法连接共享知识库：{}", failures.join("；")))
    }

    /// Creates an owner-approved join request only after the caller has shown
    /// and explicitly confirmed the stable CA identity obtained by a private
    /// network probe.
    pub async fn request_join_confirmed(
        &self,
        probe: RemoteKnowledgeProbe,
        device_name: &str,
        confirmed_ca_fingerprint: &str,
        confirmed_identity_code: &str,
    ) -> Result<JoinOutcome, String> {
        let _pairing = self.pairing.lock().await;
        let device_name = device_name.trim();
        if device_name.is_empty() {
            return Err("请填写设备名称".to_string());
        }
        let (endpoint, network_kind) = normalize_private_user_endpoint(&probe.endpoint)?;
        let actual_fingerprint = ca_fingerprint(&probe.tls_ca)?;
        let actual_code = identity_code(&probe.tls_ca)?;
        if probe.ca_fingerprint != actual_fingerprint
            || probe.identity_code != actual_code
            || confirmed_ca_fingerprint != actual_fingerprint
            || confirmed_identity_code != actual_code
            || probe.network_kind != network_kind
        {
            return Err("共享知识库身份确认信息不一致，请重新探测并核对".to_string());
        }
        self.ensure_endpoint_not_connected(&endpoint)?;
        self.ensure_server_id_not_connected(&probe.server_id)?;
        let verified = KnowledgeClient::new_pinned(&endpoint, "", &probe.tls_ca, &probe.server_id)?
            .health()
            .await?;
        if verified.server_id != probe.server_id
            || verified.identity != probe.server_identity
            || verified.name != probe.server_name
            || verified.protocol_version != probe.protocol_version
            || verified.tls_ca != probe.tls_ca
        {
            return Err("共享知识库身份已变化，请重新探测并核对".to_string());
        }
        let credentials = new_join_credentials();
        let receipt = KnowledgeClient::request_join(
            &endpoint,
            &probe.tls_ca,
            &probe.server_id,
            device_name,
            None,
            &credentials,
        )
        .await?;
        if receipt.server.server_id != probe.server_id
            || receipt.server.identity != probe.server_identity
            || receipt.server.tls_ca != probe.tls_ca
        {
            let _ = KnowledgeClient::cancel_join_request(
                &endpoint,
                &probe.tls_ca,
                &probe.server_id,
                &receipt.request.id,
                &credentials.claim_secret,
            )
            .await;
            return Err("共享知识库在创建加入申请时身份发生变化".to_string());
        }
        self.ensure_server_id_not_connected(&receipt.server.server_id)?;
        self.persist_join_outcome(endpoint, probe.tls_ca, device_name, credentials, receipt)
            .await
    }

    /// Returns only public CA-derived identity material for an existing local
    /// connection. No device token, join secret, or private key is exposed.
    pub fn connection_identity(&self, server_id: &str) -> Result<RemoteKnowledgeIdentity, String> {
        let connection = self.connection(server_id)?;
        if connection.tls_ca.trim().is_empty() {
            return Err("该连接没有可核对的稳定 CA 身份".to_string());
        }
        Ok(RemoteKnowledgeIdentity {
            server_id: connection.server_id,
            ca_fingerprint: ca_fingerprint(&connection.tls_ca)?,
            identity_code: identity_code(&connection.tls_ca)?,
        })
    }

    pub async fn refresh_join(&self, request_id: &str) -> Result<JoinOutcome, String> {
        let pending = self
            .pending_joins()
            .into_iter()
            .find(|item| item.request_id == request_id)
            .ok_or_else(|| "加入申请不存在".to_string())?;
        let secrets = self.pending_join_secrets(request_id)?;
        let receipt = KnowledgeClient::join_request_status(
            &pending.endpoint,
            &pending.tls_ca,
            &pending.server_id,
            request_id,
            &secrets.claim_secret,
        )
        .await?;
        if receipt.server.server_id != pending.server_id
            || receipt.server.identity != pending.server_identity
        {
            return Err("服务器身份已变化，已停止处理该加入申请".to_string());
        }
        if receipt.request.status == JoinRequestStatus::Approved {
            return self
                .finish_approved_join(pending, secrets.device_token, receipt.request)
                .await;
        }
        if receipt.request.status != JoinRequestStatus::Pending {
            self.remove_pending_join(request_id)?;
        }
        let status = receipt.request.status;
        Ok(JoinOutcome {
            status,
            request: receipt.request,
            connection: None,
            pending: (status == JoinRequestStatus::Pending).then_some(pending),
        })
    }

    pub async fn cancel_join(&self, request_id: &str) -> Result<JoinRequestRecord, String> {
        let pending = self
            .pending_joins()
            .into_iter()
            .find(|item| item.request_id == request_id)
            .ok_or_else(|| "加入申请不存在".to_string())?;
        let secrets = self.pending_join_secrets(request_id)?;
        let remote = KnowledgeClient::cancel_join_request(
            &pending.endpoint,
            &pending.tls_ca,
            &pending.server_id,
            request_id,
            &secrets.claim_secret,
        )
        .await;
        self.remove_pending_join(request_id)?;
        match remote {
            Ok(request) => Ok(request),
            Err(_) => Ok(JoinRequestRecord {
                id: pending.request_id,
                device_name: pending.device_name,
                status: JoinRequestStatus::Cancelled,
                scope: None,
                share_id: None,
                device_id: None,
                created_at: pending.created_at,
                expires_at: pending.expires_at,
                resolved_at: None,
            }),
        }
    }

    async fn persist_join_outcome(
        &self,
        endpoint: String,
        tls_ca: String,
        device_name: &str,
        credentials: NewJoinCredentials,
        receipt: pinvou_knowledge::model::JoinRequestReceipt,
    ) -> Result<JoinOutcome, String> {
        if receipt.request.status == JoinRequestStatus::Approved {
            let pending = PendingJoin {
                request_id: receipt.request.id.clone(),
                server_id: receipt.server.server_id.clone(),
                server_identity: receipt.server.identity.clone(),
                server_name: receipt.server.name.clone(),
                tls_ca: tls_ca.clone(),
                endpoint,
                device_name: device_name.to_string(),
                created_at: receipt.request.created_at,
                expires_at: receipt.request.expires_at,
            };
            return self
                .finish_approved_join(pending, credentials.device_token, receipt.request)
                .await;
        }
        let pending = PendingJoin {
            request_id: receipt.request.id.clone(),
            server_id: receipt.server.server_id,
            server_identity: receipt.server.identity,
            server_name: receipt.server.name,
            tls_ca,
            endpoint,
            device_name: device_name.to_string(),
            created_at: receipt.request.created_at,
            expires_at: receipt.request.expires_at,
        };
        let secret = serde_json::to_string(&PendingJoinSecrets {
            device_token: credentials.device_token,
            claim_secret: credentials.claim_secret,
        })
        .map_err(|error| error.to_string())?;
        let reference = pending_join_credential_reference(&pending.request_id);
        let restore = CredentialRestore::for_write(reference.clone(), None, secret.clone());
        self.credentials
            .set(&reference, &secret)
            .map_err(|error| error.user_message())?;
        if let Err(error) = self.save_pending_join(pending.clone()) {
            let rollback =
                restore_credential_after_failed_commit(self.credentials.as_ref(), &restore)
                    .err()
                    .map(credential_restore_failure_message);
            return Err(match rollback {
                None => error,
                Some(rollback) => format!("{error}；{rollback}"),
            });
        }
        Ok(JoinOutcome {
            status: receipt.request.status,
            request: receipt.request,
            connection: None,
            pending: Some(pending),
        })
    }

    async fn finish_approved_join(
        &self,
        pending: PendingJoin,
        device_token: String,
        request: JoinRequestRecord,
    ) -> Result<JoinOutcome, String> {
        let scope = request
            .scope
            .ok_or_else(|| "服务器未返回成员权限".to_string())?;
        let device_id = request
            .device_id
            .clone()
            .ok_or_else(|| "服务器未返回设备标识".to_string())?;
        let connection = self.persist_paired_connection(
            pending.endpoint.clone(),
            PairResponse {
                server: pinvou_knowledge::model::ServerInfo {
                    server_id: pending.server_id.clone(),
                    identity: pending.server_identity.clone(),
                    name: pending.server_name.clone(),
                    version: String::new(),
                    protocol_version: 2,
                    tls_ca: pending.tls_ca.clone(),
                    initialized: false,
                    ready: false,
                    model_present: false,
                    model: String::new(),
                },
                token: device_token,
                scope,
                device_id,
            },
        )?;
        if self
            .pending_joins()
            .iter()
            .any(|item| item.request_id == pending.request_id)
        {
            self.remove_pending_join(&pending.request_id)?;
        }
        Ok(JoinOutcome {
            status: request.status,
            request,
            connection: Some(connection),
            pending: None,
        })
    }

    fn save_pending_join(&self, pending: PendingJoin) -> Result<(), String> {
        let _persistence = self.persistence.lock();
        let mut next = self.pending_joins();
        next.retain(|item| item.request_id != pending.request_id);
        next.push(pending);
        next.sort_by_key(|right| std::cmp::Reverse(right.created_at));
        save_pending_joins(&self.pending_path, &next)?;
        *self.pending_joins.write() = next;
        Ok(())
    }

    fn pending_join_secrets(&self, request_id: &str) -> Result<PendingJoinSecrets, String> {
        let reference = pending_join_credential_reference(request_id);
        // Plain `get` (not the authoritative bypass): this pending-join
        // secret is written and consumed by this same process, and the UI
        // polls the join status every 2s — an authoritative read here would
        // hit the OS keychain on every poll (defeating the prompt-avoidance
        // cache and possibly parking a Tokio worker on an ACL dialog). A
        // miss on an unreachable keyring is still classified honestly below.
        let secret = match self
            .credentials
            .get(&reference)
            .map_err(|error| error.user_message())?
        {
            Some(secret) => secret,
            None if self.credentials.os_keyring_unreachable(&reference) => {
                // The file-fallback selection is sticky for this store
                // instance's whole lifetime (platform/credential_store.rs:
                // the probe runs once per instance, "a healed OS keyring is
                // picked up on the next process start"), so a retry inside
                // THIS process would fail again even after the user restores
                // keychain access. The message must therefore say that a
                // restart is required, not merely "retry" (round-32 review).
                return Err(
                    "系统凭据库不可达，无法读取加入申请的本机凭据；请修复系统凭据访问并重启应用后重试"
                        .to_string(),
                );
            }
            None => return Err("加入申请的本机凭据缺失，请取消后重新申请".to_string()),
        };
        serde_json::from_str(&secret).map_err(|_| "加入申请的本机凭据损坏".to_string())
    }

    fn remove_pending_join(&self, request_id: &str) -> Result<(), String> {
        let _persistence = self.persistence.lock();
        let mut next = self.pending_joins();
        next.retain(|item| item.request_id != request_id);
        save_pending_joins(&self.pending_path, &next)?;
        self.credentials
            .delete(&pending_join_credential_reference(request_id))
            .map_err(|error| error.user_message())?;
        *self.pending_joins.write() = next;
        Ok(())
    }

    pub async fn create_share(
        &self,
        server_id: &str,
        endpoints: Vec<String>,
        auto_approve_read: bool,
    ) -> Result<ShareCreated, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .create_share(&ShareCreateRequest {
                endpoints,
                auto_approve_read,
                expires_in_hours: None,
            })
            .await
    }

    pub async fn shares(&self, server_id: &str) -> Result<Vec<ShareRecord>, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.shares().await
    }

    pub async fn stop_share(&self, server_id: &str, share_id: &str) -> Result<ShareRecord, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.stop_share(share_id).await
    }

    pub async fn join_requests(&self, server_id: &str) -> Result<Vec<JoinRequestRecord>, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.join_requests().await
    }

    pub async fn approve_join_request(
        &self,
        server_id: &str,
        request_id: &str,
        scope: AccessScope,
    ) -> Result<JoinRequestRecord, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .approve_join_request(request_id, scope)
            .await
    }

    pub async fn reject_join_request(
        &self,
        server_id: &str,
        request_id: &str,
    ) -> Result<JoinRequestRecord, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .reject_join_request(request_id)
            .await
    }

    pub async fn model_status(&self, server_id: &str) -> Result<ModelStatus, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.model_status().await
    }

    pub async fn download_model(&self, server_id: &str) -> Result<ModelStatus, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.download_model().await
    }

    pub async fn devices(&self, server_id: &str) -> Result<Vec<DeviceGrant>, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.devices().await
    }

    pub async fn update_device(
        &self,
        server_id: &str,
        device_id: &str,
        request: UpdateDeviceRequest,
    ) -> Result<DeviceGrant, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .update_device(device_id, &request)
            .await
    }

    pub async fn remove_device(&self, server_id: &str, device_id: &str) -> Result<(), String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.remove_device(device_id).await
    }

    /// Full trash listing: the client pages through every offset (server
    /// pages clamp to 500 and carry no total) and aggregates, so nothing is
    /// silently truncated — the same return-everything contract as
    /// [`Self::collections`]. A peer that never serves a short page
    /// (ignoring `offset`) trips the client's page cap and errors loudly
    /// instead of looping. Pinned end-to-end by the loopback-HTTP tests
    /// in `pinvou-knowledge/src/server.rs` (`trash_listing_*`).
    pub async fn trashed_collections(&self, server_id: &str) -> Result<Vec<Collection>, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.trashed_collections().await
    }

    /// See [`Self::trashed_collections`]: full aggregation across pages, no
    /// truncation window.
    pub async fn trashed_documents(&self, server_id: &str) -> Result<Vec<TrashedDocument>, String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?.trashed_documents().await
    }

    pub async fn permanently_delete_collection(
        &self,
        server_id: &str,
        id: i64,
    ) -> Result<(), String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .permanently_delete_collection(id)
            .await
    }

    pub async fn permanently_delete_document(
        &self,
        server_id: &str,
        id: i64,
    ) -> Result<(), String> {
        self.require_owner(server_id)?;
        self.client_for(server_id)?
            .permanently_delete_document(id)
            .await
    }

    fn ensure_endpoint_not_connected(&self, endpoint: &str) -> Result<(), String> {
        if self
            .configured_connections()
            .iter()
            .any(|connection| connection.endpoint == endpoint)
        {
            return Err(
                "这台知识库服务器已经连接，无需重复添加；如需重新授权，请先断开现有连接"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn ensure_server_id_not_connected(&self, server_id: &str) -> Result<(), String> {
        if self
            .configured_connections()
            .iter()
            .any(|connection| connection.server_id == server_id)
        {
            return Err(
                "这台知识库服务器已通过另一个地址连接；为避免现有会话被静默改指，请先断开旧连接后再添加"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn persist_paired_connection(
        &self,
        endpoint: String,
        paired: PairResponse,
    ) -> Result<RemoteConnection, String> {
        let _persistence = self.persistence.lock();
        // The unauthenticated identity probe prevents this in normal operation.
        // Recheck the signed pairing response before touching credentials so a
        // server whose identity changed between both requests cannot redirect
        // existing mounts to a different endpoint.
        self.ensure_server_id_not_connected(&paired.server.server_id)?;
        let connection = RemoteConnection {
            server_id: paired.server.server_id.clone(),
            name: paired.server.name,
            endpoint,
            scope: paired.scope,
            device_id: paired.device_id,
            tls_ca: paired.server.tls_ca,
            legacy_insecure_http: false,
        };
        let reference = credential_reference(&connection.server_id);
        // 复用 register/rebind 的收尾序列（按 server_id 原位替换/追加、按名称
        // 排序、落盘并同步内存副本）。上方 ensure_server_id_not_connected 已
        // 排除既有 server_id，这里恒走 insert_missing 的追加臂；落盘失败仍按
        // 原样回滚刚写入的凭据（错误文案保持本路径原文）。
        self.set_credential_with_rollback(
            &reference,
            &paired.token,
            "保存远程知识库连接失败",
            true,
            || self.upsert_owner_connection(connection.clone(), true, &_persistence),
            &_persistence,
        )
    }

    pub fn remove_connection(&self, server_id: &str) -> Result<(), String> {
        let _persistence = self.persistence.lock();
        let previous = self.configured_connections();
        let mut next = previous.clone();
        let before = next.len();
        next.retain(|item| item.server_id != server_id);
        if before == next.len() {
            return Err("远程知识库连接不存在".to_string());
        }
        save_connections(&self.path, &next)?;
        if let Err(error) = self.credentials.delete(&credential_reference(server_id)) {
            let rollback = save_connections(&self.path, &previous);
            return Err(match rollback {
                Ok(()) => error.user_message(),
                Err(rollback) => format!(
                    "删除远程知识库凭据失败，且连接元数据回滚失败：{}；{}",
                    error.user_message(),
                    rollback
                ),
            });
        }
        *self.connections.write() = next;
        Ok(())
    }

    pub fn connection(&self, server_id: &str) -> Result<RemoteConnection, String> {
        self.connections
            .read()
            .iter()
            .find(|item| item.server_id == server_id)
            .cloned()
            .ok_or_else(|| "远程知识库连接不存在".to_string())
    }

    pub fn client_for(&self, server_id: &str) -> Result<KnowledgeClient, String> {
        let connection = self.connection(server_id)?;
        if connection.legacy_insecure_http {
            return Err(
                "该连接由旧版保留，使用无法验证为内网的 HTTP 域名；为避免泄露设备凭据已暂停访问。请让管理员提供 HTTPS 地址，或断开后使用局域网 IP / Tailscale 地址重新连接"
                    .to_string(),
            );
        }
        let token = self
            .credentials
            .get(&credential_reference(server_id))
            .map_err(|error| error.user_message())?
            .ok_or_else(|| "远程知识库凭据缺失，请删除连接后重新接受邀请".to_string())?;
        if connection.tls_ca.is_empty() {
            KnowledgeClient::new(connection.endpoint, token)
        } else {
            KnowledgeClient::new_pinned(
                connection.endpoint,
                token,
                &connection.tls_ca,
                &connection.server_id,
            )
        }
    }

    pub async fn collections(
        &self,
        server_id: &str,
        include_deleted: bool,
    ) -> Result<Vec<Collection>, String> {
        self.client_for(server_id)?
            .collections(include_deleted)
            .await
    }

    pub async fn create_collection(
        &self,
        server_id: &str,
        name: String,
        description: Option<String>,
    ) -> Result<Collection, String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?
            .create_collection(&CreateCollectionRequest { name, description })
            .await
    }

    /// Full-replace PUT semantics: `description: None` clears the stored
    /// description on the peer (it is not a keep-as-is marker — compare
    /// [`Self::update_device`], whose PATCH treats `None` as keep). Callers
    /// that only intend to rename must echo the current description. The
    /// peer side is pinned by the
    /// `update_collection_full_replaces_description_and_blank_name_falls_back`
    /// contract test in `pinvou-knowledge/src/service.rs`.
    pub async fn update_collection(
        &self,
        server_id: &str,
        id: i64,
        name: String,
        description: Option<String>,
    ) -> Result<Collection, String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?
            .update_collection(id, &CreateCollectionRequest { name, description })
            .await
    }

    pub async fn delete_collection(&self, server_id: &str, id: i64) -> Result<(), String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?.delete_collection(id).await
    }

    pub async fn restore_collection(&self, server_id: &str, id: i64) -> Result<(), String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?.restore_collection(id).await
    }

    pub async fn documents_page(
        &self,
        server_id: &str,
        collection_id: i64,
        include_deleted: bool,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<Document>, String> {
        self.client_for(server_id)?
            .documents_page(collection_id, include_deleted, limit, offset)
            .await
    }

    pub async fn document_statuses(
        &self,
        server_id: &str,
        document_ids: &[i64],
    ) -> Result<Vec<Document>, String> {
        self.client_for(server_id)?
            .document_statuses(document_ids)
            .await
    }

    pub async fn upload_paths(
        &self,
        server_id: &str,
        collection_id: i64,
        paths: Vec<String>,
    ) -> Result<Vec<Document>, String> {
        self.require_manage(server_id)?;
        if paths.is_empty() {
            return Err("请选择至少一个文件".to_string());
        }
        let client = self.client_for(server_id)?;
        let mut uploaded = Vec::with_capacity(paths.len());
        for path in paths {
            uploaded.push(client.upload_path(collection_id, Path::new(&path)).await?);
        }
        Ok(uploaded)
    }

    pub async fn replace_document(
        &self,
        server_id: &str,
        document_id: i64,
        path: String,
    ) -> Result<Document, String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?
            .replace_document_path(document_id, Path::new(&path))
            .await
    }

    pub async fn delete_document(&self, server_id: &str, id: i64) -> Result<(), String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?.delete_document(id).await
    }

    pub async fn restore_document(&self, server_id: &str, id: i64) -> Result<(), String> {
        self.require_manage(server_id)?;
        self.client_for(server_id)?.restore_document(id).await
    }

    pub async fn download_document(
        &self,
        server_id: &str,
        id: i64,
        destination: String,
    ) -> Result<String, String> {
        let (filename, bytes) = self.client_for(server_id)?.download_document(id).await?;
        let destination = PathBuf::from(destination);
        let target = write_download_without_overwrite(&destination, &filename, &bytes)?;
        Ok(target.to_string_lossy().into_owned())
    }

    pub async fn search(
        &self,
        server_id: &str,
        collection_ids: Vec<i64>,
        query: String,
        limit: usize,
    ) -> Result<Vec<SearchHit>, String> {
        self.client_for(server_id)?
            .search(&SearchRequest {
                collection_ids,
                query,
                limit,
            })
            .await
    }

    pub async fn source_window(
        &self,
        server_id: &str,
        request: SourceWindowRequest,
    ) -> Result<SourceWindow, String> {
        self.client_for(server_id)?.source_window(&request).await
    }

    fn require_manage(&self, server_id: &str) -> Result<(), String> {
        if self.connection(server_id)?.scope.can_manage() {
            Ok(())
        } else {
            Err("该设备只有只读权限".to_string())
        }
    }

    fn require_owner(&self, server_id: &str) -> Result<(), String> {
        if self.connection(server_id)?.scope.is_owner() {
            Ok(())
        } else {
            Err("该操作仅限共享知识库所有者".to_string())
        }
    }

    fn apply_scope_updates(&self, updates: &[(String, String, AccessScope)]) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let _persistence = self.persistence.lock();
        let mut next = self.configured_connections();
        let mut changed = false;
        for connection in &mut next {
            if let Some((_, _, scope)) = updates.iter().find(|(server_id, device_id, _)| {
                server_id == &connection.server_id && device_id == &connection.device_id
            }) {
                if connection.scope != *scope {
                    connection.scope = *scope;
                    changed = true;
                }
            }
        }
        if changed {
            save_connections(&self.path, &next)?;
            *self.connections.write() = next;
        }
        Ok(())
    }
}

fn credential_reference(server_id: &str) -> CredentialReference {
    CredentialReference::for_remote_knowledge(server_id)
}

fn credential_restore_failure_message(failure: CredentialRestoreFailure) -> String {
    match failure {
        CredentialRestoreFailure::PeerCheck(message) => {
            format!("校验当前凭据失败，已跳过回滚（新写入凭据可能仍在生效）：{message}")
        }
        CredentialRestoreFailure::Restore(message) => {
            format!("恢复原有凭据失败：{message}")
        }
        CredentialRestoreFailure::Delete(message) => {
            format!("删除本次新写入凭据失败：{message}")
        }
    }
}

fn pending_join_credential_reference(request_id: &str) -> CredentialReference {
    CredentialReference::for_remote_knowledge_join(request_id)
}

fn load_pending_joins(path: &Path) -> Result<Vec<PendingJoin>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut joins: Vec<PendingJoin> =
        serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    joins.retain(|item| {
        !item.request_id.trim().is_empty()
            && !item.server_id.trim().is_empty()
            && !item.endpoint.trim().is_empty()
    });
    joins.sort_by_key(|right| std::cmp::Reverse(right.created_at));
    Ok(joins)
}

fn save_pending_joins(path: &Path, joins: &[PendingJoin]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(joins).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, path).map_err(|error| error.to_string())
}

fn load_connections(path: &Path) -> Result<Vec<RemoteConnection>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let file: ConnectionsFile =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if file.version > CONNECTIONS_SCHEMA_VERSION {
        return Err(format!(
            "远程知识库连接文件版本 {} 高于当前支持版本 {}",
            file.version, CONNECTIONS_SCHEMA_VERSION
        ));
    }
    let source_version = file.version;
    let mut migrated = source_version < CONNECTIONS_SCHEMA_VERSION;
    let mut seen = HashSet::new();
    let mut connections = Vec::with_capacity(file.connections.len());
    for mut connection in file.connections {
        if connection.server_id.trim().is_empty() || seen.contains(&connection.server_id) {
            migrated = true;
            continue;
        }
        let stored = match normalize_stored_endpoint(&connection.endpoint) {
            Ok(stored) => stored,
            Err(_) => {
                migrated = true;
                continue;
            }
        };
        if connection.endpoint != stored.endpoint
            || connection.legacy_insecure_http != stored.requires_secure_upgrade
        {
            migrated = true;
        }
        connection.endpoint = stored.endpoint;
        connection.legacy_insecure_http = stored.requires_secure_upgrade;
        seen.insert(connection.server_id.clone());
        connections.push(connection);
    }
    if migrated {
        save_connections(path, &connections)?;
    }
    Ok(connections)
}

fn save_connections(path: &Path, connections: &[RemoteConnection]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(&ConnectionsFile {
        version: CONNECTIONS_SCHEMA_VERSION,
        connections: connections.to_vec(),
    })
    .map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    let backup = path.with_extension("json.bak");
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    if path.exists() {
        let _ = fs::remove_file(&backup);
        fs::rename(path, &backup).map_err(|error| error.to_string())?;
    }
    if let Err(error) = fs::rename(&temporary, path) {
        if backup.exists() {
            let _ = fs::rename(&backup, path);
        }
        return Err(error.to_string());
    }
    let _ = fs::remove_file(backup);
    Ok(())
}

fn redact_error(error: &str) -> String {
    crate::platform::credential_store::redact_secret(error)
}

fn write_download_without_overwrite(
    destination: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if !destination.is_dir() {
        return write_new_file(destination, bytes).map_err(|error| error.to_string());
    }

    let source_name = Path::new(filename);
    let stem = source_name
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("document");
    let extension = source_name.extension().and_then(|value| value.to_str());
    for suffix in 0..10_000 {
        let candidate_name = if suffix == 0 {
            filename.to_string()
        } else if let Some(extension) = extension {
            format!("{stem} ({suffix}).{extension}")
        } else {
            format!("{stem} ({suffix})")
        };
        let target = destination.join(candidate_name);
        match write_new_file(&target, bytes) {
            Ok(path) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("下载目录中同名文件过多，请更换保存目录".to_string())
}

fn write_new_file(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(target);
        return Err(error);
    }
    Ok(target.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_roundtrip_never_contains_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let connection = RemoteConnection {
            server_id: "srv-1".to_string(),
            name: "Cube".to_string(),
            endpoint: "https://100.64.0.1:3210".to_string(),
            scope: AccessScope::Read,
            device_id: "dev-1".to_string(),
            tls_ca: "test-ca".to_string(),
            legacy_insecure_http: false,
        };
        save_connections(&path, std::slice::from_ref(&connection)).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("token"));
        assert_eq!(load_connections(&path).unwrap(), vec![connection]);
    }

    #[test]
    fn duplicate_server_identity_is_rejected_without_replacing_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let existing = RemoteConnection {
            server_id: "srv-existing".to_string(),
            name: "Company Knowledge".to_string(),
            endpoint: "https://100.64.0.10:3210".to_string(),
            scope: AccessScope::Read,
            device_id: "dev-existing".to_string(),
            tls_ca: "test-ca".to_string(),
            legacy_insecure_http: false,
        };
        save_connections(&path, std::slice::from_ref(&existing)).unwrap();
        let service = RemoteKnowledgeService::load(path.clone()).unwrap();

        let error = service
            .ensure_server_id_not_connected("srv-existing")
            .unwrap_err();
        assert!(error.contains("另一个地址"));
        assert!(service.ensure_server_id_not_connected("srv-other").is_ok());
        assert_eq!(load_connections(&path).unwrap(), vec![existing]);
    }

    // 服务层权限门此前没有执行测试:require_manage→require_owner 的互换
    // 在整套件下全绿(突变实证)。这里用 legacy_insecure_http 连接把
    // “通过门之后”的失败固定在凭据读取之前,凭错误信息区分门通过与门
    // 拒绝:update_collection 是 manage 级(与 create/delete 同类),
    // trashed_* 是 owner 级(对应 /api/v2/owner/trash 路由)。连接直接
    // 写入内存态,绕过 load_connections 对 legacy 标志的端点归一化。
    // 只读连接那半边钉的是门的存在性(而非只钉门级别):整个删掉
    // require_manage 的话,只读调用会落到 client_for 的旧版拦截,
    // 与互换突变不同,那在全套件下也是绿的。
    #[tokio::test]
    async fn service_guards_separate_manage_from_owner_surface() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let service = RemoteKnowledgeService::load(path).unwrap();
        *service.connections.write() = vec![
            RemoteConnection {
                server_id: "srv-guard".to_string(),
                name: "Cube".to_string(),
                endpoint: "https://100.64.0.1:3210".to_string(),
                scope: AccessScope::Manage,
                device_id: "dev-guard".to_string(),
                tls_ca: "test-ca".to_string(),
                legacy_insecure_http: true,
            },
            RemoteConnection {
                server_id: "srv-guard-read".to_string(),
                name: "Cube (read-only)".to_string(),
                endpoint: "https://100.64.0.1:3210".to_string(),
                scope: AccessScope::Read,
                device_id: "dev-guard-read".to_string(),
                tls_ca: "test-ca".to_string(),
                legacy_insecure_http: true,
            },
        ];

        // Manage 通过 update_collection 的门,随后在 client_for 的旧版
        // HTTP 拦截处失败——若门被误换成 owner 级,这里会变成“仅限所有者”。
        let error = service
            .update_collection("srv-guard", 1, "renamed".to_string(), None)
            .await
            .unwrap_err();
        assert!(
            error.contains("旧版保留"),
            "manage 级门应当放行 update_collection,实际错误:{error}"
        );

        // 只读连接在 manage 门即被拒——若 require_manage 被整个删除而非
        // 互换,这里会变成旧版拦截文案,门的存在性由此钉住。
        let error = service
            .update_collection("srv-guard-read", 1, "renamed".to_string(), None)
            .await
            .unwrap_err();
        assert!(
            error.contains("只读"),
            "只读连接应当在 manage 门被拒,实际错误:{error}"
        );

        // Manage 不能通过 trashed_* 的 owner 门;门拒绝发生在 client_for 之前,
        // 因此错误是权限文案而不是旧版 HTTP 拦截文案。
        let error = service.trashed_collections("srv-guard").await.unwrap_err();
        assert!(error.contains("所有者"), "实际错误:{error}");
        let error = service.trashed_documents("srv-guard").await.unwrap_err();
        assert!(error.contains("所有者"), "实际错误:{error}");
    }

    #[tokio::test]
    async fn unconfirmed_private_probe_never_persists_join_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let service = RemoteKnowledgeService::load(path.clone()).unwrap();
        let probe = RemoteKnowledgeProbe {
            endpoint: "https://192.168.1.20:3210".to_string(),
            network_kind: pinvou_knowledge::client::PrivateEndpointKind::Lan,
            server_id: "server".to_string(),
            server_identity: "identity".to_string(),
            server_name: "Cube".to_string(),
            protocol_version: 2,
            tls_ca: "untrusted".to_string(),
            ca_fingerprint: "not-confirmed".to_string(),
            identity_code: "PINVOU-0000-0000-0000-0000".to_string(),
            ready: false,
        };

        assert!(
            service
                .request_join_confirmed(probe, "device", "different", "different")
                .await
                .is_err()
        );
        assert!(service.configured_connections().is_empty());
        assert!(service.pending_joins().is_empty());
        assert!(!path.exists());
        assert!(!service.pending_path.exists());
    }

    #[test]
    fn legacy_http_fqdn_is_migrated_kept_visible_and_blocked_with_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "connections": [{
                    "serverId": "srv-legacy",
                    "name": "Company Knowledge",
                    "endpoint": "http://knowledge.corp.example:3210/old/path?ignored=true",
                    "scope": "read",
                    "deviceId": "dev-legacy"
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let service = RemoteKnowledgeService::load(path.clone()).unwrap();
        let connection = service.connection("srv-legacy").unwrap();
        assert_eq!(connection.endpoint, "http://knowledge.corp.example:3210");
        assert!(connection.legacy_insecure_http);

        let error = match service.client_for("srv-legacy") {
            Ok(_) => panic!("legacy HTTP FQDN must not create an authenticated client"),
            Err(error) => error,
        };
        assert!(error.contains("旧版保留"));
        assert!(error.contains("HTTPS"));

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            persisted["version"].as_u64(),
            Some(CONNECTIONS_SCHEMA_VERSION as u64)
        );
        assert_eq!(
            persisted["connections"][0]["legacyInsecureHttp"].as_bool(),
            Some(true)
        );
        assert!(!path.with_extension("json.bak").exists());
        assert!(!fs::read_to_string(path).unwrap().contains("token"));
    }

    #[test]
    fn refreshed_scope_is_persisted_without_touching_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let connection = RemoteConnection {
            server_id: "srv-1".to_string(),
            name: "Cube".to_string(),
            endpoint: "https://100.64.0.1:3210".to_string(),
            scope: AccessScope::Read,
            device_id: "dev-1".to_string(),
            tls_ca: "test-ca".to_string(),
            legacy_insecure_http: false,
        };
        save_connections(&path, &[connection]).unwrap();
        let service = RemoteKnowledgeService::load(path.clone()).unwrap();

        service
            .apply_scope_updates(&[(
                "srv-1".to_string(),
                "dev-1".to_string(),
                AccessScope::Manage,
            )])
            .unwrap();

        assert_eq!(
            service.connection("srv-1").unwrap().scope,
            AccessScope::Manage
        );
        assert_eq!(
            load_connections(&path).unwrap()[0].scope,
            AccessScope::Manage
        );
    }

    #[test]
    fn stale_scope_refresh_does_not_modify_a_replaced_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-connections.json");
        let connection = RemoteConnection {
            server_id: "srv-1".to_string(),
            name: "Cube".to_string(),
            endpoint: "https://100.64.0.1:3210".to_string(),
            scope: AccessScope::Read,
            device_id: "dev-new".to_string(),
            tls_ca: "test-ca".to_string(),
            legacy_insecure_http: false,
        };
        save_connections(&path, &[connection]).unwrap();
        let service = RemoteKnowledgeService::load(path.clone()).unwrap();

        service
            .apply_scope_updates(&[(
                "srv-1".to_string(),
                "dev-old".to_string(),
                AccessScope::Manage,
            )])
            .unwrap();

        assert_eq!(
            service.connection("srv-1").unwrap().scope,
            AccessScope::Read
        );
        assert_eq!(load_connections(&path).unwrap()[0].scope, AccessScope::Read);
    }

    #[test]
    fn repeated_download_never_overwrites_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("report.txt");
        fs::write(&original, b"local copy").unwrap();

        let saved =
            write_download_without_overwrite(dir.path(), "report.txt", b"remote copy").unwrap();

        assert_eq!(saved, dir.path().join("report (1).txt"));
        assert_eq!(fs::read(original).unwrap(), b"local copy");
        assert_eq!(fs::read(saved).unwrap(), b"remote copy");
    }

    #[test]
    fn folder_discovery_is_recursive_filtered_and_deduplicated() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("team").join("reports");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.path().join("notes.md"), b"notes").unwrap();
        fs::write(nested.join("report.pdf"), b"pdf").unwrap();
        fs::write(nested.join("archive.zip"), b"zip").unwrap();
        fs::write(nested.join("empty.txt"), b"").unwrap();
        let oversized = nested.join("oversized.pdf");
        fs::File::create(&oversized)
            .unwrap()
            .set_len(pinvou_knowledge::MAX_UPLOAD_BYTES as u64 + 1)
            .unwrap();
        let ignored = root.path().join(".git");
        fs::create_dir_all(&ignored).unwrap();
        fs::write(ignored.join("secret.md"), b"ignored").unwrap();

        let discovery = discover_folder_files(&[
            root.path().to_string_lossy().into_owned(),
            nested.to_string_lossy().into_owned(),
        ])
        .unwrap();
        let names: Vec<_> = discovery
            .paths
            .iter()
            .filter_map(|path| Path::new(path).file_name()?.to_str())
            .collect();

        assert_eq!(names, vec!["notes.md", "report.pdf"]);
        assert_eq!(discovery.skipped, 3);
        assert!(!discovery.limit_exceeded);
    }

    mod credential_contract {
        use super::*;
        use crate::platform::credential_store::RecordingCredentialStore;
        use pinvou_knowledge::model::{JoinRequestReceipt, ServerInfo};

        fn reference_label(reference: &CredentialReference) -> String {
            format!("{}:{}", reference.service, reference.account)
        }

        fn test_connection(server_id: &str, endpoint: &str) -> RemoteConnection {
            RemoteConnection {
                server_id: server_id.to_string(),
                name: "Cube".to_string(),
                endpoint: endpoint.to_string(),
                scope: AccessScope::Owner,
                device_id: "dev-1".to_string(),
                tls_ca: "test-ca".to_string(),
                legacy_insecure_http: false,
            }
        }

        fn test_server_info(server_id: &str) -> ServerInfo {
            ServerInfo {
                server_id: server_id.to_string(),
                identity: "identity-1".to_string(),
                name: "Cube".to_string(),
                version: "1.0.0".to_string(),
                protocol_version: 2,
                tls_ca: "test-ca".to_string(),
                initialized: true,
                ready: true,
                model_present: false,
                model: String::new(),
            }
        }

        fn test_owner_grant() -> DeviceGrant {
            DeviceGrant {
                id: "dev-1".to_string(),
                name: "owner".to_string(),
                scope: AccessScope::Owner,
                created_at: 0,
                last_seen_at: None,
                revoked: false,
            }
        }

        fn service_with_store(
            dir: &Path,
            store: &Arc<RecordingCredentialStore>,
        ) -> RemoteKnowledgeService {
            RemoteKnowledgeService::load_with_credentials(
                dir.join("remote-connections.json"),
                store.clone(),
            )
            .unwrap()
        }

        fn block_connection_save(dir: &Path) {
            fs::create_dir(dir.join("remote-connections.json.tmp")).unwrap();
        }

        fn block_pending_join_save(service: &RemoteKnowledgeService) {
            fs::create_dir(service.pending_path.with_extension("json.tmp")).unwrap();
        }

        fn pending_receipt(request_id: &str) -> JoinRequestReceipt {
            JoinRequestReceipt {
                request: JoinRequestRecord {
                    id: request_id.to_string(),
                    device_name: "device".to_string(),
                    status: JoinRequestStatus::Pending,
                    scope: None,
                    share_id: None,
                    device_id: None,
                    created_at: 1,
                    expires_at: 2,
                    resolved_at: None,
                },
                server: test_server_info("srv-join"),
            }
        }

        fn new_join_credentials() -> pinvou_knowledge::client::NewJoinCredentials {
            pinvou_knowledge::client::NewJoinCredentials {
                device_token: "device-token".to_string(),
                device_token_hash: "token-hash".to_string(),
                claim_secret: "claim-secret".to_string(),
            }
        }

        #[test]
        fn fresh_slot_with_unreachable_keyring_writes_new_token() {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(RecordingCredentialStore::new());
            store.set_keyring_unreachable();
            let service = service_with_store(dir.path(), &store);
            let reference = credential_reference("srv-fresh");

            service
                .persist_local_owner_connection(
                    "https://127.0.0.1:3210".to_string(),
                    test_server_info("srv-fresh"),
                    test_owner_grant(),
                    "tok-fresh",
                )
                .expect("fresh slot must carve out the unreachable-keyring refusal");

            let ops = store.ops();
            assert!(
                ops.contains(&format!("set:{}=tok-fresh", reference_label(&reference))),
                "the fresh-slot write must reach store.set: {ops:?}"
            );
            assert_eq!(
                store.get_authoritative(&reference).unwrap().as_deref(),
                Some("tok-fresh"),
                "the token lands in the fallback/double backend"
            );
            assert_eq!(service.configured_connections().len(), 1);
            let raw = fs::read_to_string(dir.path().join("remote-connections.json")).unwrap();
            assert!(raw.contains("srv-fresh"));
            assert!(!raw.contains("tok-fresh"));
        }

        #[test]
        fn existing_connection_with_unreachable_keyring_refuses_before_set() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("remote-connections.json");
            let original = test_connection("srv-existing", "https://127.0.0.1:3210");
            save_connections(&path, std::slice::from_ref(&original)).unwrap();
            let store = Arc::new(RecordingCredentialStore::new());
            store.set_keyring_unreachable();
            let service = service_with_store(dir.path(), &store);
            let reference = credential_reference("srv-existing");

            let error = service
                .persist_local_owner_connection(
                    "https://127.0.0.1:3210".to_string(),
                    test_server_info("srv-existing"),
                    test_owner_grant(),
                    "tok-new",
                )
                .expect_err(
                    "replacement over an existing connection must fail closed on an ambiguous miss",
                );

            assert!(error.contains("系统凭据库不可达"), "{error}");
            assert!(error.contains("无法确认现有远程知识库凭据"), "{error}");
            assert!(error.contains("拒绝覆盖"), "{error}");
            let ops = store.ops();
            assert!(
                ops.iter().any(|op| op == "get_authoritative"),
                "the refusal must follow the authoritative capture: {ops:?}"
            );
            assert!(
                !ops.iter()
                    .any(|op| op.starts_with("set:") || op.starts_with("delete:")),
                "refusal must happen before any keyring write: {ops:?}"
            );
            assert_eq!(store.get(&reference).unwrap(), None);
            assert_eq!(load_connections(&path).unwrap(), vec![original]);
        }

        #[test]
        fn paired_connection_carves_out_fresh_slot_and_blocks_existing_server() {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(RecordingCredentialStore::new());
            store.set_keyring_unreachable();
            let service = service_with_store(dir.path(), &store);
            let paired = PairResponse {
                server: test_server_info("srv-pair"),
                token: "tok-pair".to_string(),
                scope: AccessScope::Owner,
                device_id: "dev-pair".to_string(),
            };

            service
                .persist_paired_connection("https://127.0.0.1:3210".to_string(), paired.clone())
                .expect("paired fresh slot must carve out unreachable keyring");
            let reference = credential_reference("srv-pair");
            assert_eq!(
                store.get_authoritative(&reference).unwrap().as_deref(),
                Some("tok-pair")
            );

            let error = service
                .persist_paired_connection("https://127.0.0.2:3210".to_string(), paired)
                .expect_err("persist_paired_connection must refuse an already-connected server_id");
            assert!(error.contains("另一个地址"), "{error}");
            assert_eq!(
                store
                    .ops()
                    .iter()
                    .filter(|op| op.starts_with("set:"))
                    .count(),
                1,
                "the refused duplicate pair must not write a second credential"
            );
        }

        #[test]
        fn failed_persist_restores_previous_secret_at_same_reference() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("remote-connections.json");
            let original = test_connection("srv-1", "https://127.0.0.1:3210");
            save_connections(&path, std::slice::from_ref(&original)).unwrap();
            block_connection_save(dir.path());
            let store = Arc::new(RecordingCredentialStore::new());
            let reference = credential_reference("srv-1");
            store.seed(&reference_label(&reference), "tok-old");
            let service = service_with_store(dir.path(), &store);

            let error = service
                .persist_local_owner_connection(
                    "https://127.0.0.1:3210".to_string(),
                    test_server_info("srv-1"),
                    test_owner_grant(),
                    "tok-new",
                )
                .expect_err("persist must fail against a directory-occupied temp file");

            assert!(!error.contains("恢复原有凭据失败"), "{error}");
            assert_eq!(
                store.get_authoritative(&reference).unwrap().as_deref(),
                Some("tok-old"),
                "a failed commit must restore the captured previous secret"
            );
            let label = reference_label(&reference);
            let ops = store.ops();
            let wrote_new = ops
                .iter()
                .position(|op| op == &format!("set:{label}=tok-new"));
            let restored_old = ops
                .iter()
                .position(|op| op == &format!("set:{label}=tok-old"));
            assert!(
                wrote_new.is_some() && restored_old.is_some() && wrote_new < restored_old,
                "expected set(new) followed by restore(old): {ops:?}"
            );
            assert_eq!(load_connections(&path).unwrap(), vec![original.clone()]);
            assert_eq!(service.connection("srv-1").unwrap(), original);
        }

        #[test]
        fn failed_persist_leaves_a_peer_rotation_in_place() {
            let dir = tempfile::tempdir().unwrap();
            block_connection_save(dir.path());
            let store = Arc::new(RecordingCredentialStore::new());
            let reference = credential_reference("srv-peer");
            let label = reference_label(&reference);
            store.seed(&label, "tok-old");
            store.arm_peer_commit_after_set(&label, "tok-peer");
            let service = service_with_store(dir.path(), &store);

            let error = service
                .persist_local_owner_connection(
                    "https://127.0.0.1:3210".to_string(),
                    test_server_info("srv-peer"),
                    test_owner_grant(),
                    "tok-new",
                )
                .expect_err("persist must fail");

            assert!(!error.contains("恢复原有凭据失败"), "{error}");
            assert_eq!(
                store.get_authoritative(&reference).unwrap().as_deref(),
                Some("tok-peer"),
                "a peer's committed rotation must survive the failed commit's rollback"
            );
            let ops = store.ops();
            let wrote_new = ops
                .iter()
                .position(|op| op == &format!("set:{label}=tok-new"));
            let guard_read = ops.iter().rposition(|op| op == "get_authoritative");
            assert!(
                wrote_new.is_some() && guard_read.is_some() && wrote_new < guard_read,
                "the guard must re-read the backend after our write: {ops:?}"
            );
            assert!(
                !ops.iter()
                    .any(|op| op == &format!("set:{label}=tok-old") || op.starts_with("delete:")),
                "the stale previous secret must not overwrite the peer: {ops:?}"
            );
        }

        #[tokio::test]
        async fn failed_pending_join_save_cleans_up_only_our_own_write() {
            // Clean rollback: nothing occupied the slot before us, so the
            // failed pending-join save deletes exactly our written secret.
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(RecordingCredentialStore::new());
            let service = service_with_store(dir.path(), &store);
            block_pending_join_save(&service);
            let reference = pending_join_credential_reference("req-clean");

            let error = service
                .persist_join_outcome(
                    "https://127.0.0.1:3210".to_string(),
                    "test-ca".to_string(),
                    "device",
                    new_join_credentials(),
                    pending_receipt("req-clean"),
                )
                .await
                .expect_err("pending join metadata save must fail");

            assert!(!error.contains("删除本次新写入凭据失败"), "{error}");
            assert_eq!(store.get_authoritative(&reference).unwrap(), None);
            assert!(service.pending_joins().is_empty());

            // Peer moved the slot after our write: the Absent arm's delete must
            // not remove the peer's value.
            let dir_peer = tempfile::tempdir().unwrap();
            let peer_store = Arc::new(RecordingCredentialStore::new());
            let peer_service = service_with_store(dir_peer.path(), &peer_store);
            block_pending_join_save(&peer_service);
            let peer_label = reference_label(&reference);
            peer_store.arm_peer_commit_after_set(&peer_label, "{\"peer\":true}");

            let error = peer_service
                .persist_join_outcome(
                    "https://127.0.0.1:3210".to_string(),
                    "test-ca".to_string(),
                    "device",
                    new_join_credentials(),
                    pending_receipt("req-clean"),
                )
                .await
                .expect_err("pending join metadata save must fail");

            assert!(!error.contains("删除本次新写入凭据失败"), "{error}");
            assert_eq!(
                peer_store.get_authoritative(&reference).unwrap().as_deref(),
                Some("{\"peer\":true}"),
                "a peer's pending-join secret must survive our failed cleanup"
            );
            assert!(
                !peer_store.ops().iter().any(|op| op.starts_with("delete:")),
                "peer guard must skip the delete: {:?}",
                peer_store.ops()
            );
        }

        #[test]
        fn pending_join_secrets_distinguishes_unreachable_miss_from_absent() {
            let dir = tempfile::tempdir().unwrap();
            let present_store = Arc::new(RecordingCredentialStore::new());
            let present_service = service_with_store(dir.path(), &present_store);
            present_service
                .credentials
                .set(
                    &pending_join_credential_reference("req-present"),
                    "{\"device_token\":\"d\",\"claim_secret\":\"c\"}",
                )
                .unwrap();

            let missing_err = present_service
                .pending_join_secrets("req-missing")
                .unwrap_err();
            assert!(missing_err.contains("取消后重新申请"), "{missing_err}");

            let unreachable_store = Arc::new(RecordingCredentialStore::new());
            unreachable_store.set_keyring_unreachable();
            let unreachable_service = service_with_store(dir.path(), &unreachable_store);
            let unreachable_err = unreachable_service
                .pending_join_secrets("req-unreachable")
                .unwrap_err();

            assert!(
                unreachable_err.contains("系统凭据库不可达，无法读取加入申请的本机凭据"),
                "{unreachable_err}"
            );
            assert!(
                !unreachable_err.contains("取消后重新申请"),
                "an unreachable miss must not advise cancelling a join whose credential may exist: {unreachable_err}"
            );
            let ops = unreachable_store.ops();
            assert!(ops.iter().any(|op| op == "get"), "{ops:?}");
            assert!(
                !ops.iter().any(|op| op == "get_authoritative"),
                "the 2s-poll read path must stay on the cached lane: {ops:?}"
            );
        }

        #[test]
        fn credential_restore_failure_message_names_each_failure_kind() {
            let peer_check = credential_restore_failure_message(
                CredentialRestoreFailure::PeerCheck("read-detail".to_string()),
            );
            let restore = credential_restore_failure_message(CredentialRestoreFailure::Restore(
                "set-detail".to_string(),
            ));
            let delete = credential_restore_failure_message(CredentialRestoreFailure::Delete(
                "del-detail".to_string(),
            ));

            assert_ne!(peer_check, restore);
            assert_ne!(restore, delete);
            assert_ne!(peer_check, delete);
            assert!(peer_check.contains("校验当前凭据失败"), "{peer_check}");
            assert!(peer_check.contains("已跳过回滚"), "{peer_check}");
            assert!(peer_check.contains("read-detail"), "{peer_check}");
            assert!(restore.contains("恢复原有凭据失败"), "{restore}");
            assert!(restore.contains("set-detail"), "{restore}");
            assert!(!restore.contains("已跳过回滚"), "{restore}");
            assert!(delete.contains("删除本次新写入凭据失败"), "{delete}");
            assert!(delete.contains("del-detail"), "{delete}");
            assert!(!delete.contains("恢复原有凭据"), "{delete}");
        }
    }
}
