use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};

use crate::client::normalize_endpoint;
use crate::model::*;
use crate::parser::parse_document;
use crate::store::{DeviceMutationError, DocumentIndexUpdate, RestoreDocumentOutcome, Store};
use crate::tls::TlsIdentity;
use crate::{
    Embedder, MAX_UPLOAD_BYTES, MAX_VECTOR_DIMENSIONS, chunk_text, random_secret, sha256_hex,
};

pub const MODEL_NAME: &str = "bge-m3";

/// 模型装载失败后的负缓存窗口:窗口内的后续调用直接复用缓存错误,防止损坏/
/// 缺失的模型被并发调用逐个重读 568MB ONNX;窗口过后恢复按需重试。管理员
/// download_model 成功会立即使 ready() 为真,经由闸门顶部的 ready() 短路,
/// 不受本窗口拖延。
const MODEL_LOAD_FAILURE_TTL: Duration = Duration::from_secs(30);
const CHUNK_CHARS: usize = 600;
const CHUNK_OVERLAP: usize = 90;
const EMBED_BATCH: usize = 32;
// Bound parsed/indexed text independently from the source upload. Office/PDF
// extraction can expand a compressed source substantially, and keeping the
// text, chunks and BGE-M3 vectors alive together otherwise creates a several-
// hundred-MiB peak for a single document.
const MAX_INDEX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_INDEX_CHUNKS: usize = 16_000;
const MAX_TOTAL_VECTOR_FLOATS: usize = 16 * 1024 * 1024;
const TRASH_RETENTION_SECONDS: i64 = 30 * 24 * 60 * 60;
const TRASH_CLEANUP_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const JOIN_REQUEST_RATE_WINDOW: Duration = Duration::from_secs(60);
const JOIN_REQUEST_PER_SOURCE_LIMIT: usize = 6;
const JOIN_REQUEST_GLOBAL_LIMIT: usize = 300;
const JOIN_CLAIM_PER_SOURCE_LIMIT: usize = 120;
const JOIN_CLAIM_GLOBAL_LIMIT: usize = 2_000;
pub(crate) const MAX_SEARCH_COLLECTIONS: usize = 200;
const DEFAULT_SHARE_HOURS: u64 = 24;
const MAX_SHARE_HOURS: u64 = 7 * 24;
const JOIN_REQUEST_RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;
const HOST_OWNER_DEVICE_META: &str = "host_owner_device_id";

pub struct ServiceBoot {
    pub service: Arc<KnowledgeService>,
    // 持有到服务进程退出，让裸二进制的备份/恢复路径能感知服务正在运行。
    _data_dir_lock: crate::KnowledgeDataDirLock,
}

pub struct KnowledgeService {
    documents_dir: PathBuf,
    model_dir: PathBuf,
    server_id: String,
    tls: TlsIdentity,
    store: Store,
    embedder: RwLock<Option<Arc<Embedder>>>,
    model_error: RwLock<Option<String>>,
    model_downloading: AtomicBool,
    /// 首次用到(检索/索引/宿主触发)时的模型装载门:Pending 等待单次装载,
    /// Loaded 已就绪,Failed(时刻) 在负缓存窗口内复用错误、窗口过后重试。
    /// boot 不再同步加载 568MB ONNX,服务秒级起监听,模型按需进内存。
    model_load_state: tokio::sync::Mutex<ModelLoadState>,
    join_request_rate: Mutex<AttemptRate>,
    join_claim_rate: Mutex<AttemptRate>,
    indexing: tokio::sync::Mutex<()>,
    search_slots: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelLoadState {
    Pending,
    Loaded,
    /// 装载失败 + 失败时刻(负缓存窗口见 MODEL_LOAD_FAILURE_TTL)。
    Failed(Instant),
}

#[derive(Default)]
struct AttemptRate {
    global: VecDeque<Instant>,
    by_source: HashMap<IpAddr, VecDeque<Instant>>,
}

enum RateDecision {
    Allowed,
    SourceLimited,
    GlobalLimited,
}

// 桩构建的统一下载拒绝文案：begin_model_download（宿主服务端闸）与
// download_model（公开 API 直连的防御纵深闸）共用同一语义与文案。能力位
// 作参数（与桌面端 local_embed_download_refusal 同形），宿主即可在两个
// 方向上执行闸语义，而不是只靠 loongarch64 目标的编译期检查。
// 文案遵循 CONTRIBUTING 的诊断语言约定（英文），并刻意区别于 embedding
// 桩常量（409 下载拒绝 ≠ 503 装载不可用，is_local_embed_unavailable 只
// 认后者）。
fn local_embed_download_refusal(supported: bool) -> Option<String> {
    (!supported).then(|| {
        "local embedding model download is unavailable on this platform (no embedding \
         runtime artifacts for this architecture)"
            .to_string()
    })
}

fn check_attempt_rate(
    rate: &Mutex<AttemptRate>,
    source: IpAddr,
    window: Duration,
    per_source_limit: usize,
    global_limit: usize,
) -> RateDecision {
    let now = Instant::now();
    let cutoff = now - window;
    let mut rate = rate.lock();
    while rate.global.front().is_some_and(|seen| *seen <= cutoff) {
        rate.global.pop_front();
    }
    rate.by_source.retain(|_, attempts| {
        while attempts.front().is_some_and(|seen| *seen <= cutoff) {
            attempts.pop_front();
        }
        !attempts.is_empty()
    });
    if rate.global.len() >= global_limit {
        return RateDecision::GlobalLimited;
    }
    let source_attempts = rate.by_source.entry(source).or_default();
    if source_attempts.len() >= per_source_limit {
        return RateDecision::SourceLimited;
    }
    source_attempts.push_back(now);
    rate.global.push_back(now);
    RateDecision::Allowed
}

impl KnowledgeService {
    pub fn boot(data_dir: PathBuf, model_dir: Option<PathBuf>) -> Result<ServiceBoot, String> {
        let data_dir_lock = crate::try_lock_knowledge_data_dir(&data_dir)?;
        crate::backup::recover_interrupted_restore(&data_dir)?;
        std::fs::create_dir_all(&data_dir).map_err(|error| error.to_string())?;
        let tls = crate::tls::ensure_tls_identity(&data_dir)?;
        let documents_dir = data_dir.join("documents");
        std::fs::create_dir_all(&documents_dir).map_err(|error| error.to_string())?;
        let model_dir = model_dir.unwrap_or_else(|| data_dir.join("models").join(MODEL_NAME));
        let store =
            Store::open(&data_dir.join("knowledge.db")).map_err(|error| error.to_string())?;
        if store
            .meta("server_id")
            .map_err(|error| error.to_string())?
            .is_none()
        {
            store
                .set_meta("server_id", &random_secret(18))
                .map_err(|error| error.to_string())?;
        }
        let server_id = store
            .meta("server_id")
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "共享知识库服务身份缺失".to_string())?;
        if store
            .meta("server_name")
            .map_err(|error| error.to_string())?
            .is_none()
        {
            store
                .set_meta("server_name", "PINVOU Knowledge")
                .map_err(|error| error.to_string())?;
        }
        if store
            .meta("server_identity")
            .map_err(|error| error.to_string())?
            .is_none()
        {
            store
                .set_meta("server_identity", &random_secret(32))
                .map_err(|error| error.to_string())?;
        }
        // v2 is claimed by the host PINVOU through an Owner device credential.
        // Remove obsolete Web-console and abandoned quick-join credentials during migration.
        let _ = std::fs::remove_file(data_dir.join("initialization.key"));
        for key in [
            "initialization_key_hash",
            "owner_password",
            "lan_read_access_enabled",
        ] {
            store.delete_meta(key).map_err(|error| error.to_string())?;
        }
        let service = Arc::new(Self {
            documents_dir,
            model_dir,
            server_id,
            tls,
            store,
            embedder: RwLock::new(None),
            model_error: RwLock::new(None),
            model_downloading: AtomicBool::new(false),
            model_load_state: tokio::sync::Mutex::new(ModelLoadState::Pending),
            join_request_rate: Mutex::new(AttemptRate::default()),
            join_claim_rate: Mutex::new(AttemptRate::default()),
            indexing: tokio::sync::Mutex::new(()),
            search_slots: Arc::new(tokio::sync::Semaphore::new(search_parallelism())),
        });
        service.purge_expired_trash_at(chrono::Utc::now().timestamp())?;
        // 模型懒装载(服务秒级起监听,568MB ONNX 首次用到才进内存):
        // boot 只做跨进程锁内的目录恢复探测,把结果记进 model_error 供状态接口
        // 反馈;真正装载走 ensure_model_loaded(检索/索引/宿主触发)。
        // 桌面端可能正在向同一 bind-mounted 目录部署模型。服务启动不能在
        // 目录替换空窗中先判定完整、随后读取到另一代或已被移动的文件。
        match crate::try_lock_knowledge_model_install(&service.model_dir) {
            Ok(_install_lock) => {
                match crate::model_download::recover_model_directory(&service.model_dir) {
                    Ok(warning) => {
                        if let Some(warning) = warning {
                            eprintln!("[knowledge] {warning}");
                        }
                        if !service.model_directory_complete() {
                            // 目录不完整不是错误:下载完成前全文检索/共享照常工作,
                            // info.model_present=false 会如实告知挂载方。
                            eprintln!(
                                "[knowledge] model directory incomplete; embedding loads after download"
                            );
                        }
                    }
                    Err(error) => *service.model_error.write() = Some(error),
                }
            }
            Err(error) => {
                // 锁冲突不阻止服务和全文检索启动；模型安装完成后再次点击下载
                // 会在锁内走磁盘快路径并加载已部署的模型。
                *service.model_error.write() = Some(error);
            }
        }
        Ok(ServiceBoot {
            service,
            _data_dir_lock: data_dir_lock,
        })
    }

    pub fn tls_identity(&self) -> &TlsIdentity {
        &self.tls
    }

    /// Keep enforcing the 30-day trash retention while a long-lived host service runs.
    /// Boot performs the first cleanup; this loop handles entries that expire afterwards.
    pub async fn run_trash_retention_loop(self: Arc<Self>) {
        let mut interval = tokio::time::interval(TRASH_CLEANUP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            interval.tick().await;
            let service = Arc::clone(&self);
            match tokio::task::spawn_blocking(move || service.purge_expired_trash()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => eprintln!("PINVOU Knowledge trash cleanup failed: {error}"),
                Err(error) => eprintln!("PINVOU Knowledge trash cleanup task failed: {error}"),
            }
        }
    }

    fn purge_expired_trash(&self) -> Result<usize, String> {
        self.purge_expired_trash_at(chrono::Utc::now().timestamp())
    }

    fn purge_expired_trash_at(&self, now: i64) -> Result<usize, String> {
        let paths = self
            .store
            .purge_expired_trash(now - TRASH_RETENTION_SECONDS)
            .map_err(|error| error.to_string())?;
        let removed = paths.len();
        self.remove_managed_sources(paths);
        Ok(removed)
    }

    pub fn server_info(&self) -> Result<ServerInfo, String> {
        Ok(ServerInfo {
            server_id: self.server_id.clone(),
            identity: self
                .store
                .meta("server_identity")
                .map_err(|error| error.to_string())?
                .unwrap_or_default(),
            name: self
                .store
                .meta("server_name")
                .map_err(|error| error.to_string())?
                .unwrap_or_else(|| "PINVOU Knowledge".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: 2,
            tls_ca: self.tls.ca_encoded.clone(),
            // initialized/model 是 2026-10 前客户端的 serde 必需字段,必须继续
            // 下发真实值(见 model.rs 的兼容说明与 wire_compat_tests)。
            initialized: self
                .store
                .list_devices()
                .map(|devices| {
                    devices
                        .iter()
                        .any(|device| device.scope.is_owner() && !device.revoked)
                })
                .unwrap_or(false),
            ready: self.ready(),
            model_present: self.model_directory_complete(),
            model: MODEL_NAME.to_string(),
        })
    }

    pub fn ready(&self) -> bool {
        self.embedder.read().is_some()
    }

    pub fn model_error(&self) -> Option<String> {
        self.model_error.read().clone()
    }

    pub fn model_status(&self) -> ModelStatus {
        ModelStatus {
            name: MODEL_NAME.to_string(),
            ready: self.ready(),
            downloading: self.model_downloading(),
            error: self.model_error(),
        }
    }

    pub fn record_model_error(&self, error: String) {
        *self.model_error.write() = Some(error);
    }

    pub fn model_downloading(&self) -> bool {
        self.model_downloading.load(Ordering::Acquire)
    }

    pub fn begin_model_download(&self) -> Result<(), String> {
        // 服务端孪生门（桌面端 = kb_model_download 的 local_embed_download_refusal）：
        // 桩构建里下载下来的模型永远无法加载，任何下载触发（含宿主服务的
        // 远端下载入口）都必须在触碰下载管线之前被拒绝。
        if let Some(error) = local_embed_download_refusal(crate::embedding::local_embed_available())
        {
            return Err(error);
        }
        self.model_downloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| "模型正在下载，请勿重复启动".to_string())?;
        *self.model_error.write() = None;
        Ok(())
    }

    pub fn finish_model_download(&self) {
        self.model_downloading.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub fn ensure_host_owner(&self, device_name: &str, token: &str) -> Result<DeviceGrant, String> {
        let device_name = normalized_required_name(device_name)?;
        if token.len() < 32 || token.chars().any(char::is_control) {
            return Err("本机所有者凭据无效".to_string());
        }
        if let Some(current) = self.authorize(token)? {
            if current.scope.is_owner() {
                return Ok(current);
            }
            return Err("此设备凭据已经用于非所有者成员".to_string());
        }
        if self
            .store
            .list_devices()
            .map_err(|error| error.to_string())?
            .iter()
            .any(|device| device.scope.is_owner() && !device.revoked)
        {
            return Err("共享知识库已经绑定主机所有者".to_string());
        }
        let device_id = random_secret(18);
        self.store
            .add_host_owner_device(
                &device_id,
                &device_name,
                &hash_secret(token),
                HOST_OWNER_DEVICE_META,
            )
            .map_err(|error| error.to_string())?;
        self.store
            .device(&device_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "创建本机所有者失败".to_string())
    }

    pub fn provision_host_owner<F>(
        &self,
        device_name: &str,
        persist_claim: F,
    ) -> Result<Option<DeviceGrant>, String>
    where
        F: FnOnce(&str, &str) -> Result<(), String>,
    {
        if self
            .store
            .list_devices()
            .map_err(|error| error.to_string())?
            .iter()
            .any(|device| device.scope.is_owner() && !device.revoked)
        {
            return Ok(None);
        }
        let device_name = normalized_required_name(device_name)?;
        let token = random_secret(32);
        let device_id = random_secret(18);
        // Persist the one-time claim before committing its token hash. A crash
        // can then leave only a harmless stale claim, which the next boot
        // overwrites, but can never leave an active Owner whose token was lost.
        persist_claim(&device_id, &token)?;
        self.store
            .add_host_owner_device(
                &device_id,
                &device_name,
                &hash_secret(&token),
                HOST_OWNER_DEVICE_META,
            )
            .map_err(|error| error.to_string())?;
        self.store
            .device(&device_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "创建本机所有者失败".to_string())
            .map(Some)
    }

    pub fn recover_host_owner<F>(
        &self,
        device_name: &str,
        persist_claim: F,
    ) -> Result<DeviceGrant, String>
    where
        F: FnOnce(&str, &str) -> Result<(), String>,
    {
        let device_name = normalized_required_name(device_name)?;
        let existing_id = match self
            .store
            .meta(HOST_OWNER_DEVICE_META)
            .map_err(|error| error.to_string())?
        {
            Some(device_id)
                if self
                    .store
                    .device(&device_id)
                    .map_err(|error| error.to_string())?
                    .is_some() =>
            {
                Some(device_id)
            }
            _ => None,
        };
        let device_id = existing_id.unwrap_or_else(|| random_secret(18));
        let token = random_secret(32);
        // Persist the claim before invalidating the old token. If recovery is
        // interrupted between these steps, rerunning it safely replaces the
        // stale claim and no unrecorded credential becomes authoritative.
        persist_claim(&device_id, &token)?;
        self.store
            .recover_host_owner_device(
                &device_id,
                &device_name,
                &hash_secret(&token),
                HOST_OWNER_DEVICE_META,
            )
            .map_err(|error| error.to_string())?;
        self.store
            .device(&device_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "恢复本机所有者失败".to_string())
    }

    #[cfg(test)]
    pub fn set_owner_device(&self, device_id: &str, owner: bool) -> Result<DeviceGrant, String> {
        Self::set_owner_device_in_store(&self.store, device_id, owner)
    }

    pub fn is_host_owner_device(&self, device_id: &str) -> Result<bool, String> {
        Ok(self
            .store
            .meta(HOST_OWNER_DEVICE_META)
            .map_err(|error| error.to_string())?
            .as_deref()
            == Some(device_id))
    }

    pub fn set_owner_device_in_data_dir(
        data_dir: &Path,
        device_id: &str,
        owner: bool,
    ) -> Result<DeviceGrant, String> {
        let store =
            Store::open(&data_dir.join("knowledge.db")).map_err(|error| error.to_string())?;
        Self::set_owner_device_in_store(&store, device_id, owner)
    }

    fn set_owner_device_in_store(
        store: &Store,
        device_id: &str,
        owner: bool,
    ) -> Result<DeviceGrant, String> {
        store
            .set_owner_role(device_id, owner, HOST_OWNER_DEVICE_META)
            .map_err(|error| match error {
                DeviceMutationError::NotFound => "成员设备不存在".to_string(),
                DeviceMutationError::HostOwnerProtected => "不能修改主机所有者设备".to_string(),
                DeviceMutationError::Revoked => "请先恢复该成员设备".to_string(),
                other => other.to_string(),
            })
    }

    pub fn create_share(&self, request: ShareCreateRequest) -> Result<ShareCreated, String> {
        let mut endpoints = Vec::new();
        for endpoint in request.endpoints {
            let endpoint = normalize_endpoint(&endpoint)?;
            if !endpoint.starts_with("https://") {
                return Err("分享地址必须使用 HTTPS".to_string());
            }
            if !is_private_share_endpoint(&endpoint) {
                return Err("分享地址必须是局域网或 Tailnet 中可达的私网地址".to_string());
            }
            if !endpoints.contains(&endpoint) {
                endpoints.push(endpoint);
            }
        }
        if endpoints.is_empty() || endpoints.len() > 8 {
            return Err("分享连接需要包含 1 至 8 个服务地址".to_string());
        }
        let share_id = random_secret(12);
        let secret = random_secret(32);
        let expires_at = chrono::Utc::now().timestamp()
            + request
                .expires_in_hours
                .unwrap_or(DEFAULT_SHARE_HOURS)
                .clamp(1, MAX_SHARE_HOURS) as i64
                * 60
                * 60;
        self.store
            .create_share(
                &share_id,
                &hash_secret(&secret),
                &endpoints,
                request.auto_approve_read,
                expires_at,
            )
            .map_err(|error| error.to_string())?;
        let info = self.server_info()?;
        let mut share =
            url::Url::parse("pinvou-knowledge://share").map_err(|error| error.to_string())?;
        {
            let mut query = share.query_pairs_mut();
            query
                .append_pair("server", &info.server_id)
                .append_pair("identity", &info.identity)
                .append_pair("ca", &info.tls_ca)
                .append_pair("share", &secret);
            for endpoint in endpoints {
                query.append_pair("endpoint", &endpoint);
            }
        }
        Ok(ShareCreated {
            share_id,
            share: share.to_string(),
            expires_at,
            auto_approve_read: request.auto_approve_read,
        })
    }

    pub fn list_shares(&self) -> Result<Vec<ShareRecord>, String> {
        self.store.list_shares().map_err(|error| error.to_string())
    }

    pub fn stop_share(&self, id: &str) -> Result<ShareRecord, String> {
        self.store
            .stop_share(id)
            .map_err(|_| "分享连接不存在或已经停止".to_string())
    }

    pub fn submit_join_request(
        &self,
        source: IpAddr,
        request: JoinRequestCreate,
    ) -> Result<JoinRequestReceipt, String> {
        self.check_join_request_rate(source)?;
        let device_name = normalized_required_name(&request.device_name)?;
        if request.device_token_hash.len() != 64
            || !request
                .device_token_hash
                .bytes()
                .all(|value| value.is_ascii_hexdigit())
        {
            return Err("设备凭据摘要无效".to_string());
        }
        if request.claim_secret.len() < 32
            || request.claim_secret.len() > 256
            || request.claim_secret.chars().any(char::is_control)
        {
            return Err("申请凭据无效".to_string());
        }
        let request_id = random_secret(18);
        let device_id = random_secret(18);
        let expires_at = chrono::Utc::now().timestamp() + JOIN_REQUEST_RETENTION_SECONDS;
        let join_request = self
            .store
            .create_join_request(
                &request_id,
                &hash_secret(&request.claim_secret),
                &device_name,
                &device_id,
                &request.device_token_hash.to_ascii_lowercase(),
                request.share_secret.as_deref().map(hash_secret).as_deref(),
                expires_at,
            )
            .map_err(|_| "分享连接无效、已停止或已过期".to_string())?;
        Ok(JoinRequestReceipt {
            request: join_request,
            server: self.server_info()?,
        })
    }

    pub fn claim_join_request(
        &self,
        id: &str,
        claim_secret: &str,
    ) -> Result<JoinRequestReceipt, String> {
        let request = self
            .store
            .join_request_by_claim(id, &hash_secret(claim_secret))
            .map_err(|_| "加入申请不存在或申请凭据无效".to_string())?;
        Ok(JoinRequestReceipt {
            request,
            server: self.server_info()?,
        })
    }

    pub fn cancel_join_request(
        &self,
        id: &str,
        claim_secret: &str,
    ) -> Result<JoinRequestRecord, String> {
        self.store
            .cancel_join_request(id, &hash_secret(claim_secret))
            .map_err(|_| "加入申请不存在或已经处理".to_string())
    }

    pub fn list_join_requests(
        &self,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<JoinRequestRecord>, String> {
        self.store
            .list_join_requests(limit, offset)
            .map_err(|error| error.to_string())
    }

    pub fn approve_join_request(
        &self,
        id: &str,
        scope: AccessScope,
    ) -> Result<JoinRequestRecord, String> {
        if scope.is_owner() {
            return Err("所有者设备只能由共享知识库主机从成员列表提升".to_string());
        }
        self.store
            .approve_join_request(id, scope)
            .map_err(|_| "加入申请不存在、已过期或已经处理".to_string())
    }

    pub fn reject_join_request(&self, id: &str) -> Result<JoinRequestRecord, String> {
        self.store
            .reject_join_request(id)
            .map_err(|_| "加入申请不存在或已经处理".to_string())
    }

    fn check_join_request_rate(&self, source: IpAddr) -> Result<(), String> {
        match check_attempt_rate(
            &self.join_request_rate,
            source,
            JOIN_REQUEST_RATE_WINDOW,
            JOIN_REQUEST_PER_SOURCE_LIMIT,
            JOIN_REQUEST_GLOBAL_LIMIT,
        ) {
            RateDecision::GlobalLimited => {
                return Err("加入申请过多，请稍后重试".to_string());
            }
            RateDecision::SourceLimited => {
                return Err("此设备申请过于频繁，请稍后重试".to_string());
            }
            RateDecision::Allowed => {}
        }
        Ok(())
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn check_join_claim_rate(&self, source: IpAddr) -> Result<(), String> {
        match check_attempt_rate(
            &self.join_claim_rate,
            source,
            JOIN_REQUEST_RATE_WINDOW,
            JOIN_CLAIM_PER_SOURCE_LIMIT,
            JOIN_CLAIM_GLOBAL_LIMIT,
        ) {
            RateDecision::GlobalLimited => {
                return Err("加入状态查询过多，请稍后重试".to_string());
            }
            RateDecision::SourceLimited => {
                return Err("此设备查询加入状态过于频繁，请稍后重试".to_string());
            }
            RateDecision::Allowed => {}
        }
        Ok(())
    }

    pub fn authorize(&self, token: &str) -> Result<Option<DeviceGrant>, String> {
        if token.is_empty() {
            return Ok(None);
        }
        self.store
            .authorize_token(&hash_secret(token))
            .map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub fn list_devices(&self) -> Result<Vec<DeviceGrant>, String> {
        self.store.list_devices().map_err(|error| error.to_string())
    }

    pub fn list_devices_page(
        &self,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<DeviceGrant>, String> {
        self.store
            .list_devices_page(limit, offset)
            .map_err(|error| error.to_string())
    }

    pub fn update_device(
        &self,
        id: &str,
        request: UpdateDeviceRequest,
    ) -> Result<DeviceGrant, DeviceMutationError> {
        self.store
            .update_device(id, request.name.as_deref(), request.scope, request.revoked)
    }

    pub fn delete_device(&self, id: &str) -> Result<(), DeviceMutationError> {
        self.store.delete_device(id)
    }

    pub fn collections(&self, include_deleted: bool) -> Result<Vec<Collection>, String> {
        self.store
            .list_collections(include_deleted)
            .map_err(|error| error.to_string())
    }

    pub fn trashed_collections_page(
        &self,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<Collection>, String> {
        self.store
            .list_trashed_collections_page(limit, offset)
            .map_err(|error| error.to_string())
    }

    pub fn trashed_documents_page(
        &self,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<TrashedDocument>, String> {
        self.store
            .list_trashed_documents_page(limit, offset)
            .map_err(|error| error.to_string())
    }

    pub fn create_collection(
        &self,
        request: CreateCollectionRequest,
    ) -> Result<Collection, String> {
        let name = normalized_name(&request.name, "知识集")?;
        self.store
            .create_collection(&name, request.description.as_deref())
            .map_err(|error| error.to_string())
    }

    pub fn update_collection(
        &self,
        id: i64,
        request: CreateCollectionRequest,
    ) -> Result<Collection, String> {
        let name = normalized_name(&request.name, "知识集")?;
        self.store
            .update_collection(id, &name, request.description.as_deref())
            .map_err(rename_error_message)
    }

    pub fn trash_collection(&self, id: i64) -> Result<(), String> {
        self.store
            .trash_collection(id)
            .map_err(|_| "知识集不存在或已删除".to_string())
    }

    pub fn restore_collection(self: &Arc<Self>, id: i64) -> Result<(), String> {
        self.store
            .restore_collection(id)
            .map_err(|_| "回收站中未找到该知识集".to_string())?;
        self.requeue_pending_indexing();
        Ok(())
    }

    pub fn permanently_delete_collection(&self, id: i64) -> Result<(), String> {
        let paths = self
            .store
            .permanently_delete_collection(id)
            .map_err(|_| "回收站中未找到该知识集".to_string())?;
        self.remove_managed_sources(paths);
        Ok(())
    }

    pub fn documents_page(
        &self,
        collection_id: i64,
        include_deleted: bool,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<Document>, String> {
        self.store
            .list_documents_page(collection_id, include_deleted, limit, offset)
            .map_err(|error| error.to_string())
    }

    pub fn document_statuses(&self, mut ids: Vec<i64>) -> Result<Vec<Document>, String> {
        ids.sort_unstable();
        ids.dedup();
        if ids.len() > 500 {
            return Err("单次最多查询 500 份文档状态".to_string());
        }
        self.store
            .documents_by_ids(&ids)
            .map_err(|error| error.to_string())
    }

    pub async fn upload_document(
        self: &Arc<Self>,
        collection_id: i64,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<Document, String> {
        if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
            return Err(format!(
                "文件必须小于 {} MiB",
                MAX_UPLOAD_BYTES / 1024 / 1024
            ));
        }
        let filename = safe_filename(filename)?;
        let sha256 = sha256_hex(&bytes);
        let relative = PathBuf::from(random_secret(18)).join(&filename);
        let absolute = self.documents_dir.join(&relative);
        write_atomic(&absolute, &bytes)?;
        let ext = Path::new(&filename)
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase);
        let (mut document, created) = match self.store.insert_document_if_new(
            collection_id,
            &filename,
            ext.as_deref(),
            &relative.to_string_lossy(),
            bytes.len() as i64,
            &sha256,
        ) {
            Ok(document) => document,
            Err(error) => {
                let _ = std::fs::remove_file(&absolute);
                let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
                return Err(error.to_string());
            }
        };
        if !created {
            let _ = std::fs::remove_file(&absolute);
            let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
            document.already_exists = true;
            return Ok(document);
        }
        // A successful upload means the managed source is durable. Index in the
        // background so a slow parser/model cannot make the client time out and
        // retry an upload that the server already committed. With lazy model load
        // the upload is a first-use trigger: ensure the model, then index; a
        // failed ensure marks the row failed (the boot backlog requeues failed
        // rows) instead of leaving it pending forever with no visible reason.
        {
            let background = Arc::clone(self);
            let document_id = document.id;
            tokio::spawn(async move {
                background.index_after_model_load(document_id).await;
            });
        }
        self.store
            .document(document.id, false)
            .map_err(|error| error.to_string())?
            .map(|stored| stored.document)
            .ok_or_else(|| "文档保存后不可见".to_string())
    }

    pub async fn replace_document(
        self: &Arc<Self>,
        document_id: i64,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<Document, String> {
        // 与上传同口径:替换文档重建索引也依赖嵌入向量,懒装载语义下它是
        // 首用触发点,先 ensure 再进索引重建。
        self.ensure_model_loaded().await?;
        if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
            return Err(format!(
                "文件必须小于 {} MiB",
                MAX_UPLOAD_BYTES / 1024 / 1024
            ));
        }
        let _indexing = self.indexing.lock().await;
        let service = Arc::clone(self);
        let filename = filename.to_string();
        tokio::task::spawn_blocking(move || {
            service.replace_document_blocking(document_id, &filename, bytes)
        })
        .await
        .map_err(|error| format!("文档更新任务异常结束：{error}"))?
    }

    fn replace_document_blocking(
        &self,
        document_id: i64,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<Document, String> {
        let current = self
            .store
            .document(document_id, false)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "文档不存在或已删除".to_string())?;
        let filename = safe_filename(filename)?;
        let relative = PathBuf::from(random_secret(18)).join(&filename);
        let absolute = self.documents_dir.join(&relative);
        write_atomic(&absolute, &bytes)?;
        let (chunks, warnings) = match prepare_chunks_from_file(&absolute) {
            Ok(value) => value,
            Err(error) => {
                let _ = std::fs::remove_file(&absolute);
                // Matches the other failure branches below: the randomly named
                // staging directory must be cleaned up too, or every replace
                // whose parse fails leaves an empty shell in documents_dir.
                let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
                return Err(error);
            }
        };
        // Replace completeness gate (fail closed): when the new file parses
        // only partially while the old document carries a complete index,
        // refuse to overwrite the complete index with a partial one, which
        // would silently shrink the searchable scope. When the old document
        // has no index to begin with (failed/pending) or is itself a partial
        // index, the partial new index is still an improvement, so allow it
        // (warnings surface with the persisted record). The rejection message
        // carries the parse warnings themselves (truncated at creation, so
        // bounded in size): they are the user's direct evidence for repairing
        // the file, and this error is passed through verbatim to the client
        // UI.
        if !warnings.is_empty()
            && current.document.status == "ready"
            && current.document.parse_warnings.is_empty()
        {
            let _ = std::fs::remove_file(&absolute);
            let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
            return Err(format!(
                "the replacement file only partially parsed ({}) and would downgrade the \
                 complete index to a partial one; the existing index was kept — fix the \
                 file and retry",
                warnings.join("; ")
            ));
        }
        let vectors = match self.embed_chunks(&chunks) {
            Ok(value) => value,
            Err(error) => {
                let _ = std::fs::remove_file(&absolute);
                let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
                return Err(error);
            }
        };
        let ext = Path::new(&filename)
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase);
        if let Err(error) = self.store.replace_document_index(
            document_id,
            DocumentIndexUpdate {
                name: &filename,
                ext: ext.as_deref(),
                storage_path: &relative.to_string_lossy(),
                size: bytes.len() as i64,
                sha256: &sha256_hex(&bytes),
                chunks: &chunks,
                vectors: &vectors,
                warnings: &warnings,
            },
        ) {
            let _ = std::fs::remove_file(&absolute);
            let _ = std::fs::remove_dir(absolute.parent().unwrap_or(&self.documents_dir));
            return Err(error.to_string());
        }
        let old = self.documents_dir.join(current.storage_path);
        if old != absolute {
            let _ = std::fs::remove_file(old);
        }
        self.store
            .document(document_id, false)
            .map_err(|error| error.to_string())?
            .map(|stored| stored.document)
            .ok_or_else(|| "文档更新后不可见".to_string())
    }

    pub async fn index_document(self: &Arc<Self>, document_id: i64) -> Result<(), String> {
        let _indexing = self.indexing.lock().await;
        let service = Arc::clone(self);
        let result =
            tokio::task::spawn_blocking(move || service.index_document_blocking(document_id)).await;
        match result {
            Ok(result) => result,
            Err(error) => {
                let message = format!("索引任务异常结束：{error}");
                let _ = self.store.mark_document_failed(document_id, &message);
                Err(message)
            }
        }
    }

    /// Background tail of `upload_document`: ensure the model, then index.
    /// A failed ensure must write the failure back to the row — on stub
    /// builds (`local_embed_available() == false`) it is deterministic and
    /// permanent, and an eternal `pending` row gives the owner no visible
    /// reason. `failed` rows stay retryable: the boot backlog requeue
    /// selects `status IN ('pending','failed')`.
    async fn index_after_model_load(self: &Arc<Self>, document_id: i64) {
        match self.ensure_model_loaded().await {
            Ok(()) => {
                let _ = self.index_document(document_id).await;
            }
            Err(error) => {
                let _ = self.store.mark_document_failed(document_id, &error);
            }
        }
    }

    fn index_document_blocking(&self, document_id: i64) -> Result<(), String> {
        if !self.ready() {
            return Ok(());
        }
        let stored = self
            .store
            .document(document_id, false)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "文档不存在或已删除".to_string())?;
        if stored.document.status == "ready" {
            return Ok(());
        }
        let absolute = self.documents_dir.join(&stored.storage_path);
        let (chunks, warnings) = match prepare_chunks_from_file(&absolute) {
            Ok(value) => value,
            Err(error) => {
                self.store
                    .mark_document_failed(document_id, &error)
                    .map_err(|db_error| db_error.to_string())?;
                return Err(error);
            }
        };
        let vectors = match self.embed_chunks(&chunks) {
            Ok(value) => value,
            Err(error) => {
                self.store
                    .mark_document_failed(document_id, &error)
                    .map_err(|db_error| db_error.to_string())?;
                return Err(error);
            }
        };
        if let Err(error) = self.store.replace_document_index(
            document_id,
            DocumentIndexUpdate {
                name: &stored.document.name,
                ext: stored.document.ext.as_deref(),
                storage_path: &stored.storage_path,
                size: stored.document.size,
                sha256: &stored.document.sha256,
                chunks: &chunks,
                vectors: &vectors,
                warnings: &warnings,
            },
        ) {
            let message = format!("索引落库失败：{error}");
            let _ = self.store.mark_document_failed(document_id, &message);
            return Err(message);
        }
        Ok(())
    }

    /// Parse and chunk (without embedding). Warnings (e.g. a skipped
    /// worksheet) come back together with the chunks, for ready-with-warning
    /// persistence and the replace completeness gate.
    fn embed_chunks(&self, chunks: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let embedder = self
            .embedder
            .read()
            .clone()
            .ok_or_else(|| "embedding 模型未就绪".to_string())?;
        let mut vectors = Vec::with_capacity(chunks.len());
        let mut total_vector_floats = 0usize;
        for batch in chunks.chunks(EMBED_BATCH) {
            let embedded = embedder.embed(batch)?;
            if embedded.len() != batch.len() {
                return Err("embedding 返回的向量数量不完整".to_string());
            }
            validate_vectors(&embedded)?;
            total_vector_floats =
                total_vector_floats.saturating_add(embedded.iter().map(Vec::len).sum::<usize>());
            if total_vector_floats > MAX_TOTAL_VECTOR_FLOATS {
                return Err("文档 embedding 向量总量超过 64 MiB 索引上限".to_string());
            }
            vectors.extend(embedded);
        }
        if vectors.len() != chunks.len() {
            return Err("embedding 返回的向量数量不完整".to_string());
        }
        Ok(vectors)
    }

    pub fn trash_document(&self, id: i64) -> Result<(), String> {
        self.store
            .trash_document(id)
            .map_err(|_| "文档不存在或已删除".to_string())
    }

    pub fn restore_document(self: &Arc<Self>, id: i64) -> Result<(), String> {
        match self.store.restore_document(id) {
            Ok(RestoreDocumentOutcome::Restored) => {}
            Ok(RestoreDocumentOutcome::DuplicateActive { .. }) => {
                return Err(
                    "知识集中已存在相同内容的文档，无法恢复此副本；可永久删除回收站中的副本"
                        .to_string(),
                );
            }
            Err(_) => {
                return Err("回收站中未找到该文档，或所属知识集仍在回收站".to_string());
            }
        }
        self.requeue_pending_indexing();
        Ok(())
    }

    pub fn permanently_delete_document(&self, id: i64) -> Result<(), String> {
        let path = self
            .store
            .permanently_delete_document(id)
            .map_err(|_| "回收站中未找到该文档，或所属知识集仍在回收站".to_string())?;
        self.remove_managed_sources([path]);
        Ok(())
    }

    /// Remove managed source files whose relative paths were read back from
    /// document storage. The stored path is untrusted input: every deletion
    /// target is canonicalized first and must still resolve inside
    /// `documents_dir`, so a managed directory replaced by a symlink cannot
    /// redirect the deletion outside it (canonicalize + starts_with is also
    /// the remediation shape CodeQL rust/path-injection recognizes). A target
    /// that no longer exists fails canonicalization and is already gone.
    fn remove_managed_sources(&self, paths: impl IntoIterator<Item = String>) {
        let Ok(root) = std::fs::canonicalize(&self.documents_dir) else {
            return;
        };
        for storage_path in paths {
            let Some(relative) = crate::managed_relative_path(&storage_path) else {
                continue;
            };
            let absolute = self.documents_dir.join(relative);
            if let Ok(canonical) = absolute.canonicalize()
                && canonical.starts_with(&root)
            {
                let _ = std::fs::remove_file(&canonical);
            }
            if let Some(parent) = absolute.parent()
                && parent != self.documents_dir
                && let Ok(canonical_parent) = parent.canonicalize()
                && canonical_parent != root
                && canonical_parent.starts_with(&root)
            {
                let _ = std::fs::remove_dir(&canonical_parent);
            }
        }
    }

    fn requeue_pending_indexing(self: &Arc<Self>) {
        // 恢复的文档需要重索引。懒装载语义下 pending 索引本身就是首用触发点,
        // 与上传同口径直接消化积压(index_pending_documents 空积压先短路,
        // 不会因恢复操作平白触发模型装载)。
        let service = Arc::clone(self);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = service.index_pending_documents().await;
            });
        }
    }

    /// 廉价请求校验(不依赖模型就绪):Ok(Some(空结果))= 无需模型即可应答,
    /// Ok(None)= 校验通过、需要 embedding;Err= 400。server 的 search handler
    /// 在模型装载门之前调用,保证空查询/无效请求不触发 568MB 冷装载,也不因
    /// 装载不可用把本应 200/400 的应答变成 503(对齐 boot 同步装载时代行为)。
    pub fn precheck_search(request: &SearchRequest) -> Result<Option<Vec<SearchHit>>, String> {
        if request.collection_ids.len() > MAX_SEARCH_COLLECTIONS {
            return Err(format!(
                "单次检索最多选择 {MAX_SEARCH_COLLECTIONS} 个知识集"
            ));
        }
        if request.query.trim().is_empty() {
            return Ok(Some(Vec::new()));
        }
        Ok(None)
    }

    pub fn search(&self, request: SearchRequest) -> Result<Vec<SearchHit>, String> {
        if let Some(hits) = Self::precheck_search(&request)? {
            return Ok(hits);
        }
        let query = request.query.trim();
        let embedder = self
            .embedder
            .read()
            .clone()
            .ok_or_else(|| "embedding 模型未就绪".to_string())?;
        let vector = embedder.embed_one(query)?;
        self.store
            .search(
                &request.collection_ids,
                query,
                &vector,
                request.limit.clamp(1, 50),
            )
            .map_err(|error| error.to_string())
    }

    pub async fn backfill_vector_signature_index(self: &Arc<Self>) -> Result<(), String> {
        const BATCH_SIZE: usize = 512;
        loop {
            let service = Arc::clone(self);
            let updated = tokio::task::spawn_blocking(move || {
                service
                    .store
                    .backfill_vector_signatures(BATCH_SIZE)
                    .map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| format!("向量索引迁移任务异常结束：{error}"))??;
            if updated < BATCH_SIZE {
                return Ok(());
            }
            tokio::task::yield_now().await;
        }
    }

    pub async fn acquire_search_slot(&self) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        tokio::time::timeout(
            Duration::from_secs(10),
            Arc::clone(&self.search_slots).acquire_owned(),
        )
        .await
        .map_err(|_| "检索请求较多，请稍后重试".to_string())?
        .map_err(|_| "检索服务已停止".to_string())
    }

    pub fn source_window(&self, request: SourceWindowRequest) -> Result<SourceWindow, String> {
        let stored = self
            .store
            .document(request.document_id, false)
            .map_err(|error| error.to_string())?
            .filter(|stored| stored.document.collection_id == request.collection_id)
            .ok_or_else(|| "来源不属于该知识集或已删除".to_string())?;
        let chunks = self
            .store
            .source_chunks(
                request.collection_id,
                request.document_id,
                request.start_ord,
                request.limit,
            )
            .map_err(|error| error.to_string())?;
        Ok(SourceWindow {
            document: stored.document,
            chunks,
        })
    }

    pub fn source_file(&self, document_id: i64) -> Result<(Document, PathBuf), String> {
        let stored = self
            .store
            .document(document_id, false)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "文档不存在或已删除".to_string())?;
        let path = managed_source_file(&self.documents_dir, &stored.storage_path)?;
        Ok((stored.document, path))
    }

    pub fn load_model(&self) -> Result<(), String> {
        // 桩构建里模型永远无法装载：在触碰跨进程安装锁与磁盘恢复之前就
        // 返回桩常量。否则安装锁竞争（如桌面端同时操作共享模型目录）等
        // 前置错误会替代能力缺失文案返回，HTTP 层键于桩常量的 503 映射
        // （map_document_write_error）就会把同一能力缺失读成 400。
        #[cfg(not(all(
            feature = "local-embed",
            not(all(target_os = "linux", target_arch = "loongarch64"))
        )))]
        if !crate::embedding::local_embed_available() {
            return Err(crate::embedding::local_embed_unavailable_error().to_string());
        }
        let _install_lock = crate::try_lock_knowledge_model_install(&self.model_dir)?;
        if let Some(warning) = crate::model_download::recover_model_directory(&self.model_dir)? {
            eprintln!("[knowledge] {warning}");
        }
        self.load_model_unlocked()
    }

    fn load_model_unlocked(&self) -> Result<(), String> {
        let embedder = Embedder::from_dir(&self.model_dir, MODEL_NAME)?;
        *self.embedder.write() = Some(Arc::new(embedder));
        *self.model_error.write() = None;
        Ok(())
    }

    /// 首次用到时装载模型(boot 已不再同步加载)。并发调用在状态锁上排队,
    /// 单次装载成功/失败对所有人可见;失败进入负缓存窗口(见
    /// MODEL_LOAD_FAILURE_TTL),窗口内复用缓存错误,窗口过后重试。
    /// 568MB ONNX 读盘+会话构造在内部 spawn_blocking 执行,任意执行器上下文
    /// (async handler / tokio task)都可以直接 await 本方法。
    pub async fn ensure_model_loaded(self: &Arc<Self>) -> Result<(), String> {
        if self.ready() {
            return Ok(());
        }
        let mut state = self.model_load_state.lock().await;
        match *state {
            ModelLoadState::Loaded => return Ok(()),
            ModelLoadState::Pending => {
                if self.ready() {
                    *state = ModelLoadState::Loaded;
                    return Ok(());
                }
            }
            ModelLoadState::Failed(failed_at) => {
                if self.ready() {
                    *state = ModelLoadState::Loaded;
                    return Ok(());
                }
                if failed_at.elapsed() < MODEL_LOAD_FAILURE_TTL {
                    // 负缓存窗口:直接复用缓存错误,不重读盘。排在一次失败装载
                    // 后面的并发调用在这里短路,避免逐个重读 568MB。
                    let cached = self
                        .model_error
                        .read()
                        .clone()
                        .unwrap_or_else(|| "embedding 模型装载失败".to_string());
                    return Err(cached);
                }
            }
        }
        // 窗口过后的 Failed -> 重试;Pending -> 首次装载。装载期间持锁,其余
        // 调用者排队,排到时经上面的分支短路,不会重复读盘。
        *state = ModelLoadState::Pending;
        let service = Arc::clone(self);
        let result = tokio::task::spawn_blocking(move || service.load_model()).await;
        match result {
            Ok(Ok(())) => {
                *state = ModelLoadState::Loaded;
                Ok(())
            }
            Ok(Err(error)) => {
                *state = ModelLoadState::Failed(Instant::now());
                *self.model_error.write() = Some(error.clone());
                Err(error)
            }
            Err(join_error) => {
                let error = format!("模型装载任务异常结束：{join_error}");
                *state = ModelLoadState::Failed(Instant::now());
                *self.model_error.write() = Some(error.clone());
                Err(error)
            }
        }
    }

    pub async fn index_pending_documents(self: &Arc<Self>) -> Result<(), String> {
        let pending = self
            .store
            .pending_document_ids()
            .map_err(|error| error.to_string())?;
        if pending.is_empty() {
            return Ok(());
        }
        // 有待索引文档时模型必然被需要:首请求触发装载,避免「下载完成但
        // 一直没人检索」导致 pending 永不消化。
        self.ensure_model_loaded().await?;
        for id in pending {
            let _ = self.index_document(id).await;
        }
        Ok(())
    }

    pub async fn download_model(self: &Arc<Self>) -> Result<(), String> {
        // 防御纵深：公开 API 的直连调用者不经过 begin_model_download 的闸。
        // 桩构建里同样必须在安装锁/磁盘 I/O 之前拒绝，否则会白下 568 MB 后
        // 才在 Embedder::from_dir 处失败。
        if let Some(error) = local_embed_download_refusal(crate::embedding::local_embed_available())
        {
            return Err(error);
        }
        self.download_model_with(
            crate::model_download::knowledge_model_hf_base_url_candidates,
            || async { self.load_model_unlocked() },
        )
        .await?;
        // 模型已经在跨进程锁保护下完成构造，此后索引只使用进程内 Embedder，
        // 不必继续占用安装锁阻塞桌面端读取同一份模型。
        self.index_pending_documents().await
    }

    async fn download_model_with<F, L, Fut>(
        self: &Arc<Self>,
        resolve_hf_base_urls: F,
        mut load_complete: L,
    ) -> Result<(), String>
    where
        F: FnOnce() -> Vec<String> + Send,
        L: FnMut() -> Fut + Send,
        Fut: Future<Output = Result<(), String>> + Send,
    {
        // 桌面端与共享服务端会使用同一个模型目录。必须在第一次完整性检查前
        // 获取跨进程锁，避免两端同时下载、替换目录或从替换空窗中加载模型。
        let _install_lock = crate::try_lock_knowledge_model_install(&self.model_dir)?;
        if let Some(warning) = crate::model_download::recover_model_directory(&self.model_dir)? {
            eprintln!("[knowledge] {warning}");
        }
        // The desktop client and shared host intentionally reuse one model
        // directory. The other process may have completed installation after
        // this service booted, so re-check disk before allocating/download I/O.
        if self.model_directory_complete() && load_complete().await.is_ok() {
            return Ok(());
        }
        let parent = self
            .model_dir
            .parent()
            .ok_or_else(|| "模型目录无父目录".to_string())?
            .to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|error| error.to_string())?;
        let candidate = parent.join(format!(".{MODEL_NAME}.candidate-{}", random_secret(8)));
        let result = async {
            let hf_base_urls = resolve_hf_base_urls();
            crate::model_download::download_knowledge_model_candidate(
                &candidate,
                &hf_base_urls,
                |_| {},
                || false,
            )
            .await?;
            // 候选目录必须经过真实推理模型构造验证。保留这个实例，目录换入后直接
            // 安装到服务中，避免 568 MB ONNX 在首次部署结束时被连续加载两遍。
            let candidate_embedder = Embedder::from_dir(&candidate, MODEL_NAME)?;
            let cleanup_warning =
                crate::model_download::install_model_candidate(&candidate, &self.model_dir)?;
            *self.embedder.write() = Some(Arc::new(candidate_embedder));
            *self.model_error.write() = cleanup_warning;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&candidate);
        }
        result
    }

    fn model_directory_complete(&self) -> bool {
        crate::model_download::model_directory_is_complete(&self.model_dir)
    }
}

fn hash_secret(value: &str) -> String {
    crate::sha256_hex(value.as_bytes())
}

fn normalized_name(value: &str, fallback: &str) -> Result<String, String> {
    let value = value.trim();
    let value = if value.is_empty() { fallback } else { value };
    if value.chars().count() > 120 || value.chars().any(char::is_control) {
        return Err("名称无效或过长".to_string());
    }
    Ok(value.to_string())
}

/// 改名错误只把"查无此行(不存在或已进回收站)"翻译成业务缺失;其余
/// store 错误(BUSY、磁盘 I/O 等)原样透传,不把真实故障误报成
/// "知识集不存在"。独立成函数以便对 BUSY 分支做单元测试(见
/// rename_error_mapping_only_swallows_missing_rows)。
fn rename_error_message(error: rusqlite::Error) -> String {
    match error {
        rusqlite::Error::QueryReturnedNoRows => "知识集不存在或已删除".to_string(),
        other => other.to_string(),
    }
}

fn normalized_required_name(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("请输入姓名或设备名称".to_string());
    }
    normalized_name(value, value)
}

fn is_private_share_endpoint(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    match url.host() {
        // Share endpoints reject loopback (loopback-rejecting semantics);
        // the rest of the private-network classification is shared with the
        // join-source check.
        Some(url::Host::Ipv4(address)) => {
            crate::net_policy::is_private_network_ip(IpAddr::V4(address), false)
        }
        Some(url::Host::Ipv6(address)) => {
            crate::net_policy::is_private_network_ip(IpAddr::V6(address), false)
        }
        Some(url::Host::Domain(host)) => crate::net_policy::PRIVATE_HOST_SUFFIXES
            .iter()
            .any(|suffix| host.trim_end_matches('.').ends_with(suffix)),
        None => false,
    }
}

fn safe_filename(value: &str) -> Result<String, String> {
    let name = Path::new(value)
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or_else(|| "文件名无效".to_string())?;
    if name.is_empty() || name == "." || name == ".." || name.chars().any(char::is_control) {
        return Err("文件名无效".to_string());
    }
    Ok(name.chars().take(240).collect())
}

fn search_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(2)
        .div_ceil(2)
        .clamp(1, 4)
}

fn prepare_chunks(text: &str) -> Result<Vec<String>, String> {
    if text.len() > MAX_INDEX_TEXT_BYTES {
        return Err(format!(
            "文档提取文本超过 {} MiB 索引上限，请拆分后上传",
            MAX_INDEX_TEXT_BYTES / 1024 / 1024
        ));
    }
    let chunks = chunk_text(text, CHUNK_CHARS, CHUNK_OVERLAP);
    if chunks.len() > MAX_INDEX_CHUNKS {
        return Err(format!(
            "文档切块超过 {MAX_INDEX_CHUNKS} 个索引上限，请拆分后上传"
        ));
    }
    Ok(chunks)
}

/// Parse and chunk (without embedding). Partial-index warnings (e.g. a skipped
/// worksheet) come back together with the chunks, for ready-with-warning
/// persistence and the replace completeness gate.
fn prepare_chunks_from_file(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let parsed = parse_document(path)?;
    let chunks = prepare_chunks(&parsed.text)?;
    if chunks.is_empty() {
        // Empty text does not mean an empty reason: when every sheet in a
        // workbook was skipped, the warnings are the only evidence the user
        // can see, so they must be folded into the error and keep surfacing,
        // not be dropped in the empty-chunks branch (otherwise "all worksheets
        // were skipped" masquerades as an ordinary unparseable failure).
        if parsed.warnings.is_empty() {
            return Err("the document has no indexable text".to_string());
        }
        return Err(format!(
            "the document has no indexable text ({})",
            parsed.warnings.join("; ")
        ));
    }
    Ok((chunks, parsed.warnings))
}

fn validate_vectors(vectors: &[Vec<f32>]) -> Result<(), String> {
    if vectors
        .iter()
        .any(|vector| vector.is_empty() || vector.len() > MAX_VECTOR_DIMENSIONS)
    {
        return Err(format!(
            "embedding 向量维度无效或超过 {MAX_VECTOR_DIMENSIONS} 维上限"
        ));
    }
    Ok(())
}

fn managed_source_file(documents_dir: &Path, storage_path: &str) -> Result<PathBuf, String> {
    let relative = crate::managed_relative_path(storage_path)
        .ok_or_else(|| "受管源文件路径无效".to_string())?;
    let root_metadata =
        std::fs::symlink_metadata(documents_dir).map_err(|_| "受管源文件目录丢失".to_string())?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err("受管源文件目录无效".to_string());
    }
    let mut path = documents_dir.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err("受管源文件路径无效".to_string());
        };
        path.push(name);
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|_| "受管源文件丢失".to_string())?;
        if metadata.file_type().is_symlink() {
            return Err("受管源文件路径包含符号链接".to_string());
        }
    }
    if !path.is_file() {
        return Err("受管源文件丢失".to_string());
    }
    // On top of the per-component checks, canonicalize and require a prefix
    // match: storage_path is read back from the document store and is
    // untrusted input, so the download target must still resolve inside
    // documents_dir (the remediation shape CodeQL rust/path-injection
    // recognizes; see `remove_managed_sources`). Returns the resolved path.
    let root =
        std::fs::canonicalize(documents_dir).map_err(|_| "受管源文件目录丢失".to_string())?;
    let canonical = std::fs::canonicalize(&path).map_err(|_| "受管源文件丢失".to_string())?;
    if !canonical.starts_with(&root) {
        return Err("受管源文件路径越界".to_string());
    }
    Ok(canonical)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "受管文件路径无效".to_string())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temp = parent.join(format!(".upload-{}.part", random_secret(8)));
    std::fs::write(&temp, bytes).map_err(|error| error.to_string())?;
    std::fs::rename(&temp, path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexing_rejects_expanded_text_and_excessive_vectors_before_persisting() {
        let oversized_text = "x".repeat(MAX_INDEX_TEXT_BYTES + 1);
        let text_error = prepare_chunks(&oversized_text).unwrap_err();
        assert!(text_error.contains("索引上限"));

        let oversized_vector = vec![vec![0.0; MAX_VECTOR_DIMENSIONS + 1]];
        let vector_error = validate_vectors(&oversized_vector).unwrap_err();
        assert!(vector_error.contains("向量维度"));
    }

    #[test]
    fn share_endpoints_allow_lan_and_tailnet_but_reject_public_or_loopback_hosts() {
        for endpoint in [
            "https://192.168.1.20:3210",
            "https://100.64.12.34:3210",
            "https://[fd7a:115c:a1e0::1]:3210",
            "https://cube.internal:3210",
            "https://cube.tailnet-name.ts.net:3210",
        ] {
            assert!(is_private_share_endpoint(endpoint), "{endpoint}");
        }
        for endpoint in [
            "https://127.0.0.1:3210",
            "https://8.8.8.8:3210",
            "https://knowledge.example.com",
        ] {
            assert!(!is_private_share_endpoint(endpoint), "{endpoint}");
        }
        // IPv4-mapped addresses classify by their mapped v4 private-network
        // form (same semantics as the join source).
        assert!(is_private_share_endpoint(
            "https://[::ffff:192.168.1.10]:3210"
        ));
        assert!(!is_private_share_endpoint("https://[::ffff:8.8.8.8]:3210"));
        // Mapped boundary classes: link-local and tailnet literals stay
        // private; a mapped loopback must keep the share gate's reject (only
        // the join gate accepts loopback sources).
        assert!(is_private_share_endpoint(
            "https://[::ffff:169.254.1.5]:3210"
        ));
        assert!(is_private_share_endpoint(
            "https://[::ffff:100.64.0.1]:3210"
        ));
        assert!(!is_private_share_endpoint(
            "https://[::ffff:127.0.0.1]:3210"
        ));
    }

    #[test]
    fn boot_does_not_load_model_and_first_use_reports_failure() {
        // 懒装载契约:boot 只探测目录,不加载模型;首次 ensure 在无模型目录时
        // 返回错误(可重试),且不阻止服务结构本身可用。
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        assert!(!service.ready(), "boot must not load the embedding model");

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let error = rt
            .block_on(async { service.ensure_model_loaded().await })
            .unwrap_err();
        assert!(!error.is_empty());
        assert!(!service.ready());
        // 失败进入负缓存窗口:窗口内的后续调用复用缓存错误(不重跑装载);
        // 窗口过期的真实重试契约由下方
        // model_load_failure_uses_negative_cache_then_retries_after_window 覆盖。
        let cached = rt.block_on(async { service.ensure_model_loaded().await });
        assert!(cached.is_err(), "negative cache still reports the failure");
    }

    #[test]
    fn local_embed_refusal_tracks_the_capability_bit() {
        // Same shape as the desktop twin's
        // download_is_refused_when_local_embed_is_unsupported: the gate
        // decision is a pure function of the compile-time capability bit, so
        // the host executes both directions; the full-funnel stub refusals
        // stay type-checked for the loongarch64 target by the cfg test below
        // (service.rs is server-gated, so no host feature set compiles it
        // with the stub).
        assert!(local_embed_download_refusal(true).is_none());
        let refusal = local_embed_download_refusal(false)
            .expect("an unsupported capability must refuse downloads");
        assert!(
            refusal.contains("unavailable on this platform"),
            "{refusal}"
        );
    }

    #[tokio::test]
    async fn upload_marks_the_document_failed_when_the_model_cannot_load() {
        // upload's background ensure/index tail must write the failure back
        // to the row: on stub builds every document would otherwise sit in
        // `pending` forever with no owner-visible reason. A garbage model
        // directory makes the load fail deterministically at ONNX parsing
        // (offline), so the host executes the Err arm; `failed` rows stay
        // retryable via the boot backlog (see pending_document_ids).
        let root = tempfile::tempdir().unwrap();
        let model_dir = root.path().join("models").join(MODEL_NAME);
        let service = KnowledgeService::boot(root.path().join("data"), Some(model_dir.clone()))
            .unwrap()
            .service;
        std::fs::create_dir_all(&model_dir).unwrap();
        for (name, contents) in [
            ("model.onnx", b"not-a-real-onnx".as_slice()),
            ("tokenizer.json", b"{}".as_slice()),
            ("config.json", b"{}".as_slice()),
            ("special_tokens_map.json", b"{}".as_slice()),
            ("tokenizer_config.json", b"{}".as_slice()),
        ] {
            std::fs::write(model_dir.join(name), contents).unwrap();
        }
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "kb".to_string(),
                description: None,
            })
            .unwrap();
        let document = service
            .upload_document(collection.id, "note.md", b"hello".to_vec())
            .await
            .unwrap();
        assert_eq!(document.status, "pending");
        service.index_after_model_load(document.id).await;
        let stored = service
            .store
            .document(document.id, false)
            .unwrap()
            .expect("uploaded document must remain readable");
        assert_eq!(stored.document.status, "failed");
        assert!(
            stored
                .document
                .error
                .as_deref()
                .is_some_and(|error| !error.is_empty()),
            "a failed row must carry the reason"
        );
    }

    #[test]
    #[cfg(not(all(
        feature = "local-embed",
        not(all(target_os = "linux", target_arch = "loongarch64"))
    )))]
    fn model_download_refuses_on_stub_embedder_without_starting_the_pipeline() {
        // 服务端下载门（与桌面端 local_embed_download_refusal 同语义）：桩
        // 构建里下载注定无法加载,必须在触碰 DOWNLOADING 状态之前拒绝,否则
        // 状态视图会显示一个永远卡住的「下载中」。
        assert!(!crate::embedding::local_embed_available());
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let error = service
            .begin_model_download()
            .expect_err("stub builds must refuse model downloads");
        assert!(error.contains("unavailable on this platform"), "{error}");
        // 下载闸文案是有意的独立文案（说明"下载不可为"）。503 映射键于
        // embedding 桩常量——那个常量由装载路径返回（from_dir 或上方
        // load_model 的早退）；下载端点自行映射 409，两者不需要同源。
        // 钉住这个「不同源」：文案漂移成桩常量会把 409 拒绝误入 503 语义。
        assert!(
            !crate::embedding::is_local_embed_unavailable(&error),
            "{error}"
        );
        assert!(!service.model_downloading(), "no download may be in flight");
        // 公开 download_model 的直连调用者不经过上面的闸（防御纵深）：同样
        // 必须在任何安装锁/磁盘 I/O 之前拒绝，而不是白下 568 MB 后才失败。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let direct = rt
            .block_on(async { service.download_model().await })
            .expect_err("stub builds must refuse direct download_model calls");
        assert!(direct.contains("unavailable on this platform"), "{direct}");
        // 装载路径同样在任何锁/磁盘 I/O 之前拒绝,且返回与 503 映射同源的
        // 桩常量(is_local_embed_unavailable):replace/search 据此映射 503。
        let load_error = service.load_model().unwrap_err();
        assert!(
            crate::embedding::is_local_embed_unavailable(&load_error),
            "{load_error}"
        );
    }

    #[tokio::test]
    // 真实实现方向专属：场景依赖真装载路径（跨进程锁 BUSY → 垃圾 ONNX
    // 解析失败）。桩构建里 load_model 在锁之前就返回桩常量，这个场景不
    // 存在（首用失败的负缓存契约由
    // boot_does_not_load_model_and_first_use_reports_failure 覆盖）。
    #[cfg(all(
        feature = "local-embed",
        not(all(target_os = "linux", target_arch = "loongarch64"))
    ))]
    async fn model_load_failure_uses_negative_cache_then_retries_after_window() {
        // 负缓存+重试契约:失败后的窗口内,并发/后续调用复用缓存错误,不重读
        // 568MB;窗口过期后真正重跑装载。用跨进程安装锁制造可区分的失败:
        // 第一次失败=锁被占(BUSY);窗口内重试仍返回同一缓存错误;把失败
        // 时刻回拨到窗口过期并释放锁之后重试,真实重跑会越过安装锁、在
        // 垃圾 stub 的 ONNX 解析处失败——错误不再是 BUSY。若实现为 Failed
        // 永久锁死(或缓存永不放行),最后一条断言会把它判死。
        let root = tempfile::tempdir().unwrap();
        let model_dir = root.path().join("models").join(MODEL_NAME);
        let service = KnowledgeService::boot(root.path().join("data"), Some(model_dir.clone()))
            .unwrap()
            .service;
        std::fs::create_dir_all(&model_dir).unwrap();
        for (name, contents) in [
            ("model.onnx", b"not-a-real-onnx".as_slice()),
            ("tokenizer.json", b"{}".as_slice()),
            ("config.json", b"{}".as_slice()),
            ("special_tokens_map.json", b"{}".as_slice()),
            ("tokenizer_config.json", b"{}".as_slice()),
        ] {
            std::fs::write(model_dir.join(name), contents).unwrap();
        }

        {
            let _install_lock = crate::try_lock_knowledge_model_install(&model_dir).unwrap();
            let first = service.ensure_model_loaded().await.unwrap_err();
            assert_eq!(first, crate::KNOWLEDGE_MODEL_INSTALL_BUSY);
            let cached = service.ensure_model_loaded().await.unwrap_err();
            assert_eq!(cached, crate::KNOWLEDGE_MODEL_INSTALL_BUSY);
            assert_eq!(
                service.model_error().as_deref(),
                Some(crate::KNOWLEDGE_MODEL_INSTALL_BUSY)
            );
        } // 安装锁释放

        // 回拨失败时刻到负缓存窗口之外,模拟窗口过期。
        *service.model_load_state.lock().await = ModelLoadState::Failed(
            Instant::now() - MODEL_LOAD_FAILURE_TTL - Duration::from_secs(1),
        );
        let retried = service.ensure_model_loaded().await.unwrap_err();
        assert_ne!(
            retried,
            crate::KNOWLEDGE_MODEL_INSTALL_BUSY,
            "expired window must re-run the load; a latched or never-expiring cached failure would keep returning BUSY"
        );
        assert_eq!(service.model_error().as_deref(), Some(retried.as_str()));
    }

    #[test]
    fn server_info_reports_model_present_from_disk_not_memory() {
        // 挂载门契约:model_present 反映模型目录是否在盘,与 ready(已进内存)
        // 解耦——host 重启后、首次检索前,present=true 且 ready=false,
        // 挂载校验据此放行,首次检索按需装载。
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let info = service.server_info().unwrap();
        assert!(!info.ready);
        assert!(
            !info.model_present,
            "empty model dir must report model_present=false"
        );

        // 放一个假的完整模型目录:present 应翻转,ready 仍为 false(未装载)。
        let model_dir = root.path().join("models").join(MODEL_NAME);
        std::fs::create_dir_all(&model_dir).unwrap();
        for file in [
            "model.onnx",
            "tokenizer.json",
            "config.json",
            "special_tokens_map.json",
            "tokenizer_config.json",
        ] {
            std::fs::write(model_dir.join(file), b"stub").unwrap();
        }
        let info = service.server_info().unwrap();
        assert!(!info.ready, "disk presence alone must not load the model");
        assert!(info.model_present);
    }

    #[test]
    fn boot_rejects_a_second_service_on_the_same_data_directory() {
        let root = tempfile::tempdir().unwrap();
        let _boot = KnowledgeService::boot(root.path().to_path_buf(), None).unwrap();

        let error = match KnowledgeService::boot(root.path().to_path_buf(), None) {
            Ok(_) => panic!("second boot on the same data directory must be rejected"),
            Err(error) => error,
        };

        assert_eq!(error, crate::KNOWLEDGE_DATA_DIR_BUSY);
    }

    #[test]
    fn boot_removes_obsolete_web_admin_and_quick_join_state() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("knowledge.db");
        let store = Store::open(&database).unwrap();
        for key in [
            "initialization_key_hash",
            "owner_password",
            "lan_read_access_enabled",
        ] {
            store.set_meta(key, "obsolete").unwrap();
        }
        drop(store);
        std::fs::write(root.path().join("initialization.key"), b"obsolete").unwrap();

        let boot = KnowledgeService::boot(root.path().to_path_buf(), None).unwrap();

        assert!(!root.path().join("initialization.key").exists());
        for key in [
            "initialization_key_hash",
            "owner_password",
            "lan_read_access_enabled",
        ] {
            assert_eq!(boot.service.store.meta(key).unwrap(), None, "{key}");
        }
    }

    #[test]
    fn host_owner_claim_is_persisted_before_the_owner_token_hash_is_committed() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;

        let error = service
            .provision_host_owner("Host PINVOU", |_, _| Err("disk full".to_string()))
            .unwrap_err();
        assert_eq!(error, "disk full");
        assert!(service.list_devices().unwrap().is_empty());

        let persisted = std::cell::RefCell::new(None);
        let owner = service
            .provision_host_owner("Host PINVOU", |device_id, token| {
                assert!(service.list_devices().unwrap().is_empty());
                persisted.replace(Some((device_id.to_string(), token.to_string())));
                Ok(())
            })
            .unwrap()
            .unwrap();
        let (device_id, token) = persisted.into_inner().unwrap();
        assert_eq!(owner.id, device_id);
        assert_eq!(owner.scope, AccessScope::Owner);
        assert_eq!(service.authorize(&token).unwrap().unwrap().id, device_id);
    }

    #[test]
    fn host_owner_recovery_rotates_only_after_the_new_claim_is_persisted() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let original_claim = std::cell::RefCell::new(None);
        let original = service
            .provision_host_owner("Host PINVOU", |device_id, token| {
                original_claim.replace(Some((device_id.to_string(), token.to_string())));
                Ok(())
            })
            .unwrap()
            .unwrap();
        let (_, original_token) = original_claim.into_inner().unwrap();

        let error = service
            .recover_host_owner("Host PINVOU", |_, _| Err("disk full".to_string()))
            .unwrap_err();
        assert_eq!(error, "disk full");
        assert_eq!(
            service.authorize(&original_token).unwrap().unwrap().id,
            original.id
        );

        let recovered_claim = std::cell::RefCell::new(None);
        let recovered = service
            .recover_host_owner("Host PINVOU", |device_id, token| {
                recovered_claim.replace(Some((device_id.to_string(), token.to_string())));
                Ok(())
            })
            .unwrap();
        let (recovered_id, recovered_token) = recovered_claim.into_inner().unwrap();
        assert_eq!(recovered.id, original.id);
        assert_eq!(recovered_id, original.id);
        assert!(service.authorize(&original_token).unwrap().is_none());
        assert_eq!(
            service.authorize(&recovered_token).unwrap().unwrap().id,
            original.id
        );
        assert_eq!(service.list_devices().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn duplicate_upload_reuses_active_document_and_discards_staged_source() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "shared".to_string(),
                description: None,
            })
            .unwrap();

        let first = service
            .upload_document(collection.id, "first.md", b"same content".to_vec())
            .await
            .unwrap();
        let duplicate = service
            .upload_document(collection.id, "renamed.md", b"same content".to_vec())
            .await
            .unwrap();

        assert!(!first.already_exists);
        assert!(duplicate.already_exists);
        assert_eq!(duplicate.id, first.id);
        assert_eq!(duplicate.name, "first.md");
        assert_eq!(
            service
                .documents_page(collection.id, false, None, 0)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            std::fs::read_dir(&service.documents_dir).unwrap().count(),
            1
        );
    }

    // PUT 更新是全量替换:None 清空描述(而非保留旧值),空白名称回落到
    // 默认名"知识集";回收站中的知识集必须先恢复才能再改。
    #[tokio::test]
    async fn update_collection_full_replaces_description_and_blank_name_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "specs".to_string(),
                description: Some("original".to_string()),
            })
            .unwrap();

        let renamed = service
            .update_collection(
                collection.id,
                CreateCollectionRequest {
                    name: "   ".to_string(),
                    description: None,
                },
            )
            .unwrap();
        assert_eq!(renamed.name, "知识集");
        assert_eq!(renamed.description, None);

        let too_long = service
            .update_collection(
                collection.id,
                CreateCollectionRequest {
                    name: "x".repeat(121),
                    description: Some("keep".to_string()),
                },
            )
            .unwrap_err();
        assert!(too_long.contains("名称无效或过长"));
    }

    #[tokio::test]
    async fn update_collection_rejects_trashed_collection_until_restored() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "trash-me".to_string(),
                description: Some("desc".to_string()),
            })
            .unwrap();

        service.trash_collection(collection.id).unwrap();
        let error = service
            .update_collection(
                collection.id,
                CreateCollectionRequest {
                    name: "renamed".to_string(),
                    description: Some("desc".to_string()),
                },
            )
            .unwrap_err();
        assert_eq!(error, "知识集不存在或已删除");

        service.restore_collection(collection.id).unwrap();
        let restored = service
            .update_collection(
                collection.id,
                CreateCollectionRequest {
                    name: "renamed".to_string(),
                    description: None,
                },
            )
            .unwrap();
        assert_eq!(restored.name, "renamed");
        assert_eq!(restored.description, None);
    }

    // 改名错误映射只吞"查无此行":BUSY/磁盘 I/O 等真实故障必须原样
    // 透传,而不是被误报成"知识集不存在"。此前该分支不可注入故障
    // (仓库内无法让 SQLite 真的 BUSY),抽出 rename_error_message 后
    // 用合成错误即可钉住两个分支。
    #[test]
    fn rename_error_mapping_only_swallows_missing_rows() {
        assert_eq!(
            rename_error_message(rusqlite::Error::QueryReturnedNoRows),
            "知识集不存在或已删除"
        );
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("database is locked".into()),
        );
        assert_eq!(rename_error_message(busy), "database is locked");
    }

    #[tokio::test]
    async fn source_file_rejects_database_paths_outside_managed_documents() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "shared".to_string(),
                description: None,
            })
            .unwrap();
        let document = service
            .upload_document(collection.id, "source.md", b"managed source".to_vec())
            .await
            .unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), b"private outside bytes").unwrap();
        let connection = rusqlite::Connection::open(root.path().join("knowledge.db")).unwrap();
        connection
            .execute(
                "UPDATE documents SET storage_path=?1 WHERE id=?2",
                rusqlite::params![outside.path().to_string_lossy().as_ref(), document.id],
            )
            .unwrap();
        drop(connection);

        let error = service.source_file(document.id).unwrap_err();

        assert!(error.contains("路径无效"));
        assert_eq!(
            std::fs::read(outside.path()).unwrap(),
            b"private outside bytes"
        );
    }

    #[tokio::test]
    async fn restoring_old_copy_is_rejected_after_same_content_is_uploaded_again() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "shared".to_string(),
                description: None,
            })
            .unwrap();
        let original = service
            .upload_document(collection.id, "original.md", b"same content".to_vec())
            .await
            .unwrap();
        service.trash_document(original.id).unwrap();
        let replacement = service
            .upload_document(collection.id, "replacement.md", b"same content".to_vec())
            .await
            .unwrap();

        let error = service.restore_document(original.id).unwrap_err();
        assert!(error.contains("相同内容"));
        assert_eq!(
            service
                .documents_page(collection.id, false, None, 0)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            service
                .documents_page(collection.id, false, None, 0)
                .unwrap()[0]
                .id,
            replacement.id
        );
    }

    #[tokio::test]
    async fn permanent_delete_removes_managed_source_bytes() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "shared".to_string(),
                description: None,
            })
            .unwrap();
        let document = service
            .upload_document(collection.id, "removed.md", b"remove me".to_vec())
            .await
            .unwrap();
        let source = service
            .store
            .document(document.id, false)
            .unwrap()
            .map(|stored| service.documents_dir.join(stored.storage_path))
            .unwrap();
        assert!(source.is_file());

        service.trash_document(document.id).unwrap();
        service.permanently_delete_document(document.id).unwrap();

        assert!(!source.exists());
        assert!(service.store.document(document.id, true).unwrap().is_none());
    }

    #[tokio::test]
    async fn retention_cleanup_removes_expired_managed_files_without_following_absolute_paths() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "retention".to_string(),
                description: None,
            })
            .unwrap();
        let expired = service
            .upload_document(collection.id, "expired.md", b"expired".to_vec())
            .await
            .unwrap();
        let recent = service
            .upload_document(collection.id, "recent.md", b"recent".to_vec())
            .await
            .unwrap();
        let untrusted = service
            .upload_document(collection.id, "untrusted.md", b"untrusted".to_vec())
            .await
            .unwrap();
        let expired_source = service
            .store
            .document(expired.id, false)
            .unwrap()
            .map(|stored| service.documents_dir.join(stored.storage_path))
            .unwrap();
        let recent_source = service
            .store
            .document(recent.id, false)
            .unwrap()
            .map(|stored| service.documents_dir.join(stored.storage_path))
            .unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();

        for id in [expired.id, recent.id, untrusted.id] {
            service.trash_document(id).unwrap();
        }
        let now = 2_000_000_000i64;
        let cutoff = now - TRASH_RETENTION_SECONDS;
        let connection = rusqlite::Connection::open(root.path().join("knowledge.db")).unwrap();
        connection
            .execute(
                "UPDATE documents SET deleted_at=?1 WHERE id=?2",
                rusqlite::params![cutoff, expired.id],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE documents SET deleted_at=?1 WHERE id=?2",
                rusqlite::params![cutoff + 1, recent.id],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE documents SET deleted_at=?1,storage_path=?2 WHERE id=?3",
                rusqlite::params![
                    cutoff,
                    outside.path().to_string_lossy().into_owned(),
                    untrusted.id
                ],
            )
            .unwrap();
        drop(connection);

        assert_eq!(service.purge_expired_trash_at(now).unwrap(), 2);
        assert!(!expired_source.exists());
        assert!(recent_source.exists());
        assert!(outside.path().is_file());
        assert!(service.store.document(expired.id, true).unwrap().is_none());
        assert!(
            service
                .store
                .document(untrusted.id, true)
                .unwrap()
                .is_none()
        );
        assert!(service.store.document(recent.id, true).unwrap().is_some());
    }

    // The regression for a managed directory replaced by a symlink is Unix-only:
    // creating a directory symlink on Windows requires privileges the test
    // runner does not have.
    #[cfg(unix)]
    #[tokio::test]
    async fn permanent_delete_does_not_descend_through_a_replaced_managed_directory() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "shared".to_string(),
                description: None,
            })
            .unwrap();
        let document = service
            .upload_document(collection.id, "target.md", b"managed bytes".to_vec())
            .await
            .unwrap();
        let source = service
            .store
            .document(document.id, false)
            .unwrap()
            .map(|stored| service.documents_dir.join(stored.storage_path))
            .unwrap();
        let managed_dir = source.parent().unwrap().to_path_buf();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("target.md");
        std::fs::write(&outside_file, b"outside bytes").unwrap();
        service.trash_document(document.id).unwrap();
        // Replace the managed directory with a symlink to an outside directory
        // holding a same-named file; cleanup must refuse to follow it.
        std::fs::remove_file(&source).unwrap();
        std::fs::remove_dir(&managed_dir).unwrap();
        std::os::unix::fs::symlink(outside.path(), &managed_dir).unwrap();

        service.permanently_delete_document(document.id).unwrap();

        assert_eq!(std::fs::read(&outside_file).unwrap(), b"outside bytes");
        assert!(
            std::fs::symlink_metadata(&managed_dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(service.store.document(document.id, true).unwrap().is_none());
    }

    #[tokio::test]
    async fn search_parallelism_is_bounded() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let capacity = search_parallelism();
        let mut permits = Vec::new();
        for _ in 0..capacity {
            permits.push(service.acquire_search_slot().await.unwrap());
        }
        assert_eq!(service.search_slots.available_permits(), 0);
        drop(permits.pop());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), service.acquire_search_slot())
                .await
                .is_ok()
        );
    }

    #[test]
    fn search_rejects_unbounded_collection_selection_before_embedding() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let error = service
            .search(SearchRequest {
                collection_ids: (0..=MAX_SEARCH_COLLECTIONS as i64).collect(),
                query: "bounded search".to_string(),
                limit: 8,
            })
            .unwrap_err();
        assert_eq!(
            error,
            format!("单次检索最多选择 {MAX_SEARCH_COLLECTIONS} 个知识集")
        );
    }

    #[test]
    fn join_claim_polling_is_rate_limited_independently() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let source = "192.168.8.20".parse().unwrap();
        for _ in 0..JOIN_CLAIM_PER_SOURCE_LIMIT {
            service.check_join_claim_rate(source).unwrap();
        }
        assert!(
            service
                .check_join_claim_rate(source)
                .unwrap_err()
                .contains("过于频繁")
        );
    }

    #[test]
    fn boot_stays_available_when_another_process_is_installing_the_model() {
        let root = tempfile::tempdir().unwrap();
        let model_dir = root.path().join("models").join(MODEL_NAME);
        let _install_lock = crate::try_lock_knowledge_model_install(&model_dir).unwrap();

        let boot = KnowledgeService::boot(root.path().join("data"), Some(model_dir)).unwrap();

        assert!(!boot.service.ready());
        assert_eq!(
            boot.service.model_error().as_deref(),
            Some(crate::KNOWLEDGE_MODEL_INSTALL_BUSY)
        );
    }

    #[tokio::test]
    async fn complete_shared_model_is_loaded_without_resolving_download_url() {
        let root = tempfile::tempdir().unwrap();
        let model_parent = root.path().join("models");
        let model_dir = model_parent.join(MODEL_NAME);
        let service = KnowledgeService::boot(root.path().join("data"), Some(model_dir.clone()))
            .unwrap()
            .service;
        std::fs::create_dir_all(&model_dir).unwrap();
        for (name, contents) in [
            ("model.onnx", b"not-a-real-onnx".as_slice()),
            ("tokenizer.json", b"{}".as_slice()),
            ("config.json", b"{}".as_slice()),
            ("special_tokens_map.json", b"{}".as_slice()),
            ("tokenizer_config.json", b"{}".as_slice()),
        ] {
            std::fs::write(model_dir.join(name), contents).unwrap();
        }
        let resolved = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&resolved);
        let loaded = Arc::new(AtomicBool::new(false));
        let loaded_observed = Arc::clone(&loaded);

        let result = service
            .download_model_with(
                move || {
                    observed.store(true, Ordering::Release);
                    Vec::new()
                },
                move || {
                    let loaded_observed = Arc::clone(&loaded_observed);
                    async move {
                        loaded_observed.store(true, Ordering::Release);
                        Ok(())
                    }
                },
            )
            .await;

        assert!(result.is_ok());
        assert!(loaded.load(Ordering::Acquire));
        assert!(
            !resolved.load(Ordering::Acquire),
            "a complete shared directory must bypass the network download path"
        );
        assert!(std::fs::read_dir(model_parent).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(&format!(".{MODEL_NAME}.candidate-"))
        }));
    }

    #[tokio::test]
    async fn invalid_complete_shared_model_falls_back_to_download() {
        let root = tempfile::tempdir().unwrap();
        let model_parent = root.path().join("models");
        let model_dir = model_parent.join(MODEL_NAME);
        let service = KnowledgeService::boot(root.path().join("data"), Some(model_dir.clone()))
            .unwrap()
            .service;
        std::fs::create_dir_all(&model_dir).unwrap();
        for name in [
            "model.onnx",
            "tokenizer.json",
            "config.json",
            "special_tokens_map.json",
            "tokenizer_config.json",
        ] {
            std::fs::write(model_dir.join(name), b"invalid").unwrap();
        }
        let resolved = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&resolved);

        let error = service
            .download_model_with(
                move || {
                    observed.store(true, Ordering::Release);
                    Vec::new()
                },
                || async { Err("invalid model".to_string()) },
            )
            .await
            .unwrap_err();

        assert!(resolved.load(Ordering::Acquire));
        assert_eq!(error, "mirror base URL list is empty");
        assert!(std::fs::read_dir(model_parent).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(&format!(".{MODEL_NAME}.candidate-"))
        }));
    }

    // -- Replace completeness gate: a partial file must not silently overwrite
    // a complete index. The old index is seeded directly through the store
    // (without a model environment it cannot be produced via the full
    // pipeline); the completeness gate only judges parse warnings, embedding
    // happens after the gate and does not affect the semantics here.
    fn seed_ready_document(
        service: &KnowledgeService,
        collection_id: i64,
        name: &str,
        ext: Option<&str>,
        sha: &str,
        warnings: &[&str],
    ) -> i64 {
        let document = service
            .store
            .insert_document(collection_id, name, ext, "managed-seed", 8, sha)
            .unwrap();
        let chunks = vec!["seeded chunk".to_string()];
        let vectors = vec![vec![1.0_f32, 0.0]];
        let warnings = warnings
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>();
        service
            .store
            .replace_document_index(
                document.id,
                DocumentIndexUpdate {
                    name,
                    ext,
                    storage_path: "managed-seed",
                    size: 8,
                    sha256: sha,
                    chunks: &chunks,
                    vectors: &vectors,
                    warnings: &warnings,
                },
            )
            .unwrap();
        document.id
    }

    // broken(溢出行号,触发跳过告警)+ good 两张表的部分工作簿。
    fn partial_xlsx_bytes() -> Vec<u8> {
        use crate::parser::test_fixtures::{
            GOOD_SHEET_XML, OVERFLOW_SHEET_XML, ROOT_RELS, XLSX_CONTENT_TYPES, workbook_rels_xml,
            workbook_xml, xlsx_bytes,
        };
        xlsx_bytes(&[
            ("[Content_Types].xml", XLSX_CONTENT_TYPES),
            ("_rels/.rels", ROOT_RELS),
            (
                "xl/workbook.xml",
                workbook_xml(&[("broken", "rId1"), ("good", "rId2")]).as_str(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                workbook_rels_xml(&[
                    ("rId1", "worksheets/sheet1.xml"),
                    ("rId2", "worksheets/sheet2.xml"),
                ])
                .as_str(),
            ),
            ("xl/worksheets/sheet1.xml", OVERFLOW_SHEET_XML),
            ("xl/worksheets/sheet2.xml", GOOD_SHEET_XML),
        ])
    }

    // A workbook where every sheet is skipped: empty body, and the warnings
    // are the only reason the user can see.
    fn all_skipped_xlsx_bytes() -> Vec<u8> {
        use crate::parser::test_fixtures::{
            OVERFLOW_SHEET_XML, ROOT_RELS, XLSX_CONTENT_TYPES, workbook_rels_xml, workbook_xml,
            xlsx_bytes,
        };
        xlsx_bytes(&[
            ("[Content_Types].xml", XLSX_CONTENT_TYPES),
            ("_rels/.rels", ROOT_RELS),
            (
                "xl/workbook.xml",
                workbook_xml(&[("broken", "rId1")]).as_str(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                workbook_rels_xml(&[("rId1", "worksheets/sheet1.xml")]).as_str(),
            ),
            ("xl/worksheets/sheet1.xml", OVERFLOW_SHEET_XML),
        ])
    }

    // All worksheets skipped: the empty-chunks branch must fold the parse
    // warnings into the error and keep them surfacing, not masquerade as an
    // ordinary unparseable failure (the warnings are the only reason signal);
    // like every other failure branch, the replace path of a parse failure
    // must clean up the randomly named staging directory as well.
    #[test]
    fn a_fully_skipped_workbook_reports_its_warnings_and_cleans_the_staging_dir() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "tables".to_string(),
                description: None,
            })
            .unwrap();
        let document_id = seed_ready_document(
            &service,
            collection.id,
            "full.xlsx",
            Some("xlsx"),
            "old-sha",
            &[],
        );

        let error = service
            .replace_document_blocking(document_id, "skipped.xlsx", all_skipped_xlsx_bytes())
            .unwrap_err();
        assert!(
            error.contains("no indexable text"),
            "the empty-body failure must still be named: {error}"
        );
        assert!(
            error.contains("was skipped"),
            "the skipped-sheet warnings must keep flowing on the empty-chunk path: {error}"
        );
        // The old index is untouched; neither the staged file nor its
        // directory is left behind.
        let stored = service.store.document(document_id, false).unwrap().unwrap();
        assert_eq!(stored.document.sha256, "old-sha");
        assert_eq!(stored.document.status, "ready");
        assert_eq!(
            std::fs::read_dir(&service.documents_dir).unwrap().count(),
            0,
            "the parse-error branch must not leak the staging directory"
        );
    }

    #[test]
    fn replace_refuses_a_partial_file_over_a_complete_prior_index() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "tables".to_string(),
                description: None,
            })
            .unwrap();
        let document_id = seed_ready_document(
            &service,
            collection.id,
            "full.xlsx",
            Some("xlsx"),
            "old-sha",
            &[],
        );

        let error = service
            .replace_document_blocking(document_id, "partial.xlsx", partial_xlsx_bytes())
            .unwrap_err();
        assert!(
            error.contains("partially parsed") && error.contains("the existing index was kept"),
            "refusal must name the partial-over-complete regression: {error}"
        );
        // The refusal message must carry the parse warnings themselves: they
        // are the user's direct evidence for repairing the file.
        assert!(
            error.contains("Worksheet broken was skipped"),
            "the refusal must carry the parse warnings: {error}"
        );

        // The old index is untouched: the record, its chunks, and its warning
        // state were not overwritten by the partial index.
        let stored = service.store.document(document_id, false).unwrap().unwrap();
        assert_eq!(stored.document.name, "full.xlsx");
        assert_eq!(stored.document.sha256, "old-sha");
        assert_eq!(stored.document.status, "ready");
        assert!(stored.document.parse_warnings.is_empty());
        assert_eq!(stored.document.n_chunks, 1);
        // The staged new file must be cleaned up; documents_dir keeps no
        // residue.
        assert_eq!(
            std::fs::read_dir(&service.documents_dir).unwrap().count(),
            0,
            "the staged partial replacement must not leave files behind"
        );
    }

    #[test]
    fn replace_allows_a_partial_file_when_the_prior_index_is_not_complete() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "tables".to_string(),
                description: None,
            })
            .unwrap();
        // The old document is itself a partial index: a partial new index is
        // not a regression, so the gate must allow it.
        let document_id = seed_ready_document(
            &service,
            collection.id,
            "partial-old.xlsx",
            Some("xlsx"),
            "old-sha",
            &["Worksheet broken was skipped: overflow"],
        );

        let error = service
            .replace_document_blocking(document_id, "partial.xlsx", partial_xlsx_bytes())
            .unwrap_err();
        // The next stop after the gate is embedding; without a model
        // environment it fails here, proving the gate did not reject early.
        assert!(error.contains("embedding"), "{error}");
        assert!(!error.contains("the existing index was kept"), "{error}");
        assert_eq!(
            std::fs::read_dir(&service.documents_dir).unwrap().count(),
            0,
            "the failed embed path must not leave the staged file behind"
        );
    }

    #[test]
    fn replace_allows_partial_over_failed_or_pending_prior_status() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "tables".to_string(),
                description: None,
            })
            .unwrap();

        let failed_id = seed_ready_document(
            &service,
            collection.id,
            "failed.xlsx",
            Some("xlsx"),
            "failed-sha",
            &[],
        );
        service
            .store
            .mark_document_failed(failed_id, "previous failure")
            .unwrap();
        let error = service
            .replace_document_blocking(failed_id, "partial.xlsx", partial_xlsx_bytes())
            .unwrap_err();
        assert!(error.contains("embedding"), "{error}");
        assert!(!error.contains("the existing index was kept"), "{error}");

        let pending = service
            .store
            .insert_document(
                collection.id,
                "pending.xlsx",
                Some("xlsx"),
                "managed-pending",
                8,
                "pending-sha",
            )
            .unwrap();
        assert_eq!(pending.status, "pending");
        let error = service
            .replace_document_blocking(pending.id, "partial.xlsx", partial_xlsx_bytes())
            .unwrap_err();
        assert!(error.contains("embedding"), "{error}");
        assert!(!error.contains("the existing index was kept"), "{error}");
    }

    #[test]
    fn replace_allows_a_complete_file_over_a_complete_index() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::boot(root.path().to_path_buf(), None)
            .unwrap()
            .service;
        let collection = service
            .create_collection(CreateCollectionRequest {
                name: "tables".to_string(),
                description: None,
            })
            .unwrap();
        let document_id = seed_ready_document(
            &service,
            collection.id,
            "full.xlsx",
            Some("xlsx"),
            "old-sha",
            &[],
        );

        // Complete -> complete is a pre-existing benign path; the gate must
        // not intercept it.
        let error = service
            .replace_document_blocking(document_id, "fresh.md", b"# complete text".to_vec())
            .unwrap_err();
        assert!(error.contains("embedding"), "{error}");
        assert!(!error.contains("the existing index was kept"), "{error}");
        assert_eq!(
            std::fs::read_dir(&service.documents_dir).unwrap().count(),
            0,
            "the failed embed path must not leave the staged file behind"
        );
    }
}
