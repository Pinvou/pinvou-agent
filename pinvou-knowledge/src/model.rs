use serde::{Deserialize, Serialize};

/// 单页查询的行数上限。服务端各列表查询把显式 limit 收敛到该值
/// (`limit.clamp(1, PAGE_LIMIT_CAP)`);客户端逐页拉全量时必须恰好以
/// 该值翻页——终止判据是"本页行数 < 该值",所以页长取小才危险:对端
/// 如实执行更小的页长会让首窗即短页而静默截断;取大则只会被对端按本
/// 值 clamp 收敛,无害。服务端与客户端共用一个常量,防止两侧页长漂移
/// (漂移后果见 client::paged_all 的短页终止说明)。
pub(crate) const PAGE_LIMIT_CAP: usize = 500;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccessScope {
    Read,
    Manage,
    Owner,
}

impl AccessScope {
    pub fn can_manage(self) -> bool {
        matches!(self, Self::Manage | Self::Owner)
    }

    pub fn is_owner(self) -> bool {
        matches!(self, Self::Owner)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub server_id: String,
    #[serde(default)]
    pub identity: String,
    pub name: String,
    pub version: String,
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default)]
    pub tls_ca: String,
    /// 2026-10 前发布的客户端把本字段定义为 serde 必需(无 default),服务端一旦
    /// 停止序列化,混合版本对端(LAN 发现 / 独立 knowledge-host)首次接触即
    /// `missing field 'initialized'`。`#[serde(default)]` 只保新客户端的缺键容错,
    /// 兼容旧客户端靠的是服务端继续序列化(见 wire_compat_tests)。
    #[serde(default)]
    pub initialized: bool,
    pub ready: bool,
    /// 模型文件是否已在磁盘上。懒装载语义下 `ready` 只反映「已进内存」,
    /// 挂载方据此字段判断可用性(首次检索会按需装载)。旧服务器无此字段。
    #[serde(default)]
    pub model_present: bool,
    /// 旧客户端必需字段,同 `initialized`(线上兼容,勿删)。
    #[serde(default)]
    pub model: String,
}

fn default_protocol_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreateRequest {
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub auto_approve_read: bool,
    pub expires_in_hours: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreated {
    pub share_id: String,
    pub share: String,
    pub expires_at: i64,
    pub auto_approve_read: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareRecord {
    pub id: String,
    pub endpoints: Vec<String>,
    pub auto_approve_read: bool,
    pub created_at: i64,
    pub expires_at: i64,
    pub stopped_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JoinRequestStatus {
    Pending,
    Approved,
    Rejected,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequestCreate {
    pub device_name: String,
    pub device_token_hash: String,
    pub claim_secret: String,
    pub share_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequestClaim {
    pub claim_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequestRecord {
    pub id: String,
    pub device_name: String,
    pub status: JoinRequestStatus,
    pub scope: Option<AccessScope>,
    pub share_id: Option<String>,
    pub device_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    /// 旧客户端必需字段(serde 无 default,勿删)。不下发,置 None 仅保线上
    /// 兼容(见 wire_compat_tests)。
    #[serde(default)]
    pub resolved_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequestReceipt {
    pub request: JoinRequestRecord,
    pub server: ServerInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveJoinRequest {
    pub scope: AccessScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairResponse {
    pub server: ServerInfo,
    pub token: String,
    pub scope: AccessScope,
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
    pub doc_count: i64,
    pub chunk_count: i64,
    /// 旧客户端必需字段(serde 无 default,勿删)。当前不下发真实体积,置 0
    /// 仅保线上兼容(见 wire_compat_tests)。
    #[serde(default)]
    pub total_bytes: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub id: i64,
    pub collection_id: i64,
    pub name: String,
    pub ext: Option<String>,
    pub size: i64,
    pub sha256: String,
    pub status: String,
    pub n_chunks: i64,
    /// 旧客户端必需字段(serde 无 default,勿删)。不下发真实时间戳,置 0
    /// 仅保线上兼容(见 wire_compat_tests)。
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub error: Option<String>,
    /// Partial-index warnings (e.g. a skipped worksheet). Empty = complete
    /// index; when non-empty the document stays `ready` (searchable), but the
    /// user must see that the index covers only part of the content.
    /// Serialization emits the key only when non-empty, which legacy clients
    /// ignore as an unknown key; a missing key from a legacy server falls back
    /// to the serde default (see the parseWarnings direction pins in
    /// wire_compat_tests).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub already_exists: bool,
}

/// 回收站文档条目。线形协议是官方构建的形状:`collectionName` 与文档
/// 字段并列在同一层,因此这里用 `serde(flatten)` 摊平,而不是本仓库
/// `StoredDocument` 那种嵌套包装——换成嵌套序列化会静默破坏与官方主机
/// 的线形兼容,勿"统一"。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrashedDocument {
    #[serde(flatten)]
    pub document: Document,
    pub collection_name: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentStatusRequest {
    pub document_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCollectionRequest {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    #[serde(default)]
    pub collection_ids: Vec<i64>,
    pub query: String,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_search_limit() -> usize {
    8
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub collection_id: i64,
    pub document_id: i64,
    pub document_name: String,
    pub text: String,
    pub ord: i64,
    /// 2026-10 前发布的客户端把 score 定义为 serde 必需，必须继续下发
    /// （服务端排序本就计算该值）；`default` 只负责旧服务端 + 新客户端
    /// 的缺键容错。
    #[serde(default)]
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceWindowRequest {
    pub collection_id: i64,
    pub document_id: i64,
    pub start_ord: i64,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceWindow {
    pub document: Document,
    pub chunks: Vec<SourceChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceChunk {
    pub ord: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceGrant {
    pub id: String,
    pub name: String,
    pub scope: AccessScope,
    /// 旧客户端必需字段(serde 无 default,勿删)。不再读真实时间,置 0
    /// 仅保线上兼容(见 wire_compat_tests)。
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_seen_at: Option<i64>,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDeviceRequest {
    pub name: Option<String>,
    pub scope: Option<AccessScope>,
    pub revoked: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiMessage {
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub name: String,
    pub ready: bool,
    pub downloading: bool,
    pub error: Option<String>,
}

// 2026-10 前发布的客户端把若干响应字段定义为 serde 必需(结构里无 #[serde(default)])。
// 服务端一旦停止序列化这些键,混合版本对端(LAN 发现本就是跨机场景;Linux 独立
// knowledge-host helper 可能落后于 app 升级)首次接触即在版本检查之前死于
// `missing field …`——旧客户端先反序列化 /api/v1/info,再看 protocol_version。
// 以下测试钉住:兼容键必须始终出现在序列化输出;`#[serde(default)]` 只负责
// 新客户端面对缺键时的容错,替代不了服务端继续序列化。
#[cfg(test)]
mod wire_compat_tests {
    use super::*;

    #[test]
    fn server_info_keeps_legacy_fields_on_the_wire() {
        let info = ServerInfo {
            server_id: "server".into(),
            identity: "identity".into(),
            name: "PINVOU Knowledge".into(),
            version: "0.0.0".into(),
            protocol_version: 2,
            tls_ca: String::new(),
            initialized: true,
            ready: false,
            model_present: true,
            model: "bge-m3".into(),
        };
        let json = serde_json::to_value(&info).unwrap();
        for key in ["initialized", "model", "ready", "modelPresent"] {
            assert!(json.get(key).is_some(), "legacy key missing on wire: {key}");
        }
        // 缺键对已带 #[serde(default)] 的新客户端无害。
        let minimal: ServerInfo = serde_json::from_value(serde_json::json!({
            "serverId": "server",
            "name": "PINVOU Knowledge",
            "version": "0.0.0",
            "protocolVersion": 2,
            "ready": true,
        }))
        .unwrap();
        assert!(!minimal.initialized);
        assert_eq!(minimal.model, "");
    }

    #[test]
    fn row_models_keep_legacy_fields_on_the_wire() {
        let collection = Collection {
            id: 1,
            name: "c".into(),
            description: None,
            status: "ok".into(),
            doc_count: 0,
            chunk_count: 0,
            total_bytes: 0,
            created_at: 0,
            updated_at: 0,
            deleted_at: None,
        };
        let document = Document {
            id: 1,
            collection_id: 1,
            name: "d".into(),
            ext: None,
            size: 0,
            sha256: String::new(),
            status: "ok".into(),
            n_chunks: 0,
            created_at: 0,
            updated_at: 0,
            deleted_at: None,
            error: None,
            parse_warnings: Vec::new(),
            already_exists: false,
        };
        let grant = DeviceGrant {
            id: "g".into(),
            name: "device".into(),
            scope: AccessScope::Read,
            created_at: 0,
            last_seen_at: None,
            revoked: false,
        };
        let request = JoinRequestRecord {
            id: "j".into(),
            device_name: "device".into(),
            status: JoinRequestStatus::Pending,
            scope: None,
            share_id: None,
            device_id: None,
            created_at: 0,
            expires_at: 0,
            resolved_at: None,
        };
        let collection = serde_json::to_value(&collection).unwrap();
        let document = serde_json::to_value(&document).unwrap();
        let grant = serde_json::to_value(&grant).unwrap();
        let request = serde_json::to_value(&request).unwrap();
        for (json, key) in [
            (&collection, "totalBytes"),
            (&document, "createdAt"),
            (&document, "updatedAt"),
            (&grant, "createdAt"),
            (&grant, "lastSeenAt"),
            (&request, "resolvedAt"),
        ] {
            assert!(json.get(key).is_some(), "legacy key missing on wire: {key}");
        }
    }

    // parseWarnings is a new optional wire key: a complete index (empty
    // warnings) must not appear on the wire at all (legacy clients have zero
    // awareness of it); a partial index sends parseWarnings, and a missing key
    // from a legacy server falls back to an empty serde default so a new
    // client never misreads a missing key as having warnings.
    #[test]
    fn document_parse_warnings_stay_off_the_wire_until_partial() {
        let mut document = Document {
            id: 1,
            collection_id: 1,
            name: "d.xlsx".into(),
            ext: Some("xlsx".into()),
            size: 0,
            sha256: String::new(),
            status: "ready".into(),
            n_chunks: 1,
            created_at: 0,
            updated_at: 0,
            deleted_at: None,
            error: None,
            parse_warnings: vec!["Worksheet broken was skipped: overflow".into()],
            already_exists: false,
        };
        let partial = serde_json::to_value(&document).unwrap();
        assert_eq!(
            partial.get("parseWarnings"),
            Some(&serde_json::Value::from(vec![
                "Worksheet broken was skipped: overflow".to_string()
            ])),
            "a partial index must carry its warnings on the wire"
        );
        document.parse_warnings.clear();
        let complete = serde_json::to_value(&document).unwrap();
        assert!(
            complete.get("parseWarnings").is_none(),
            "a complete index must not add the key to the wire at all"
        );
        // A legacy server (1.0.4 and earlier) never sends this key: a missing
        // key deserializes to empty warnings.
        let legacy: Document = serde_json::from_value(serde_json::json!({
            "id": 1,
            "collectionId": 1,
            "name": "d.xlsx",
            "ext": "xlsx",
            "size": 0,
            "sha256": "",
            "status": "ready",
            "nChunks": 1,
            "deletedAt": null,
            "error": null,
        }))
        .unwrap();
        assert!(
            legacy.parse_warnings.is_empty(),
            "missing key from a legacy server must deserialize as no warnings"
        );
    }

    // 回收站文档条目的官方线形:collectionName 与文档字段并列在同一层
    // (serde(flatten) 摊平),绝不能出现嵌套 "document" 包装——其他测试
    // 都经同一 Rust 结构往返,改回嵌套序列化它们依然全绿,只有对着
    // 官方形状的裸 JSON 断言能抓住这种漂移。反序列化方向同时钉住官方
    // 载荷缺 createdAt/updatedAt(serde default 占位)时的兼容。
    #[test]
    fn trashed_document_keeps_the_flat_official_wire_shape() {
        let entry = TrashedDocument {
            document: Document {
                id: 7,
                collection_id: 3,
                name: "d.txt".into(),
                ext: Some("txt".into()),
                size: 4,
                sha256: "sha".into(),
                status: "ok".into(),
                n_chunks: 1,
                created_at: 0,
                updated_at: 0,
                deleted_at: Some(123),
                error: None,
                parse_warnings: Vec::new(),
                already_exists: false,
            },
            collection_name: "知识集".into(),
        };
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            json.get("collectionName"),
            Some(&serde_json::Value::from("知识集"))
        );
        assert_eq!(json.get("collectionId"), Some(&serde_json::Value::from(3)));
        assert!(
            json.get("document").is_none(),
            "nested wrapper would break official hosts"
        );
        let canned: TrashedDocument = serde_json::from_value(serde_json::json!({
            "id": 7,
            "collectionId": 3,
            "name": "d.txt",
            "ext": "txt",
            "size": 4,
            "sha256": "sha",
            "status": "ok",
            "nChunks": 1,
            "deletedAt": 123,
            "error": null,
            "collectionName": "知识集",
        }))
        .unwrap();
        assert_eq!(canned, entry);
    }

    #[test]
    fn search_hit_keeps_score_on_the_wire() {
        let hit = SearchHit {
            collection_id: 1,
            document_id: 2,
            document_name: "d".into(),
            text: "匹配文本".into(),
            ord: 0,
            score: 0.5,
        };
        let json = serde_json::to_value(&hit).unwrap();
        assert!(
            json.get("score").is_some(),
            "legacy key missing on wire: score"
        );
        // 缺键对已带 #[serde(default)] 的新客户端无害。
        let minimal: SearchHit = serde_json::from_value(serde_json::json!({
            "collectionId": 1,
            "documentId": 2,
            "documentName": "d",
            "text": "匹配文本",
            "ord": 0,
        }))
        .unwrap();
        assert_eq!(minimal.score, 0.0);
    }
}
