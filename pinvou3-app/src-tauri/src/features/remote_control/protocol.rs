use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u8 = 2;

/// The long-lived desktop endpoint credentials persisted in
/// `~/.pinvou3/web-access.json`.
///
/// `access_token` is safe to put in the browser URL fragment.  The
/// `desktop_secret` is never returned to the UI and is only used to prove the
/// desktop role to the relay.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAccessConfig {
    pub relay_url: String,
    pub endpoint_id: String,
    pub access_token: String,
    pub desktop_secret: String,
    /// Desktop-owned consent for binding arbitrary host directories to Web
    /// code Sessions. Legacy configs fail closed until the desktop user
    /// explicitly enables access again.
    #[serde(default)]
    pub allow_host_workspace: bool,
}

// Debug is implemented by hand so logs and panic messages can never carry the
// plaintext credentials (`{:?}`-derived Debug would print every field).
impl std::fmt::Debug for WebAccessConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebAccessConfig")
            .field("relay_url", &self.relay_url)
            .field("endpoint_id", &self.endpoint_id)
            .field("access_token", &"[redacted]")
            .field("desktop_secret", &"[redacted]")
            .field("allow_host_workspace", &self.allow_host_workspace)
            .finish()
    }
}

/// url 内嵌 `token=` 片段、qr_data_url 是同一配对 URL 的二维码——与
/// [`WebAccessConfig`] 同口径手写 Debug,`{:?}` 日志/panic 不得携带它们。
#[derive(Clone, Serialize, Deserialize)]
pub struct WebAccessInfo {
    pub endpoint_id: String,
    pub url: String,
    pub qr_data_url: Option<String>,
    pub status: WebAccessStatusKind,
    /// How this operation disposed of the old credential's remote-revocation
    /// intent (set for rotate, i.e. the refresh path; None otherwise — stop
    /// reports its disposition through [`WebAccessStopOutcome`]): on a full
    /// queue the intent has nowhere to land, so the caller receives not a
    /// vague Ok but an explicitly incomplete "local rotate done, remote
    /// revocation not landed" result. Optional so existing JSON
    /// deserialization is unaffected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_disposition: Option<WebAccessRevocationDisposition>,
}

/// Disposition of the old credential's remote-revocation intent.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WebAccessRevocationDisposition {
    /// Persisted into the pending queue; the post-restart replay keeps
    /// retrying it.
    Queued,
    /// Queue full: the revocation intent has nowhere to land, and the old
    /// endpoint stays joinable until it expires at the relay or is cleaned
    /// up manually.
    DeferredFullQueue,
    /// No pre-existing endpoint, nothing to revoke.
    NotNeeded,
}

/// Explicit stop-operation outcome: the local stop (config deletion,
/// endpoint teardown) always completes, and `revocation` truthfully reports
/// where the old credential's remote-revocation intent landed (`DeferredFullQueue`
/// when the queue is full — manual cleanup or relay expiry then applies).
#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct WebAccessStopOutcome {
    pub revocation: WebAccessRevocationDisposition,
}

impl std::fmt::Debug for WebAccessInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebAccessInfo")
            .field("endpoint_id", &self.endpoint_id)
            .field("url", &"[redacted]")
            .field("qr_data_url", &"[redacted]")
            .field("status", &self.status)
            .finish()
    }
}

/// 字段口径同 [`WebAccessInfo`]。
#[derive(Clone, Serialize, Deserialize)]
pub struct WebAccessStatus {
    pub active: bool,
    pub endpoint_id: Option<String>,
    pub url: Option<String>,
    pub qr_data_url: Option<String>,
    pub status: WebAccessStatusKind,
    pub relay_url: String,
    pub web_client_connected: bool,
    pub host_workspace_authorized: bool,
    pub last_error: Option<String>,
    /// 注册终结码对应的稳定恢复码(`rotate_credentials` / `rotate_recover_config`
    /// / `update_desktop`):SettingsView 据此映射三语恢复文案,缺失时回退展示
    /// 原样 `last_error`。可缺省:旧配置/旧状态快照反序列化不受影响。
    #[serde(default)]
    pub last_error_code: Option<String>,
}

/// 事件通道的瘦身视图(round-8 复审 P2):`web_access:status` 事件载荷剥掉
/// token 载体字段——`url`(内嵌 `token=` 片段)、`qr_data_url`(同一配对 URL
/// 的二维码)与 `endpoint_id`。事件分发是"发送端按 label 寻址"(emit_to),
/// 接收方无法校验来源;配对凭据只保留在 `web_access_status` invoke 路径上
/// ——那里有 `require_main_webview` 的调用方校验,只有主 WebView 拿得到
/// 全量。事件只承担"状态有变化"的信号职责,前端收到后自行走 invoke 拉取。
pub fn event_view(status: &WebAccessStatus) -> WebAccessStatus {
    WebAccessStatus {
        active: status.active,
        endpoint_id: None,
        url: None,
        qr_data_url: None,
        status: status.status.clone(),
        relay_url: String::new(),
        web_client_connected: status.web_client_connected,
        host_workspace_authorized: status.host_workspace_authorized,
        last_error: status.last_error.clone(),
        last_error_code: status.last_error_code.clone(),
    }
}

impl std::fmt::Debug for WebAccessStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebAccessStatus")
            .field("active", &self.active)
            .field("endpoint_id", &self.endpoint_id)
            .field("url", &"[redacted]")
            .field("qr_data_url", &"[redacted]")
            .field("status", &self.status)
            .field("relay_url", &self.relay_url)
            .field("web_client_connected", &self.web_client_connected)
            .field("host_workspace_authorized", &self.host_workspace_authorized)
            .field("last_error", &self.last_error)
            .field("last_error_code", &self.last_error_code)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebAccessStatusKind {
    Idle,
    ConnectingRelay,
    WaitingWebClient,
    WebClientConnected,
    WebClientDisconnected,
    Revoked,
    Stopped,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_config_round_trips_without_schema_ambiguity() {
        let config = WebAccessConfig {
            relay_url: "wss://example.test/ws".into(),
            endpoint_id: "ep_123".into(),
            access_token: "browser-token".into(),
            desktop_secret: "desktop-secret".into(),
            allow_host_workspace: true,
        };
        let json = serde_json::to_string(&config).expect("serialize config");
        let decoded: WebAccessConfig = serde_json::from_str(&json).expect("parse config");
        assert_eq!(decoded, config);
        assert!(json.contains("endpoint_id"));
        assert!(decoded.allow_host_workspace);
    }

    #[test]
    fn legacy_config_does_not_implicitly_authorize_host_workspaces() {
        let decoded: WebAccessConfig = serde_json::from_str(
            r#"{
                "relay_url":"wss://example.test/ws",
                "endpoint_id":"ep_123",
                "access_token":"browser-token",
                "desktop_secret":"desktop-secret"
            }"#,
        )
        .expect("parse legacy config");
        assert!(!decoded.allow_host_workspace);
    }

    #[test]
    fn protocol_version_is_v2() {
        assert_eq!(PROTOCOL_VERSION, 2);
    }

    #[test]
    fn config_debug_output_never_contains_plaintext_credentials() {
        let config = WebAccessConfig {
            relay_url: "wss://example.test/ws".into(),
            endpoint_id: "ep_123".into(),
            access_token: "browser-token-secret-value".into(),
            desktop_secret: "desktop-secret-value".into(),
            allow_host_workspace: true,
        };
        let rendered = format!("{config:?}");
        assert!(
            rendered.contains("ep_123"),
            "non-secret fields stay visible"
        );
        assert!(!rendered.contains("browser-token-secret-value"));
        assert!(!rendered.contains("desktop-secret-value"));
        assert!(rendered.contains("[redacted]"));

        // status/info 的 url 内嵌 token 片段、qr 是同一 URL 的二维码:
        // Debug 同口径不得携带,防止下一个 log::debug!("{status:?}") 泄密。
        let token = "browser-token-secret-value";
        let info = WebAccessInfo {
            endpoint_id: "ep_123".into(),
            url: format!("https://relay.test/pinvou3/remote/#endpoint=ep_123&token={token}"),
            qr_data_url: Some(format!("data:image/png;base64,{token}")),
            status: WebAccessStatusKind::WaitingWebClient,
            revocation_disposition: None,
        };
        let rendered = format!("{info:?}");
        assert!(
            rendered.contains("ep_123"),
            "non-secret fields stay visible"
        );
        assert!(
            !rendered.contains(token),
            "info debug must redact url/qr: {rendered}"
        );
        assert!(rendered.contains("[redacted]"));

        let status = WebAccessStatus {
            active: true,
            endpoint_id: Some("ep_123".into()),
            url: Some(format!("https://relay.test/pinvou3/remote/#token={token}")),
            qr_data_url: Some(format!("data:image/png;base64,{token}")),
            status: WebAccessStatusKind::WaitingWebClient,
            relay_url: "wss://relay.test/ws".into(),
            web_client_connected: false,
            host_workspace_authorized: true,
            last_error: None,
            last_error_code: None,
        };
        let rendered = format!("{status:?}");
        assert!(
            rendered.contains("ep_123"),
            "non-secret fields stay visible"
        );
        assert!(
            !rendered.contains(token),
            "status debug must redact url/qr: {rendered}"
        );
        assert!(rendered.contains("[redacted]"));
    }

    /// 事件瘦身视图钉(round-8 复审 P2):`event_view` 必须剥掉全部 token
    /// 载体字段(url/qr_data_url/endpoint_id),且序列化结果不含配对 URL
    /// 原文——事件分发接收方无法校验来源,凭据只允许留在
    /// `require_main_webview` 门后的 invoke 路径。
    #[test]
    fn event_view_strips_every_pairing_credential() {
        let token = "browser-token-secret-value";
        let status = WebAccessStatus {
            active: true,
            endpoint_id: Some("ep_123".into()),
            url: Some(format!("https://relay.test/pinvou3/remote/#token={token}")),
            qr_data_url: Some(format!("data:image/png;base64,{token}")),
            status: WebAccessStatusKind::WebClientConnected,
            relay_url: "wss://relay.test/ws".into(),
            web_client_connected: true,
            host_workspace_authorized: true,
            last_error: None,
            last_error_code: None,
        };
        let view = event_view(&status);
        assert!(
            view.url.is_none(),
            "event view must not carry the pairing URL"
        );
        assert!(
            view.qr_data_url.is_none(),
            "event view must not carry the QR"
        );
        assert!(
            view.endpoint_id.is_none(),
            "event view must not carry the endpoint id"
        );
        assert!(
            view.relay_url.is_empty(),
            "event view must not carry the relay url"
        );
        // 非敏感指示字段原样保留:前端据此维持桌面指示与远端状态同步。
        assert!(view.active);
        assert_eq!(view.status, WebAccessStatusKind::WebClientConnected);
        assert!(view.web_client_connected);
        assert!(view.host_workspace_authorized);
        // 序列化层面的终验:载荷字符串不得含 token/配对 URL/中继地址原文。
        let json = serde_json::to_string(&view).expect("serialize event view");
        assert!(
            !json.contains(token),
            "event payload must not carry the token: {json}"
        );
        assert!(
            !json.contains("relay.test"),
            "event payload must not carry the pairing/relay origin: {json}"
        );
    }
}
