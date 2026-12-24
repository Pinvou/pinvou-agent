// architecture-guard: allow-target-cfg -- the 0600 permission pins assert POSIX mode bits (PermissionsExt), which only exist on unix; the tests are cfg(unix)-gated and no platform behavior leaks into shared code.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agent_client_protocol::schema::v1::{
    SessionNotification, SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate,
};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};

use super::attachments::CodexDisplayAttachment;

const EVENT_VERSION: u32 = 1;
const TIMELINE_FILE: &str = "acp-timeline.jsonl";
const STATE_FILE: &str = "acp-state.json";
/// Leaves headroom for the remote event/RPC envelope below the 2 MiB Relay cap.
const MAX_WEB_ACP_EVENT_BYTES: usize = 1_750_000;
const HOST_PATH_REDACTION: &str = "[host path omitted]";
/// Upper bound for waiting on a missing predecessor sequence before ordered
/// Web delivery skips the gap and keeps the session pipeline responsive.
const WEB_DELIVERY_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Buffered append window for the cached timeline handle. Between the
/// synchronous turn-boundary flushes below, the BufWriter reaches the OS at
/// least once per full window, so streamed chunk bytes never linger unbounded.
const TIMELINE_APPEND_BUFFER_BYTES: usize = 64 * 1024;
/// Tail window parsed for the resume sequence when a session reopens;
/// journals larger than it skip everything before the window
/// (see `load_timeline_last_seq`).
const TIMELINE_TAIL_BYTES: u64 = 256 * 1024;

/// The journal's crash-recovery anchors flush synchronously: resume and
/// orphan-turn recovery read them after a crash, so they must never depend
/// on buffered chunk bytes. `cancel_requested` flushes too: it exists to
/// record that the user asked to stop a turn the agent may never answer,
/// which is exactly the window an app crash would otherwise erase it from.
/// Everything else rides the TIMELINE_APPEND_BUFFER_BYTES window.
fn flushes_timeline_synchronously(event_type: &str) -> bool {
    matches!(
        event_type,
        "turn_started" | "turn_completed" | "cancel_requested"
    )
}

/// Codex ACP 页面唯一消费的事件合同。
///
/// 该合同刻意不复用 `chat:*`：ACP 的 reasoning、tool update、permission、
/// plan、mode 和 config 都保留原始协议字段，工作会话 UI 无需理解这些语义。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpEventEnvelope {
    pub version: u32,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub seq: u64,
    pub timestamp: String,
    pub event: AcpEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: Value,
}

/// Build the ACP timeline payload that may cross the Web remote-control
/// boundary. The desktop timeline and native event remain lossless; WebUI
/// receives the same user-visible event shape without adapter metadata,
/// credentials, environment snapshots, or hidden diagnostic fields.
fn project_acp_event_for_web(event: &AcpEventEnvelope) -> AcpEventEnvelope {
    let mut projected = event.clone();
    projected.event.data =
        project_acp_event_data_for_web(&projected.event.event_type, projected.event.data);
    projected
}

/// Project an event into a transport-safe, size-bounded representation. The
/// event identity and ordering fields are always retained so one large tool
/// result cannot make the rest of a Web timeline unreachable.
fn project_acp_event_for_web_bounded(
    event: &AcpEventEnvelope,
    max_bytes: usize,
) -> AcpEventEnvelope {
    let projected = project_acp_event_for_web(event);
    let original_bytes = serialized_len(&projected);
    if original_bytes <= max_bytes {
        return projected;
    }

    for (max_string_bytes, max_collection_items) in [
        (128 * 1024, 256),
        (32 * 1024, 128),
        (8 * 1024, 64),
        (2 * 1024, 32),
    ] {
        let mut candidate = projected.clone();
        candidate.event.data =
            truncate_web_value(candidate.event.data, max_string_bytes, max_collection_items);
        mark_web_projection_truncated(&mut candidate.event.data, original_bytes);
        if serialized_len(&candidate) <= max_bytes {
            return candidate;
        }
    }

    let mut fallback = projected;
    fallback.event.data = minimal_truncated_event_data(&fallback.event.data, original_bytes);
    if serialized_len(&fallback) > max_bytes {
        fallback.event.data = json!({
            "webProjection": {
                "truncated": true,
                "originalBytes": original_bytes,
            }
        });
    }
    fallback
}

pub(crate) fn project_acp_value_for_web(value: Value) -> Value {
    sanitize_web_value(value)
}

pub fn project_acp_permission_request_for_web(value: Value) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut projected = serde_json::Map::new();
    if let Some(tool_call) = values.remove("toolCall") {
        projected.insert("toolCall".into(), project_tool_update_for_web(tool_call));
    }
    if let Some(Value::Array(options)) = values.remove("options") {
        projected.insert(
            "options".into(),
            Value::Array(
                options
                    .into_iter()
                    .map(|option| project_allowed_fields(option, &["optionId", "name", "kind"]))
                    .collect(),
            ),
        );
    }
    Value::Object(projected)
}

pub fn project_acp_elicitation_request_for_web(value: Value) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut projected = serde_json::Map::new();
    for key in ["mode", "message"] {
        if let Some(value) = values.remove(key) {
            projected.insert(key.into(), sanitize_web_value(value));
        }
    }
    if let Some(schema) = values.remove("requestedSchema") {
        projected.insert("requestedSchema".into(), sanitize_web_schema(schema));
    }
    Value::Object(projected)
}

fn project_acp_event_data_for_web(event_type: &str, value: Value) -> Value {
    match event_type {
        "user_message" => project_allowed_fields(value, &["content", "attachments"]),
        "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
            project_protocol_update(value, &["content", "_meta"])
        }
        "tool_call" | "tool_call_update" => project_protocol_tool_update(value),
        "plan" => project_protocol_update(value, &["entries"]),
        "available_commands" => project_protocol_update(value, &["availableCommands"]),
        "usage" => project_protocol_update(value, &["used", "size"]),
        "permission_requested" => project_permission_event(value),
        "elicitation_requested" => project_elicitation_event(value),
        "permission_resolved" => {
            project_allowed_fields(value, &["toolCallId", "optionId", "outcome"])
        }
        "elicitation_resolved" => {
            project_allowed_fields(value, &["elicitationId", "action", "reason"])
        }
        "config_change_applied" => {
            project_allowed_fields(value, &["configId", "valueId", "message"])
        }
        "turn_started" | "turn_completed" => {
            project_allowed_fields(value, &["status", "error", "message", "recoveryReason"])
        }
        // Turn-watchdog and adapter runtime notices expose host-owned protocol
        // fields only. `detail` contains raw adapter stderr, including absolute
        // paths in field evidence and potentially gateway bodies or credentials.
        // Keep it local for the desktop card and `codex-acp.log`; Relay must not
        // forward untrusted text.
        "runtime_notice" => project_allowed_fields(value, &["kind"]),
        // runtime_ready is a signal; the Web client fetches the authoritative
        // session info separately and does not need adapter capabilities here.
        "runtime_ready" => Value::Object(serde_json::Map::new()),
        // Unknown future events stay ordered but do not automatically acquire
        // permission to expose an adapter-defined payload across the Relay.
        _ => json!({ "webProjection": { "omitted": true } }),
    }
}

fn project_protocol_update(value: Value, allowed_update_fields: &[&str]) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let Some(update) = values.remove("update") else {
        return Value::Object(serde_json::Map::new());
    };
    json!({ "update": project_allowed_fields(update, allowed_update_fields) })
}

fn project_protocol_tool_update(value: Value) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let Some(update) = values.remove("update") else {
        return Value::Object(serde_json::Map::new());
    };
    json!({ "update": project_tool_update_for_web(update) })
}

fn project_tool_update_for_web(value: Value) -> Value {
    project_allowed_fields(
        value,
        &[
            "toolCallId",
            "title",
            "kind",
            "status",
            "content",
            "locations",
            "rawInput",
            "rawOutput",
            "inputTokens",
            "_meta",
        ],
    )
}

fn project_permission_event(value: Value) -> Value {
    project_request_event(value, "toolCallId", project_acp_permission_request_for_web)
}

fn project_elicitation_event(value: Value) -> Value {
    project_request_event(
        value,
        "elicitationId",
        project_acp_elicitation_request_for_web,
    )
}

fn project_request_event(
    value: Value,
    id_field: &str,
    project_request: fn(Value) -> Value,
) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut projected = serde_json::Map::new();
    if let Some(value) = values.remove(id_field) {
        projected.insert(id_field.into(), sanitize_web_value(value));
    }
    if let Some(value) = values.remove("request") {
        projected.insert("request".into(), project_request(value));
    }
    Value::Object(projected)
}

fn project_allowed_fields(value: Value, allowed: &[&str]) -> Value {
    let Value::Object(mut values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut projected = serde_json::Map::new();
    for key in allowed {
        let Some(value) = values.remove(*key) else {
            continue;
        };
        let value = if *key == "_meta" {
            project_web_ui_metadata(&value).unwrap_or(Value::Null)
        } else {
            sanitize_web_value(value)
        };
        if !value.is_null() {
            projected.insert((*key).to_string(), value);
        }
    }
    Value::Object(projected)
}

fn sanitize_web_value(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(sanitize_web_value).collect()),
        Value::Object(values) => {
            let mut projected = serde_json::Map::new();
            for (key, value) in values {
                if web_redacted_key(&key) || absolute_host_path_fragment_start(&key).is_some() {
                    continue;
                }
                if key.eq_ignore_ascii_case("error") {
                    if let Value::String(message) = value {
                        projected.insert(key, Value::String(sanitize_web_string(&message)));
                    }
                    continue;
                }
                // Only the ACP elicitation schema may preserve arbitrary
                // property names (for example a field literally named
                // `password`). It is projected through a schema whitelist so
                // defaults/examples cannot smuggle credential values.
                if key == "requestedSchema" {
                    projected.insert(key, sanitize_web_schema(value));
                    continue;
                }
                if key == "_meta" {
                    if let Some(metadata) = project_web_ui_metadata(&value) {
                        projected.insert(key, metadata);
                    }
                    continue;
                }
                if web_path_key(&key) {
                    projected.insert(key, sanitize_web_path_value(value));
                    continue;
                }
                projected.insert(key, sanitize_web_value(value));
            }
            Value::Object(projected)
        }
        Value::String(message) => Value::String(sanitize_web_string(&message)),
        scalar => scalar,
    }
}

fn sanitize_web_string(message: &str) -> String {
    if let Some(path_start) = absolute_host_path_fragment_start(message) {
        let visible_prefix =
            crate::platform::credential_store::redact_secret(&message[..path_start]);
        return format!("{visible_prefix}{HOST_PATH_REDACTION}");
    }
    crate::platform::credential_store::redact_secret(message)
}

fn web_path_key(key: &str) -> bool {
    ["cwd", "path", "filePath", "workspacePath"]
        .iter()
        .any(|candidate| key.eq_ignore_ascii_case(candidate))
}

fn sanitize_web_path_value(value: Value) -> Value {
    match value {
        Value::String(path) => {
            let display = if absolute_host_path(&path) {
                path.trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .find(|component| !component.is_empty())
                    .unwrap_or("workspace")
            } else {
                &path
            };
            Value::String(sanitize_web_string(display))
        }
        other => sanitize_web_value(other),
    }
}

fn absolute_host_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    std::path::Path::new(path).is_absolute()
        // ACP timelines can be reopened on a different OS. Windows path
        // parsing does not classify a single-leading-slash POSIX path as
        // absolute, so retain only its basename instead of treating it as a
        // relative value and redacting the whole field later.
        || path.starts_with('/')
        || path.starts_with("\\\\")
        || path.starts_with("//")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

/// Detect absolute host paths embedded in otherwise free-form adapter text.
/// Explicit path fields retain a basename through `sanitize_web_path_value`;
/// free-form strings fail closed because path boundaries with quoting and
/// spaces cannot be reconstructed safely from arbitrary shell output.
fn absolute_host_path_fragment_start(message: &str) -> Option<usize> {
    let bytes = message.as_bytes();
    let starts_at_boundary = |index: usize| {
        index == 0
            || bytes[index - 1].is_ascii_whitespace()
            || matches!(
                bytes[index - 1],
                b'\''
                    | b'"'
                    // Round-37 (folded separate ticket): backtick-quoted
                    // paths are agent markdown's routine formatting for
                    // file paths — without this boundary the fragment
                    // passed `sanitize_web_string` unredacted.
                    | b'`'
                    | b'('
                    | b'['
                    | b'{'
                    | b'='
                    | b':'
                    | b','
                    | b';'
                    | b'<'
                    | b'>'
                    | b'|'
                    | b'&'
            )
    };
    for index in 0..bytes.len() {
        if index + 5 < bytes.len()
            && bytes[index..index + 5].eq_ignore_ascii_case(b"file:")
            && matches!(bytes[index + 5], b'/' | b'\\')
        {
            return Some(index);
        }
        if index + 2 < bytes.len()
            && starts_at_boundary(index)
            && bytes[index].is_ascii_alphabetic()
            && bytes[index + 1] == b':'
            && matches!(bytes[index + 2], b'/' | b'\\')
        {
            return Some(index);
        }
        if index + 1 < bytes.len()
            && starts_at_boundary(index)
            && bytes[index] == b'~'
            && matches!(bytes[index + 1], b'/' | b'\\')
        {
            return Some(index);
        }
        if index + 1 < bytes.len()
            && starts_at_boundary(index)
            && bytes[index] == b'\\'
            && bytes[index + 1] == b'\\'
        {
            return Some(index);
        }
        if bytes[index] != b'/' {
            continue;
        }
        if index + 1 < bytes.len() && bytes[index + 1] == b'/' {
            // `scheme://...` is a URL, while a leading or delimited `//...`
            // is a UNC-style host path.
            if index == 0 || bytes[index - 1] != b':' {
                return Some(index);
            }
            continue;
        }
        if starts_at_boundary(index) {
            return Some(index);
        }
    }
    None
}

fn sanitize_web_schema(value: Value) -> Value {
    let Value::Object(values) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut projected = serde_json::Map::new();
    for (key, value) in values {
        match key.as_str() {
            "properties" => {
                let Value::Object(properties) = value else {
                    continue;
                };
                let properties = properties
                    .into_iter()
                    .filter_map(|(name, definition)| {
                        (absolute_host_path_fragment_start(&name).is_none()
                            && definition.is_object())
                        .then(|| (name, sanitize_web_schema(definition)))
                    })
                    .collect();
                projected.insert(key, Value::Object(properties));
            }
            "oneOf" | "anyOf" | "allOf" => {
                let Value::Array(options) = value else {
                    continue;
                };
                projected.insert(
                    key,
                    Value::Array(options.into_iter().map(sanitize_web_schema).collect()),
                );
            }
            "items" => {
                projected.insert(key, sanitize_web_schema(value));
            }
            "_meta" => {
                if let Some(metadata) = project_web_ui_metadata(&value) {
                    projected.insert(key, metadata);
                }
            }
            // These are the JSON Schema fields consumed by the shared ACP
            // elicitation UI. `default`, `examples`, extension metadata, and
            // all unknown fields intentionally stay on the desktop.
            "type" | "title" | "description" | "format" | "required" | "enum" | "const"
            | "minLength" | "maxLength" | "minimum" | "maximum" | "minItems" | "maxItems"
            | "pattern" => {
                projected.insert(key, sanitize_web_value(value));
            }
            _ => {}
        }
    }
    Value::Object(projected)
}

fn project_web_ui_metadata(value: &Value) -> Option<Value> {
    let codex = value.get("codex")?.as_object()?;
    let mut visible = serde_json::Map::new();
    for key in [
        "phase",
        "isOtherAnswer",
        "questionId",
        "isOther",
        "isSecret",
    ] {
        let Some(value) = codex.get(key) else {
            continue;
        };
        let valid = match key {
            "phase" | "questionId" => value.is_string(),
            _ => value.is_boolean(),
        };
        if valid {
            visible.insert(key.to_string(), value.clone());
        }
    }
    if visible.is_empty() {
        None
    } else {
        Some(json!({ "codex": visible }))
    }
}

fn web_redacted_key(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_lowercase())
        .collect::<String>();
    if matches!(
        normalized.as_str(),
        "notificationmeta"
            | "diagnostic"
            | "diagnostics"
            | "debug"
            | "stack"
            | "backtrace"
            | "env"
            | "environment"
            | "environmentvariables"
            | "hiddenreasoning"
            | "reasoningsummaryraw"
            | "accesstoken"
            | "refreshtoken"
            | "authtoken"
            | "bearertoken"
            | "apikey"
            | "authorization"
            | "headers"
            | "httpheaders"
            | "requestheaders"
            | "responseheaders"
            | "cookie"
            | "cookies"
            | "credential"
            | "credentials"
            | "password"
            | "passphrase"
            | "privatekey"
            | "clientsecret"
            | "secret"
            | "token"
    ) {
        return true;
    }

    let safe_token_count = matches!(
        normalized.as_str(),
        "inputtokens"
            | "outputtokens"
            | "totaltokens"
            | "prompttokens"
            | "completiontokens"
            | "cachedtokens"
            | "tokencount"
    );
    [
        "apikey",
        "accesstoken",
        "refreshtoken",
        "authtoken",
        "bearertoken",
        "idtoken",
        "sessiontoken",
        "oauthtoken",
        "authorization",
        "clientsecret",
        "privatekey",
        "secretaccesskey",
        "accesskeyid",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
        || (normalized.contains("token") && !safe_token_count)
        || normalized.starts_with("password")
        || normalized.ends_with("password")
        || normalized.starts_with("passphrase")
        || normalized.ends_with("passphrase")
        || normalized.starts_with("secret")
        || normalized.ends_with("secret")
        || normalized.ends_with("credential")
        || normalized.ends_with("credentials")
        || normalized.ends_with("headers")
        || normalized.ends_with("cookies")
        || normalized.ends_with("environment")
        || normalized.ends_with("environmentvariables")
}

fn serialized_len(event: &AcpEventEnvelope) -> usize {
    serde_json::to_vec(event).map_or(usize::MAX, |value| value.len())
}

fn truncate_web_value(value: Value, max_string_bytes: usize, max_items: usize) -> Value {
    match value {
        Value::String(value) => Value::String(truncate_utf8(&value, max_string_bytes)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .take(max_items)
                .map(|value| truncate_web_value(value, max_string_bytes, max_items))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .take(max_items)
                .map(|(key, value)| (key, truncate_web_value(value, max_string_bytes, max_items)))
                .collect(),
        ),
        scalar => scalar,
    }
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let suffix = "\n… [Web output truncated]";
    let end = max_bytes.saturating_sub(suffix.len());
    format!(
        "{}{}",
        crate::platform::strings::truncate_utf8(value, end),
        suffix
    )
}

fn mark_web_projection_truncated(data: &mut Value, original_bytes: usize) {
    let marker = json!({
        "truncated": true,
        "originalBytes": original_bytes,
    });
    match data {
        Value::Object(values) => {
            values.insert("webProjection".into(), marker);
        }
        _ => {
            *data = json!({ "value": data.take(), "webProjection": marker });
        }
    }
}

fn minimal_truncated_event_data(data: &Value, original_bytes: usize) -> Value {
    let source = data.get("update").unwrap_or(data);
    let mut essential = serde_json::Map::new();
    if let Some(values) = source.as_object() {
        for key in ["toolCallId", "elicitationId", "title", "kind", "status"] {
            if let Some(value) = values.get(key) {
                essential.insert(key.into(), truncate_web_value(value.clone(), 1024, 16));
            }
        }
    }
    let marker = json!({
        "truncated": true,
        "originalBytes": original_bytes,
    });
    if data.get("update").is_some() {
        json!({ "update": essential, "webProjection": marker })
    } else {
        essential.insert("webProjection".into(), marker);
        Value::Object(essential)
    }
}

#[derive(Clone)]
pub struct EventBridge {
    app: AppHandle,
    pinvou_session_id: String,
    seq: Arc<AtomicU64>,
    turn_serial: Arc<AtomicU64>,
    current_turn: Arc<RwLock<Option<String>>>,
    event_order: Arc<Mutex<()>>,
    web_delivery: OrderedWebDelivery,
    tools: Arc<Mutex<HashMap<String, ToolCall>>>,
    timeline_writer: Arc<Mutex<TimelineWriter>>,
    /// Turn activity clock (see [`super::stall`]). Inbound notifications and
    /// permission/elicitation requests advance it. Host-side answers and
    /// cancellation also advance it through their pending request handles; a
    /// prompt response exits the stall loop without advancing this clock.
    activity: super::stall::ActivityClock,
}

#[derive(Clone)]
struct OrderedWebDelivery {
    last_seq: Arc<Mutex<u64>>,
    ready: Arc<Condvar>,
    wait_timeout: Arc<Duration>,
}

impl OrderedWebDelivery {
    fn new(last_seq: u64) -> Self {
        Self::with_wait_timeout(last_seq, WEB_DELIVERY_WAIT_TIMEOUT)
    }

    fn with_wait_timeout(last_seq: u64, wait_timeout: Duration) -> Self {
        Self {
            last_seq: Arc::new(Mutex::new(last_seq)),
            ready: Arc::new(Condvar::new()),
            wait_timeout: Arc::new(wait_timeout),
        }
    }

    fn deliver(&self, seq: u64, delivery: impl FnOnce()) {
        let mut last_seq = self.last_seq.lock();
        let deadline = Instant::now() + *self.wait_timeout;
        while seq > last_seq.saturating_add(1) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // A producer that dies between sequence allocation and
                // delivery must not block the session pipeline forever.
                // The skipped envelope leaves a seq hole in the live stream;
                // the Web client's envelope-seq gap detection heals it with a
                // debounced authoritative timeline resync, and the next
                // reconnect or session reopen refetches it as well.
                eprintln!(
                    "[acp] Web event delivery for sequence {seq} timed out waiting for sequence {}; skipping the gap",
                    last_seq.saturating_add(1)
                );
                break;
            }
            self.ready.wait_for(&mut last_seq, remaining);
        }
        if seq <= *last_seq {
            return;
        }
        delivery();
        *last_seq = seq;
        self.ready.notify_all();
    }
}

impl EventBridge {
    pub fn new(app: AppHandle, pinvou_session_id: String) -> Self {
        // Session reopen only needs the resume point; reading the journal tail
        // instead of parsing the whole file keeps reopen cheap for long
        // sessions, with a full-scan fallback when the tail is inconclusive.
        let last_seq = load_timeline_last_seq(&pinvou_session_id).unwrap_or(0);
        let timeline_writer = Arc::new(Mutex::new(TimelineWriter::new(&pinvou_session_id)));
        Self {
            app,
            pinvou_session_id,
            seq: Arc::new(AtomicU64::new(last_seq)),
            turn_serial: Arc::new(AtomicU64::new(0)),
            current_turn: Arc::new(RwLock::new(None)),
            event_order: Arc::new(Mutex::new(())),
            web_delivery: OrderedWebDelivery::new(last_seq),
            tools: Arc::new(Mutex::new(HashMap::new())),
            timeline_writer,
            activity: super::stall::new_activity_clock(),
        }
    }

    pub fn pinvou_session_id(&self) -> &str {
        &self.pinvou_session_id
    }

    /// Session activity handle sharing the same clock as [`super::stall::ActivityClock`].
    pub fn activity(&self) -> super::stall::ActivityClock {
        self.activity.clone()
    }

    /// Current turn ID, claimed by the closer through [`EventBridge::finish_turn_once`].
    pub fn current_turn_id(&self) -> Option<String> {
        self.current_turn.read().clone()
    }

    /// Record inbound Agent activity (notifications or permission/elicitation requests).
    pub fn note_agent_activity(&self) {
        super::stall::mark_activity(&self.activity);
    }

    /// Idempotent settlement: emit `turn_completed` only while this bridge owns the turn.
    ///
    /// Prompt response and watchdog settlement are independent paths. The late
    /// path must yield or the same turn would get two terminal events.
    pub fn finish_turn_once(
        &self,
        turn_id: &str,
        status: &str,
        error: Option<&str>,
        recovery_reason: Option<&str>,
    ) -> bool {
        if !super::stall::claim_current_turn(&self.current_turn, turn_id) {
            return false;
        }
        let mut data = json!({ "status": status, "error": error });
        if let Some(reason) = recovery_reason {
            if let Value::Object(map) = &mut data {
                map.insert("recoveryReason".to_string(), json!(reason));
            }
        }
        self.emit_with_turn(Some(turn_id.to_string()), "turn_completed", data);
        true
    }

    pub fn begin_turn(&self, content: &str, attachments: &[CodexDisplayAttachment]) -> String {
        let serial = self.turn_serial.fetch_add(1, Ordering::AcqRel) + 1;
        let turn_id = format!("turn-{}-{serial}", Utc::now().timestamp_millis());
        *self.current_turn.write() = Some(turn_id.clone());
        self.emit_with_turn(
            Some(turn_id.clone()),
            "user_message",
            json!({
                "content": [{ "type": "text", "text": content }],
                "attachments": attachments,
            }),
        );
        self.emit_with_turn(
            Some(turn_id.clone()),
            "turn_started",
            json!({ "status": "running" }),
        );
        turn_id
    }

    /// Settle timeline turns that started but never finished as interrupted.
    ///
    /// ACP prompt futures and the current turn exist only in the host process.
    /// After the application is terminated, the Agent session can resume but
    /// the old prompt cannot be reattached. Leaving that turn running would
    /// keep the UI busy forever, while the resumed session has no old turn for
    /// `session/cancel` to address.
    ///
    /// This handles only orphaned turns already present in the timeline. A live
    /// same-process turn is settled by `prompt()` through `finish_turn_once()`.
    pub fn interrupt_orphaned_turns(&self, reason: &str) -> usize {
        // Orphan detection must pair turn_started/turn_completed events that
        // can live arbitrarily far apart, so this scan is inherently over the
        // full journal. Flush this bridge's append buffer first so the scan
        // reads the current on-disk state (turn boundaries are already
        // flushed synchronously; this only covers buffered chunk events).
        let _ = self.timeline_writer.lock().flush();
        let events = match load_timeline(&self.pinvou_session_id) {
            Ok(events) => events,
            Err(error) => {
                eprintln!(
                    "[pinvou3-app] inspect orphaned ACP turns failed for {}: {error:#}",
                    self.pinvou_session_id
                );
                return 0;
            }
        };
        let orphaned = orphaned_turn_ids(&events);
        for turn_id in &orphaned {
            self.emit_with_turn(
                Some(turn_id.clone()),
                "turn_completed",
                json!({
                    "status": "Interrupted",
                    "error": null,
                    "recoveryReason": reason,
                }),
            );
        }
        orphaned.len()
    }

    pub fn handle(&self, notification: SessionNotification) {
        // Every inbound session update proves the agent is alive for the silence watchdog.
        self.note_agent_activity();
        let meta = serde_json::to_value(notification.meta).unwrap_or(Value::Null);
        match notification.update {
            SessionUpdate::UserMessageChunk(chunk) => {
                self.emit_protocol("user_message_chunk", chunk, meta)
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.emit_protocol("agent_message_chunk", chunk, meta)
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.emit_protocol("agent_thought_chunk", chunk, meta)
            }
            SessionUpdate::ToolCall(call) => self.tool_call(call, meta),
            SessionUpdate::ToolCallUpdate(update) => self.tool_update(update, meta),
            SessionUpdate::Plan(plan) => self.emit_protocol("plan", plan, meta),
            SessionUpdate::AvailableCommandsUpdate(commands) => {
                self.emit_protocol("available_commands", commands, meta)
            }
            SessionUpdate::UsageUpdate(usage) => self.emit_protocol("usage", usage, meta),
            _ => {}
        }
    }

    fn emit_protocol<T: Serialize>(&self, event_type: &str, value: T, notification_meta: Value) {
        let data = json!({
            "update": serde_json::to_value(value).unwrap_or(Value::Null),
            "notificationMeta": notification_meta,
        });
        self.emit(event_type, data);
    }

    fn tool_call(&self, call: ToolCall, notification_meta: Value) {
        let id = call.tool_call_id.to_string();
        let input = call.raw_input.clone().unwrap_or_else(|| json!({}));
        crate::features::memory::record_turn_tool_start(
            &self.pinvou_session_id,
            &call.title,
            &input,
        );
        let terminal = is_terminal(call.status);
        self.tools.lock().insert(id.clone(), call.clone());
        self.emit_protocol("tool_call", call.clone(), notification_meta);
        if terminal {
            self.record_tool_complete(&call);
            // When the first notification is already terminal (no later
            // update), the tool_update removal path never runs; leaving the
            // entry here would pin its raw_input/raw_output until bridge
            // teardown.
            self.tools.lock().remove(&id);
        }
    }

    fn tool_update(&self, update: ToolCallUpdate, notification_meta: Value) {
        let id = update.tool_call_id.to_string();
        let mut completed = None;
        {
            let mut tools = self.tools.lock();
            if let Some(call) = tools.get_mut(&id) {
                call.update(update.fields.clone());
                if is_terminal(call.status) {
                    completed = Some(call.clone());
                }
            } else if let Ok(call) = ToolCall::try_from(update.clone()) {
                crate::features::memory::record_turn_tool_start(
                    &self.pinvou_session_id,
                    &call.title,
                    &call.raw_input.clone().unwrap_or_else(|| json!({})),
                );
                if is_terminal(call.status) {
                    completed = Some(call.clone());
                }
                tools.insert(id.clone(), call);
            }
        }
        self.emit_protocol("tool_call_update", update, notification_meta);
        if let Some(call) = completed {
            self.record_tool_complete(&call);
            self.tools.lock().remove(&id);
        }
    }

    fn record_tool_complete(&self, call: &ToolCall) {
        crate::features::memory::record_turn_tool_complete(
            &self.pinvou_session_id,
            &call.title,
            &call.raw_input.clone().unwrap_or_else(|| json!({})),
            matches!(call.status, ToolCallStatus::Completed),
        );
    }

    pub fn emit(&self, event_type: &str, data: Value) -> AcpEventEnvelope {
        self.emit_with_turn(self.current_turn.read().clone(), event_type, data)
    }

    pub(super) fn emit_with_turn(
        &self,
        turn_id: Option<String>,
        event_type: &str,
        data: Value,
    ) -> AcpEventEnvelope {
        // While the remote endpoint is active the projection must be built
        // even if the browser is momentarily disconnected: the journal
        // replays disconnect-window events on reconnect. Without an endpoint
        // at all, both projection cost and journal are skipped.
        let web_transport_active =
            crate::platform::app_events::has_active_app_event_transport(&self.app);
        let envelope = {
            // Sequence allocation, persistence, and native publication remain
            // one ordered unit. Potentially large Web projection and Relay
            // serialization happen after this lock is released.
            let _order = self.event_order.lock();
            let envelope = AcpEventEnvelope {
                version: EVENT_VERSION,
                session_id: self.pinvou_session_id.clone(),
                turn_id,
                seq: self.seq.fetch_add(1, Ordering::AcqRel) + 1,
                timestamp: Utc::now().to_rfc3339(),
                event: AcpEvent {
                    event_type: event_type.to_string(),
                    data,
                },
            };
            let flush_timeline = flushes_timeline_synchronously(event_type);
            if let Err(error) = self.append_timeline(&envelope, flush_timeline) {
                eprintln!(
                    "[pinvou3-app] append Codex ACP timeline failed for {}: {error:#}",
                    self.pinvou_session_id
                );
            }
            let last_status = match event_type {
                "turn_started" => Some("running"),
                "turn_completed" => envelope.event.data["status"].as_str(),
                "permission_requested" => Some("waiting_permission"),
                "permission_resolved" => Some("running"),
                "elicitation_requested" => Some("waiting_input"),
                "elicitation_resolved" => Some("running"),
                _ => None,
            };
            if let Some(status) = last_status {
                // state.lastSeq is a best-effort cursor: it is written outside
                // the journal flush set, so after a crash it may point past the
                // durable journal tail. No reader consumes it for resume today;
                // if one ever does, these event types must join the flush set.
                if let Err(error) = patch_acp_state(
                    &self.pinvou_session_id,
                    json!({ "lastStatus": status, "lastSeq": envelope.seq }),
                ) {
                    eprintln!(
                        "[pinvou3-app] update Codex ACP state failed for {}: {error:#}",
                        self.pinvou_session_id
                    );
                }
            }
            // The native desktop event remains lossless and in the exact same
            // order as its durable timeline entry.
            let _ = self.app.emit("acp:event", &envelope);
            envelope
        };

        let web_payload = web_transport_active.then(|| {
            serde_json::to_value(project_acp_event_for_web_bounded(
                &envelope,
                MAX_WEB_ACP_EVENT_BYTES,
            ))
        });
        self.web_delivery
            .deliver(envelope.seq, || match web_payload {
                Some(Ok(payload)) => {
                    crate::platform::app_events::forward_app_event(&self.app, "acp:event", payload)
                }
                Some(Err(error)) => {
                    eprintln!("[acp] serialize Web event projection failed: {error}")
                }
                None => {}
            });
        envelope
    }

    /// Append one envelope to the session journal through the cached handle.
    fn append_timeline(&self, event: &AcpEventEnvelope, flush_after: bool) -> Result<()> {
        self.timeline_writer.lock().append(event, flush_after)
    }

    /// Best-effort flush of the append buffer so journal readers outside the
    /// emit path (`AcpPool::timeline` / `AcpPool::web_timeline_page`) never
    /// observe a pre-buffer view of an active turn. Turn boundaries already
    /// flush synchronously; this only drains the buffered chunk window.
    /// Retirement paths additionally lean on this flush for their
    /// flush-before-reseed invariant, so a failure is logged (never fatal —
    /// the reader falls back to whatever is durable) rather than swallowed
    /// silently.
    pub fn flush_journal(&self) {
        if let Err(error) = self.timeline_writer.lock().flush() {
            // Log hygiene (CodeQL cleartext-logging convention): the IO error
            // never carries session ids or paths.
            eprintln!("[codex-acp] timeline journal flush failed: {error}");
        }
    }
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

fn orphaned_turn_ids(events: &[AcpEventEnvelope]) -> Vec<String> {
    let mut open = HashMap::<String, u64>::new();
    let mut ordered = events.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|event| event.seq);
    for envelope in ordered {
        let Some(turn_id) = envelope.turn_id.as_ref() else {
            continue;
        };
        match envelope.event.event_type.as_str() {
            "turn_started" => {
                open.entry(turn_id.clone()).or_insert(envelope.seq);
            }
            "turn_completed" => {
                open.remove(turn_id);
            }
            _ => {}
        }
    }
    let mut orphaned = open.into_iter().collect::<Vec<_>>();
    orphaned.sort_by_key(|(_, started_seq)| *started_seq);
    orphaned.into_iter().map(|(turn_id, _)| turn_id).collect()
}

fn timeline_path(session_id: &str) -> Result<PathBuf> {
    session_file_path(session_id, TIMELINE_FILE)
}

pub(crate) fn state_path(session_id: &str) -> Result<PathBuf> {
    session_file_path(session_id, STATE_FILE)
}

fn session_file_path(session_id: &str, filename: &str) -> Result<PathBuf> {
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        bail!("非法 Codex ACP session id");
    }
    Ok(crate::platform::paths::sessions_root()
        .join(session_id)
        .join(filename))
}

pub fn persist_acp_state(session_id: &str, mut state: Value) -> Result<()> {
    let path = state_path(session_id)?;
    if let Some(object) = state.as_object_mut() {
        object.insert("version".into(), json!(1));
        object.insert("pinvouSessionId".into(), json!(session_id));
        object.insert("updatedAt".into(), json!(Utc::now().to_rfc3339()));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::platform::filesystem::atomic_write_private(&path, &serde_json::to_vec_pretty(&state)?)?;
    Ok(())
}

/// Round-20 SF1: an unparseable acp-state.json used to be silently reset to
/// `{}` and the align convergence then reported `state_committed = true` — a
/// plain-success toast while the durable artifact just lost its
/// adapter/session/workspace sections. The reset still happens (the file is
/// corrupt; recovering a writable state is right), but it is logged and
/// surfaced to the align lane as a convergence failure (`sidecar_stale`),
/// never as clean success.
/// Concurrency residual (round-20 SF2, on record; class count corrected
/// round-38, sixth site named round-51): the acp-state.json
/// read-modify-write window is unlocked across six write call sites in
/// five logical classes (events lastStatus, operation_gate, the align
/// convergence patch, the spawn full rewrite, and the rebind translate
/// pass — whose detached-sweep retranslate tail shares the align writer,
/// giving the sixth site). A
/// milliseconds-wide interleave can drop one patch (e.g. the event lane's
/// stale read landing after align's narrower workspace patch resurrects the
/// wider pre-align root set — the over-grant direction, the exact scenario
/// `sidecar_stale` exists to surface). The file self-heals at the next
/// spawn (a full rewrite) and every writer persists atomically, so the
/// residual is documented rather than fenced: a per-session write lock
/// would serialize the event lane against align for a window the next
/// spawn collapses anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpStatePatchOutcome {
    /// The existing state parsed and the patch applied onto it.
    Clean,
    /// The existing state was unparseable and got reset before the patch —
    /// the callers that treat the file as load-bearing (align) must report
    /// a convergence failure.
    ResetCorrupt,
}

/// The acp-state.json durable keychain roots (round-29 M1): the ACP lane's
/// stale-delivery artifact — the align retry path compares this against the
/// target shape exactly like the native lane compares its sidecar.
/// `None` = no state file / unreadable / no workspace.roots array.
pub fn acp_state_workspace_roots(session_id: &str) -> Option<Vec<PathBuf>> {
    let path = state_path(session_id).ok()?;
    let raw = fs::read(&path).ok()?;
    let state: Value = serde_json::from_slice(&raw).ok()?;
    let roots = state.get("workspace")?.get("roots")?.as_array()?;
    Some(
        roots
            .iter()
            .filter_map(|root| root.as_str())
            .filter(|root| !root.is_empty())
            .map(PathBuf::from)
            .collect(),
    )
}

pub fn patch_acp_state_with_outcome(
    session_id: &str,
    patch: Value,
) -> Result<AcpStatePatchOutcome> {
    let path = state_path(session_id)?;
    let mut outcome = AcpStatePatchOutcome::Clean;
    let mut state = if path.exists() {
        // Round-26 minor 7: a session deleted between the exists() probe and
        // this read is a benign race (the sibling translate lane treats the
        // same NotFound this way) — report clean WITHOUT persisting, not an
        // Err that would surface as a spurious sidecar_stale, and not a
        // fresh write that would resurrect the artifact of a deleted session.
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AcpStatePatchOutcome::Clean);
            }
            Err(error) => return Err(anyhow::Error::new(error).context("read acp-state for patch")),
        };
        match serde_json::from_slice::<Value>(&raw) {
            Ok(state) => state,
            Err(error) => {
                // Log hygiene (CodeQL cleartext-logging convention): the
                // parse error never carries session ids or paths.
                eprintln!(
                    "[codex-acp] acp-state.json unparseable; resetting before patch: {error}"
                );
                outcome = AcpStatePatchOutcome::ResetCorrupt;
                json!({})
            }
        }
    } else {
        json!({})
    };
    let state_object = state
        .as_object_mut()
        .context("Codex ACP state 根节点不是对象")?;
    if let Some(patch_object) = patch.as_object() {
        for (key, value) in patch_object {
            state_object.insert(key.clone(), value.clone());
        }
    }
    persist_acp_state(session_id, state)?;
    Ok(outcome)
}

pub fn patch_acp_state(session_id: &str, patch: Value) -> Result<()> {
    patch_acp_state_with_outcome(session_id, patch).map(|_| ())
}

/// Rebind support (review #463 round-14 B2): translate the persisted
/// `workspace.path` of a session's acp-state.json through the caller's
/// mapping. `acp-state.json` is a persisted workspace-path lane of its own:
/// the boot recovery (`load_acp_recovery_record`) reads this field FIRST and
/// only falls back to `codex-workspace-baseline.json` when it is absent or
/// empty — so an untranslated state file preempts even a successfully
/// recaptured baseline and, if the agent index is later lost or corrupted,
/// re-inserts the record at the vanished root (the resurrection class the
/// other lanes close). Same load→patch→persist shape as
/// `SessionStore::rebase_workspace_artifact_paths`: a missing state file, a
/// missing/empty field, an unmapped path and an already-converged value all
/// persist nothing and report `false`; the path math (from→to) lives with
/// the caller, single-sourced with the other lanes.
pub fn translate_acp_state_workspace(
    session_id: &str,
    translate: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<bool> {
    let path = state_path(session_id)?;
    if !path.exists() {
        return Ok(false);
    }
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        // Round-20 minor 11: a session deleted between the exists() probe
        // and this read is a benign race, not a failed session.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(anyhow::Error::new(error).context("read acp-state for workspace rebind"));
        }
    };
    let mut state: Value = serde_json::from_slice(&raw)
        .with_context(|| "parse acp-state for workspace rebind".to_string())?;
    // Round-21 #14: BOTH durable workspace fields translate. The old shape
    // rewrote only `workspace.path`, leaving `workspace.roots` on its stale
    // `/from` spellings in the one artifact the design declares the sole
    // durable ACP survivor — after an index loss the boot recovery
    // re-inserted the pre-rebind root set, compose soft-kept the
    // now-unresolvable spellings and delivered them as additional roots
    // outside `to`, and the next spawn re-persisted them verbatim
    // (over-grant, self-perpetuating). The roots array now rides the same
    // mapping, mirroring the align convergence.
    //
    // Wrong-shape guard (round-22 minor 5, scope note round-24 minor 7): a
    // missing or non-object workspace carries nothing translatable and is
    // converged (Ok(false)) — the previous index-through-Null arms behaved
    // identically; an object workspace never panics through IndexMut.
    let mut changed = false;
    {
        let Some(workspace) = state.get_mut("workspace").and_then(|w| w.as_object_mut()) else {
            return Ok(false);
        };
        if let Some(current) = workspace
            .get("path")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            if let Some(next) = translate(&current) {
                if next != current {
                    workspace.insert(
                        "path".to_string(),
                        json!(next.to_string_lossy().to_string()),
                    );
                    changed = true;
                }
            }
        }
        if let Some(roots) = workspace.get_mut("roots").and_then(Value::as_array_mut) {
            for root in roots.iter_mut() {
                let Some(current) = root
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
                else {
                    continue;
                };
                let Some(next) = translate(&current) else {
                    continue;
                };
                if next != current {
                    *root = json!(next.to_string_lossy().to_string());
                    changed = true;
                }
            }
        }
        // Round-38 minor 3: the rebind reset the index provenance (SF6 — a
        // replacement keychain carries no grants), so the durable copy must
        // reset it too: an ancestor outside the rebind prefix otherwise
        // SURVIVES the translate in the stale field, and an index-loss
        // recovery would resurrect a grant the rebind just revoked (the
        // over-grant direction; bounded today by the recovery containment
        // filter, closed outright here).
        if workspace
            .get("explicit_ancestor_roots")
            .and_then(Value::as_array)
            .is_some_and(|entries| !entries.is_empty())
        {
            workspace.insert("explicit_ancestor_roots".to_string(), json!([]));
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    persist_acp_state(session_id, state)?;
    Ok(true)
}

/// Cached append handle for one session's ACP timeline journal.
///
/// `EventBridge` is the single writer for its session's journal and every
/// clone shares the same `Arc<Mutex<TimelineWriter>>`, so the open file is
/// kept across envelopes instead of paying an open/write/flush syscall trio
/// per streamed token. Readers are unaffected: lines are still appended as
/// whole newline-terminated JSON lines. Dropping the last bridge clone flushes
/// the remaining buffer best-effort (BufWriter Drop ignores errors and never
/// panics).
struct TimelineWriter {
    session_id: String,
    writer: Option<BufWriter<File>>,
}

impl TimelineWriter {
    fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            writer: None,
        }
    }

    fn append(&mut self, event: &AcpEventEnvelope, flush_after: bool) -> Result<()> {
        // Serialize first: a write failure then can only leave a torn line,
        // never a half-serialized event mixed into the retry below.
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        if let Err(error) = self.write_line(&line, flush_after) {
            // The cached handle may be stale (the journal file was removed
            // externally, or the descriptor broke): reopen once and retry.
            // Note this only covers error-producing breakage; rename-style
            // rotation keeps the old handle silently appending to the unlinked
            // inode until the next flush-point existence check re-anchors it.
            // A partially written line is skipped by readers as malformed,
            // the same way a crash mid-append is recovered.
            self.writer = None;
            self.open()?;
            self.write_line(&line, flush_after)
                .with_context(|| format!("failed to retry the ACP timeline write: {error}"))?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        match self.writer.as_mut() {
            Some(writer) => Ok(writer.flush()?),
            None => Ok(()),
        }
    }

    fn write_line(&mut self, line: &[u8], flush_after: bool) -> Result<()> {
        {
            let writer = self.writer_mut()?;
            writer.write_all(line)?;
            if flush_after {
                writer.flush()?;
            }
        }
        if flush_after && !self.journal_exists() {
            // POSIX appends into an externally removed file keep succeeding
            // into the unlinked inode without an error, so only the rare
            // flush points pay one existence check to re-anchor durability.
            // Reopening recreates the file; the just-flushed line stays lost
            // with the deleted journal instead of being duplicated.
            self.writer = None;
            self.open()?;
        }
        Ok(())
    }

    fn writer_mut(&mut self) -> Result<&mut BufWriter<File>> {
        if self.writer.is_none() {
            self.open()?;
        }
        self.writer
            .as_mut()
            .context("ACP timeline writer handle unavailable")
    }

    fn journal_exists(&self) -> bool {
        timeline_path(&self.session_id).is_ok_and(|path| path.exists())
    }

    fn open(&mut self) -> Result<()> {
        // Directory creation and open stay out of the per-envelope hot path;
        // they only run on first use and on reopen after a failure.
        let path = timeline_path(&self.session_id)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create ACP timeline directory {}",
                    parent.display()
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open ACP timeline {}", path.display()))?;
        self.writer = Some(BufWriter::with_capacity(TIMELINE_APPEND_BUFFER_BYTES, file));
        Ok(())
    }
}

pub fn load_timeline(session_id: &str) -> Result<Vec<AcpEventEnvelope>> {
    let path = timeline_path(session_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(&path)
        .with_context(|| format!("读取 ACP timeline {} 失败", path.display()))?;
    let mut events = Vec::new();
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line.with_context(|| format!("读取 ACP timeline 第 {} 行失败", index + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(event) => events.push(event),
            Err(error) => eprintln!(
                "[pinvou3-app] skip malformed ACP timeline line {} for {}: {error}",
                index + 1,
                session_id
            ),
        }
    }
    Ok(events)
}

/// Resolve the newest durable sequence by parsing only the journal tail.
///
/// Session reopen (`EventBridge::new`) only needs the resume point, which
/// always lives in the last complete line: sequence allocation and journal
/// appends happen under the bridge's ordering lock. Small files, unreadable
/// files, and tails without one complete parseable line fall back to the
/// authoritative full `load_timeline` scan.
fn load_timeline_last_seq(session_id: &str) -> Option<u64> {
    let path = match timeline_path(session_id) {
        Ok(path) => path,
        Err(_) => return None,
    };
    match load_timeline_last_seq_from_path(&path) {
        Ok(Some(seq)) => Some(seq),
        _ => load_timeline(session_id)
            .ok()
            .and_then(|events| events.last().map(|event| event.seq)),
    }
}

fn load_timeline_last_seq_from_path(path: &Path) -> Result<Option<u64>> {
    if !path.exists() {
        return Ok(None);
    }
    let file = fs::File::open(path)
        .with_context(|| format!("failed to open ACP timeline {}", path.display()))?;
    let file_len = file.metadata()?.len();
    if file_len == 0 {
        return Ok(None);
    }
    let from_tail = file_len > TIMELINE_TAIL_BYTES;
    let mut reader = BufReader::new(file);
    if from_tail {
        reader
            .seek(SeekFrom::Start(file_len - TIMELINE_TAIL_BYTES))
            .with_context(|| format!("failed to seek in ACP timeline {}", path.display()))?;
        // The window may open mid-line; skip to the next line boundary so
        // parsing starts at a whole event (one earlier line changes nothing:
        // the maximum seq sits at the end).
        let mut skipped = Vec::new();
        reader.read_until(b'\n', &mut skipped)?;
    }
    let mut last_seq: Option<u64> = None;
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            // A trailing fragment is an in-flight or crash-truncated append;
            // the event never completed durably, so it must not be resumed.
            break;
        }
        let Ok(event) = serde_json::from_slice::<AcpEventEnvelope>(&line) else {
            continue;
        };
        last_seq = Some(match last_seq {
            Some(current) => current.max(event.seq),
            None => event.seq,
        });
    }
    Ok(last_seq)
}

#[derive(Debug)]
pub(crate) struct WebAcpTimelineSlice {
    pub(crate) events: Vec<AcpEventEnvelope>,
    pub(crate) next_cursor: Option<u64>,
    pub(crate) has_more: bool,
}

/// Read one Web page directly from the append-only JSONL timeline. `cursor`
/// is the byte position returned by the previous page; older clients may omit
/// it and continue using `after_seq`, at the cost of scanning from the start.
pub(crate) fn load_web_timeline_page(
    session_id: &str,
    after_seq: u64,
    cursor: Option<u64>,
    limit: usize,
    max_page_bytes: usize,
    max_event_bytes: usize,
) -> Result<WebAcpTimelineSlice> {
    let path = timeline_path(session_id)?;
    load_web_timeline_page_from_path(
        &path,
        session_id,
        after_seq,
        cursor,
        limit,
        max_page_bytes,
        max_event_bytes,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_web_timeline_page_from_path(
    path: &Path,
    timeline_label: &str,
    after_seq: u64,
    cursor: Option<u64>,
    limit: usize,
    max_page_bytes: usize,
    max_event_bytes: usize,
) -> Result<WebAcpTimelineSlice> {
    if !path.exists() {
        return Ok(WebAcpTimelineSlice {
            events: Vec::new(),
            next_cursor: cursor,
            has_more: false,
        });
    }

    let mut file = fs::File::open(path)
        .with_context(|| format!("读取 ACP timeline {} 失败", path.display()))?;
    let file_len = file.metadata()?.len();
    let start = cursor.unwrap_or(0);
    if start > file_len {
        bail!("ACP timeline cursor 已失效");
    }
    if start > 0 {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut boundary = [0_u8; 1];
        file.read_exact(&mut boundary)?;
        if boundary[0] != b'\n' {
            bail!("ACP timeline cursor 未对齐事件边界");
        }
    }
    file.seek(SeekFrom::Start(start))?;

    let mut reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut page_bytes = 0usize;
    let mut resume_cursor = start;
    let mut has_more = false;
    let mut line_number = 0usize;
    loop {
        let line_start = reader.stream_position()?;
        let mut line = String::new();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            break;
        }
        line_number += 1;
        let line_end = reader.stream_position()?;
        // The journal writer may still be mid-line: an event larger than the
        // append buffer reaches the file in several writes. A concurrent
        // reader can briefly observe the final JSON fragment; never advance a
        // durable cursor past that incomplete event.
        if !line.ends_with('\n') {
            break;
        }
        if line.trim().is_empty() {
            resume_cursor = line_end;
            continue;
        }
        let event = match serde_json::from_str::<AcpEventEnvelope>(&line) {
            Ok(event) => event,
            Err(error) => {
                eprintln!(
                    "[pinvou3-app] skip malformed ACP timeline page line {} for {}: {error}",
                    line_number, timeline_label
                );
                resume_cursor = line_end;
                continue;
            }
        };
        if event.seq <= after_seq {
            resume_cursor = line_end;
            continue;
        }

        let event = project_acp_event_for_web_bounded(&event, max_event_bytes);
        let event_bytes = serde_json::to_vec(&event)?.len();
        if events.len() >= limit
            || (!events.is_empty() && page_bytes.saturating_add(event_bytes) > max_page_bytes)
        {
            // Do not consume this line: the returned cursor points immediately
            // after the last included/skipped line, so the next page rereads it.
            debug_assert!(line_start >= resume_cursor);
            has_more = true;
            break;
        }
        page_bytes = page_bytes.saturating_add(event_bytes);
        events.push(event);
        resume_cursor = line_end;
    }

    Ok(WebAcpTimelineSlice {
        next_cursor: Some(resume_cursor),
        events,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_TIMELINE_ID: AtomicU64 = AtomicU64::new(1);

    struct TempTimeline(PathBuf);

    impl TempTimeline {
        fn create(events: &[AcpEventEnvelope]) -> Self {
            let id = NEXT_TIMELINE_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "pinvou3-acp-timeline-{}-{id}.jsonl",
                std::process::id()
            ));
            let mut file = fs::File::create(&path).expect("create temporary ACP timeline");
            for event in events {
                serde_json::to_writer(&mut file, event).expect("serialize ACP timeline event");
                writeln!(file).expect("terminate ACP timeline line");
            }
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn append(&self, bytes: &[u8]) {
            OpenOptions::new()
                .append(true)
                .open(&self.0)
                .expect("open temporary ACP timeline")
                .write_all(bytes)
                .expect("append temporary ACP timeline");
        }
    }

    impl Drop for TempTimeline {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn event(seq: u64, turn_id: Option<&str>, event_type: &str) -> AcpEventEnvelope {
        AcpEventEnvelope {
            version: EVENT_VERSION,
            session_id: "session-1".into(),
            turn_id: turn_id.map(str::to_string),
            seq,
            timestamp: format!("2026-01-01T00:00:{seq:02}Z"),
            event: AcpEvent {
                event_type: event_type.into(),
                data: json!({}),
            },
        }
    }

    fn message_event(seq: u64, text: &str) -> AcpEventEnvelope {
        let mut event = event(seq, Some("turn-1"), "agent_message_chunk");
        event.event.data = json!({
            "update": {
                "content": {
                    "type": "text",
                    "text": text,
                }
            }
        });
        event
    }

    #[test]
    fn web_projection_keeps_visible_tool_data_and_removes_private_metadata() {
        let event = AcpEventEnvelope {
            version: 1,
            session_id: "session-1".into(),
            turn_id: Some("turn-1".into()),
            seq: 7,
            timestamp: "2026-08-03T00:00:00Z".into(),
            event: AcpEvent {
                event_type: "tool_call".into(),
                data: json!({
                    "notificationMeta": { "adapter": "private" },
                    "update": {
                        "toolCallId": "tool-1",
                        "title": "Read file",
                        "rawInput": {
                            "path": "README.md",
                            "cwd": "/home/alice/secret-project",
                            "filePath": "C:\\Users\\alice\\secret-project\\src\\main.rs",
                            "environment": { "HOME": "/private/home" },
                            "apiKey": "must-not-cross-web",
                            "access_token": "must-not-cross-web",
                            "OPENAI_API_KEY": "must-not-cross-web",
                            "x-api-key": "must-not-cross-web",
                            "id_token": "must-not-cross-web",
                            "custom_token_value": "must-not-cross-web",
                            "tokenCount": 7,
                            "aws_secret_access_key": "must-not-cross-web",
                            "request-headers": { "authorization": "must-not-cross-web" }
                        },
                        "locations": [
                            { "path": "/home/alice/secret-project/src/lib.rs", "line": 7 }
                        ],
                        "rawOutput": {
                            "text": "visible\n  output",
                            "message": "request used sk-web-secret-1234567890"
                        },
                        "_meta": {
                            "codex": { "phase": "analysis", "internal": "hidden" },
                            "adapter": { "trace": "hidden" }
                        },
                        "inputTokens": 42
                    }
                }),
            },
        };

        let projected = serde_json::to_value(project_acp_event_for_web(&event)).unwrap();
        assert!(projected["event"]["data"].get("notificationMeta").is_none());
        assert_eq!(
            projected["event"]["data"]["update"]["rawInput"]["path"],
            "README.md"
        );
        assert_eq!(
            projected["event"]["data"]["update"]["rawInput"]["cwd"],
            "secret-project"
        );
        assert_eq!(
            projected["event"]["data"]["update"]["rawInput"]["filePath"],
            "main.rs"
        );
        assert_eq!(
            projected["event"]["data"]["update"]["locations"][0]["path"],
            "lib.rs"
        );
        assert!(
            projected["event"]["data"]["update"]["rawInput"]
                .get("environment")
                .is_none()
        );
        assert!(
            projected["event"]["data"]["update"]["rawInput"]
                .get("apiKey")
                .is_none()
        );
        assert!(
            projected["event"]["data"]["update"]["rawInput"]
                .get("access_token")
                .is_none()
        );
        assert!(
            projected["event"]["data"]["update"]["rawInput"]
                .get("request-headers")
                .is_none()
        );
        for key in [
            "OPENAI_API_KEY",
            "x-api-key",
            "id_token",
            "custom_token_value",
            "aws_secret_access_key",
        ] {
            assert!(
                projected["event"]["data"]["update"]["rawInput"]
                    .get(key)
                    .is_none()
            );
        }
        assert_eq!(
            projected["event"]["data"]["update"]["rawOutput"]["text"],
            "visible\n  output"
        );
        assert_eq!(
            projected["event"]["data"]["update"]["rawInput"]["tokenCount"],
            7
        );
        assert_eq!(
            projected["event"]["data"]["update"]["rawOutput"]["message"],
            "request used [REDACTED]"
        );
        assert_eq!(
            projected["event"]["data"]["update"]["_meta"],
            json!({ "codex": { "phase": "analysis" } })
        );
        assert_eq!(projected["event"]["data"]["update"]["inputTokens"], 42);
    }

    #[test]
    fn web_projection_redacts_absolute_paths_inside_arbitrary_nested_strings() {
        let mut event = event(8, Some("turn-1"), "tool_call_update");
        event.event.data = json!({
            "update": {
                "toolCallId": "tool-1",
                "rawInput": {
                    "command": "type C:\\Users\\alice\\private\\secrets.txt",
                    "arguments": [
                        { "text": "cat /home/alice/private/config.toml" },
                        { "message": "read file:///Users/alice/private/key.txt" },
                        { "text": "tail ~/.pinvou3/sessions/private.jsonl" },
                        // Round-37 folded ticket: backtick-quoted paths are
                        // agent markdown's routine file-path formatting.
                        { "text": "Edited `/Users/alice/secret-project/src/main.rs`" }
                    ],
                    "C:\\Users\\alice\\private\\as-a-key": "must-not-cross-web",
                    "relativeHint": "docs/guide.md",
                    "publicUrl": "https://example.test/docs/guide"
                },
                "rawOutput": [{
                    "message": "opened \\\\fileserver\\private\\report.txt"
                }]
            }
        });

        let projected = serde_json::to_value(project_acp_event_for_web(&event)).unwrap();
        let flat = serde_json::to_string(&projected).unwrap();
        assert!(
            !flat.contains("/Users/alice/secret-project"),
            "a backtick-quoted host path must be redacted: {flat}"
        );
        let update = &projected["event"]["data"]["update"];
        assert_eq!(
            update["rawInput"]["command"],
            format!("type {HOST_PATH_REDACTION}")
        );
        assert_eq!(
            update["rawInput"]["arguments"][0]["text"],
            format!("cat {HOST_PATH_REDACTION}")
        );
        assert_eq!(
            update["rawInput"]["arguments"][1]["message"],
            format!("read {HOST_PATH_REDACTION}")
        );
        assert_eq!(
            update["rawInput"]["arguments"][2]["text"],
            format!("tail {HOST_PATH_REDACTION}")
        );
        assert_eq!(
            update["rawOutput"][0]["message"],
            format!("opened {HOST_PATH_REDACTION}")
        );
        assert_eq!(update["rawInput"]["relativeHint"], "docs/guide.md");
        assert_eq!(
            update["rawInput"]["publicUrl"],
            "https://example.test/docs/guide"
        );

        let wire = serde_json::to_string(&projected).unwrap();
        for private_fragment in [
            "C:\\\\Users",
            "/home/alice",
            "file:///Users",
            "~/.pinvou3",
            "fileserver",
        ] {
            assert!(
                !wire.contains(private_fragment),
                "private path fragment crossed Web projection: {private_fragment}"
            );
        }
    }

    #[test]
    fn ordered_web_delivery_preserves_sequence_under_concurrency() {
        let delivery = OrderedWebDelivery::new(0);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut threads = Vec::new();
        for seq in [2_u64, 1_u64] {
            let delivery = delivery.clone();
            let seen = Arc::clone(&seen);
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                delivery.deliver(seq, || seen.lock().push(seq));
            }));
        }
        barrier.wait();
        for thread in threads {
            thread.join().unwrap();
        }

        assert_eq!(*seen.lock(), vec![1, 2]);
    }

    #[test]
    fn ordered_web_delivery_skips_gap_after_bounded_wait() {
        let delivery = OrderedWebDelivery::with_wait_timeout(0, Duration::from_millis(20));
        let seen = Arc::new(Mutex::new(Vec::new()));

        // Sequence 1 never arrives (its producer died before delivering).
        delivery.deliver(2, || seen.lock().push(2));

        assert_eq!(*seen.lock(), vec![2], "delivery must skip the dead gap");

        // A late predecessor must not double-deliver or regress the cursor.
        delivery.deliver(1, || seen.lock().push(1));
        assert_eq!(*seen.lock(), vec![2]);

        // Later sequences continue in order without re-blocking.
        delivery.deliver(3, || seen.lock().push(3));
        assert_eq!(*seen.lock(), vec![2, 3]);
    }

    #[test]
    fn ordered_web_delivery_timeout_does_not_lose_arriving_predecessor() {
        let delivery = OrderedWebDelivery::with_wait_timeout(0, Duration::from_secs(30));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let later = {
            let delivery = delivery.clone();
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || delivery.deliver(2, || seen.lock().push(2)))
        };
        std::thread::sleep(Duration::from_millis(50));
        delivery.deliver(1, || seen.lock().push(1));
        later.join().unwrap();

        // The predecessor arrived inside the wait window, so strict order holds.
        assert_eq!(*seen.lock(), vec![1, 2]);
    }

    #[test]
    fn web_projection_preserves_elicitation_form_metadata_and_property_names() {
        let projected = project_acp_value_for_web(json!({
            "request": {
                "requestedSchema": {
                    "properties": {
                        "password": {
                            "type": "string",
                            "default": "must-not-cross-web",
                            "examples": ["must-not-cross-web"],
                            "_meta": {
                                "codex": {
                                    "isSecret": true,
                                    "isOther": false,
                                    "questionId": "credentials"
                                },
                                "adapter": { "trace": "hidden" }
                            }
                        }
                    }
                }
            }
        }));

        let password = &projected["request"]["requestedSchema"]["properties"]["password"];
        assert_eq!(password["type"], "string");
        assert!(password.get("default").is_none());
        assert!(password.get("examples").is_none());
        assert_eq!(
            password["_meta"],
            json!({
                "codex": {
                    "isSecret": true,
                    "isOther": false,
                    "questionId": "credentials"
                }
            })
        );
    }

    #[test]
    fn web_projection_does_not_treat_arbitrary_properties_as_a_schema() {
        let projected = project_acp_value_for_web(json!({
            "toolOutput": {
                "properties": {
                    "accessToken": "must-not-cross-web",
                    "visible": "kept"
                }
            }
        }));
        let properties = &projected["toolOutput"]["properties"];
        assert!(properties.get("accessToken").is_none());
        assert_eq!(properties["visible"], "kept");
    }

    #[test]
    fn web_projection_redacts_secret_like_error_text() {
        let projected = project_acp_value_for_web(json!({
            "status": "failed",
            "error": "request failed with synthetic-redaction-value-1234567890"
        }));
        let error = projected["error"].as_str().unwrap();
        assert!(!error.contains("synthetic-redaction-value"));
        assert!(error.contains("[REDACTED]"));
    }

    #[test]
    fn web_session_info_projection_preserves_shape_and_redacts_adapter_strings() {
        let projected = project_acp_value_for_web(json!({
            "session_id": "session-1",
            "current_model_id": "model-1",
            "models": [{
                "id": "model-1",
                "name": "loaded from C:\\Users\\alice\\.codex\\models.json",
                "description": "cache /home/alice/.cache/acp/model.json"
            }],
            "modes": {
                "currentModeId": "agent",
                "availableModes": [{
                    "id": "agent",
                    "name": "Agent",
                    "description": "reads \\\\server\\private\\workspace"
                }]
            },
            "config_options": [{
                "id": "provider",
                "name": "Provider",
                "description": "file:///Users/alice/.config/provider.json",
                "currentValue": "safe"
            }],
            "provider": "synthetic-redaction-value-1234567890",
            "pending_permissions": [],
            "pending_elicitations": []
        }));

        assert_eq!(projected["session_id"], "session-1");
        assert_eq!(projected["models"][0]["id"], "model-1");
        assert_eq!(projected["modes"]["currentModeId"], "agent");
        assert!(projected["config_options"].is_array());
        let wire = serde_json::to_string(&projected).unwrap();
        for private_fragment in [
            "C:\\\\Users",
            "/home/alice",
            "file:///Users",
            "server",
            "synthetic-redaction-value",
        ] {
            assert!(
                !wire.contains(private_fragment),
                "private adapter string crossed SessionInfo projection: {private_fragment}"
            );
        }
    }

    #[test]
    fn web_projection_fails_closed_for_unknown_or_malformed_event_payloads() {
        let mut malformed = event(1, Some("turn-1"), "user_message");
        malformed.event.data = json!([{"content": "must-not-cross-web"}]);
        assert_eq!(
            project_acp_event_for_web(&malformed).event.data,
            json!({}),
            "known event types must still satisfy their expected object schema"
        );

        let mut future = event(2, Some("turn-1"), "adapter_private_future_event");
        future.event.data = json!({"apiKey": "must-not-cross-web", "visible": "also-private"});
        assert_eq!(
            project_acp_event_for_web(&future).event.data,
            json!({"webProjection": {"omitted": true}}),
            "new adapter events require an explicit Web projection before exposing data"
        );
    }

    /// `runtime_notice` projects host-owned protocol fields to Web/Relay only.
    /// `detail` is raw adapter stderr and remains local by this module's boundary.
    #[test]
    fn forkguard_runtime_notice_web_projection_keeps_only_host_fields() {
        let mut notice = event(3, Some("turn-1"), "runtime_notice");
        notice.event.data = json!({
            "kind": "agent_stderr",
            "agent": "claude",
            "quietSeconds": 200,
            "detail": "File C:\\Users\\example-user\\Temp\\x.ps1: cancel floor elapsed without the SDK yielding",
        });
        let projected = project_acp_event_for_web(&notice).event.data;
        assert_eq!(projected["kind"], json!("agent_stderr"));
        assert!(
            projected.get("quietSeconds").is_none(),
            "unused runtime fields must not cross the Relay: {projected}"
        );
        assert!(
            projected.get("detail").is_none(),
            "raw adapter stderr must not cross Relay: {projected}"
        );
        assert!(
            projected.get("agent").is_none(),
            "Web derives the title from the active agent and needs no agent payload field"
        );
    }

    #[test]
    fn web_timeline_reader_resumes_from_a_byte_cursor() {
        let events: Vec<_> = (1..=5).map(|seq| message_event(seq, "chunk")).collect();
        let timeline = TempTimeline::create(&events);

        let first = load_web_timeline_page_from_path(
            timeline.path(),
            "test",
            0,
            None,
            2,
            1024 * 1024,
            1024 * 1024,
        )
        .expect("load first ACP timeline page");
        assert_eq!(
            first
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(first.has_more);
        let first_cursor = first.next_cursor.expect("first page cursor");
        assert!(first_cursor > 0);

        let second = load_web_timeline_page_from_path(
            timeline.path(),
            "test",
            2,
            Some(first_cursor),
            2,
            1024 * 1024,
            1024 * 1024,
        )
        .expect("resume ACP timeline page");
        assert_eq!(
            second
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert!(second.has_more);
        assert!(second.next_cursor.expect("second page cursor") > first_cursor);

        assert!(
            load_web_timeline_page_from_path(
                timeline.path(),
                "test",
                0,
                Some(1),
                2,
                1024 * 1024,
                1024 * 1024,
            )
            .is_err()
        );
    }

    #[test]
    fn web_timeline_reader_truncates_large_events_without_blocking_later_events() {
        let timeline = TempTimeline::create(&[
            message_event(1, &"x".repeat(64 * 1024)),
            message_event(2, "after-large-event"),
        ]);

        let first =
            load_web_timeline_page_from_path(timeline.path(), "test", 0, None, 1, 4096, 4096)
                .expect("load bounded ACP timeline event");
        assert_eq!(first.events.len(), 1);
        assert_eq!(first.events[0].seq, 1);
        assert_eq!(
            first.events[0].event.data["webProjection"]["truncated"],
            true
        );
        assert!(serde_json::to_vec(&first.events[0]).unwrap().len() <= 4096);
        assert!(first.has_more);

        let second = load_web_timeline_page_from_path(
            timeline.path(),
            "test",
            1,
            first.next_cursor,
            1,
            4096,
            4096,
        )
        .expect("load event after bounded ACP timeline event");
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].seq, 2);
        assert!(!second.has_more);
    }

    #[test]
    fn web_timeline_reader_does_not_consume_a_concurrent_partial_append() {
        let timeline = TempTimeline::create(&[message_event(1, "complete")]);
        let serialized = serde_json::to_vec(&message_event(2, "concurrent")).unwrap();
        let split = serialized.len() / 2;
        timeline.append(&serialized[..split]);

        let first = load_web_timeline_page_from_path(
            timeline.path(),
            "test",
            0,
            None,
            10,
            1024 * 1024,
            1024 * 1024,
        )
        .expect("load timeline with a partial append");
        assert_eq!(first.events.len(), 1);
        assert_eq!(first.events[0].seq, 1);
        assert!(!first.has_more);

        timeline.append(&serialized[split..]);
        timeline.append(b"\n");
        let second = load_web_timeline_page_from_path(
            timeline.path(),
            "test",
            1,
            first.next_cursor,
            10,
            1024 * 1024,
            1024 * 1024,
        )
        .expect("resume after the concurrent append completes");
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].seq, 2);
    }

    #[test]
    fn timeline_rejects_path_traversal() {
        assert!(timeline_path("../escape").is_err());
        assert!(timeline_path("valid-session_1").is_ok());
        assert!(state_path("../escape").is_err());
    }

    #[test]
    fn envelope_keeps_version_and_event_type() {
        let value = serde_json::to_value(AcpEventEnvelope {
            version: EVENT_VERSION,
            session_id: "session-1".into(),
            turn_id: Some("turn-1".into()),
            seq: 7,
            timestamp: "2026-01-01T00:00:00Z".into(),
            event: AcpEvent {
                event_type: "tool_call".into(),
                data: json!({ "rawInput": { "path": "README.md" } }),
            },
        })
        .unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["sessionId"], "session-1");
        assert_eq!(value["event"]["type"], "tool_call");
    }

    #[test]
    fn orphaned_turns_are_detected_in_start_order_and_recovery_is_idempotent() {
        let mut events = vec![
            event(1, Some("turn-completed"), "turn_started"),
            event(2, Some("turn-orphan-1"), "turn_started"),
            event(3, Some("turn-completed"), "turn_completed"),
            event(4, None, "cancel_requested"),
            event(5, Some("turn-orphan-2"), "turn_started"),
            // The live stop path tags the envelope with the busy turn: that
            // shape must neither close the turn nor open a second one.
            event(6, Some("turn-orphan-2"), "cancel_requested"),
            // A cancel for a turn that never started must not fabricate an
            // orphaned turn either.
            event(7, Some("turn-ghost"), "cancel_requested"),
        ];
        assert_eq!(
            orphaned_turn_ids(&events),
            vec!["turn-orphan-1", "turn-orphan-2"],
            "cancel events must neither close a persisted turn nor open a new one"
        );

        events.push(event(8, Some("turn-orphan-1"), "turn_completed"));
        events.push(event(9, Some("turn-orphan-2"), "turn_completed"));
        assert!(
            orphaned_turn_ids(&events).is_empty(),
            "re-running recovery after terminal events must be a no-op"
        );
    }

    #[test]
    fn timeline_tail_reader_returns_the_last_complete_sequence() {
        let timeline = TempTimeline::create(&[
            event(1, Some("turn-1"), "turn_started"),
            event(2, Some("turn-1"), "turn_completed"),
        ]);
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            Some(2)
        );

        // A trailing fragment without a newline (in-flight buffered write or a
        // crash mid-append) must not be mistaken for a durable resume point.
        let serialized = serde_json::to_vec(&message_event(3, "in-flight")).unwrap();
        timeline.append(&serialized[..serialized.len() / 2]);
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            Some(2)
        );

        timeline.append(&serialized[serialized.len() / 2..]);
        timeline.append(b"\n");
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            Some(3)
        );
    }

    #[test]
    fn timeline_tail_reader_skips_malformed_complete_lines() {
        let timeline = TempTimeline::create(&[event(1, None, "turn_started")]);
        timeline.append(b"{not json}\n");
        timeline.append(&serde_json::to_vec(&message_event(7, "chunk")).unwrap());
        timeline.append(b"\n");
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            Some(7)
        );
    }

    #[test]
    fn timeline_tail_reader_reports_empty_and_missing_journals() {
        let empty = TempTimeline::create(&[]);
        assert_eq!(
            load_timeline_last_seq_from_path(empty.path()).unwrap(),
            None
        );
        let missing = Path::new("/nonexistent/pinvou-acp-tail-case.jsonl");
        assert_eq!(load_timeline_last_seq_from_path(missing).unwrap(), None);
    }

    #[test]
    fn timeline_tail_reader_parses_only_the_window_and_still_finds_the_end() {
        // The first line alone exceeds the tail window, so the reader must
        // seek into its middle, skip the cut line, and still return the newest
        // sequence from the events after it.
        let oversized = message_event(1, &"x".repeat(TIMELINE_TAIL_BYTES as usize + 1024));
        let timeline = TempTimeline::create(&[oversized]);
        for seq in 2..=6_u64 {
            let chunk = event(seq, Some("turn-1"), "agent_message_chunk");
            timeline.append(&serde_json::to_vec(&chunk).unwrap());
            timeline.append(b"\n");
        }
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            Some(6)
        );
    }

    #[test]
    fn timeline_tail_reader_falls_back_when_the_window_holds_no_complete_line() {
        // A single line longer than the tail window with no trailing newline:
        // the window contains no complete line, so the reader must report no
        // resume point (the caller falls back to the full scan) instead of
        // guessing from the fragment.
        let oversized = message_event(1, &"x".repeat(TIMELINE_TAIL_BYTES as usize + 1024));
        let serialized = serde_json::to_vec(&oversized).unwrap();
        let timeline = TempTimeline::create(&[]);
        timeline.append(&serialized[..serialized.len() - 1]);
        assert_eq!(
            load_timeline_last_seq_from_path(timeline.path()).unwrap(),
            None
        );
    }

    /// Redirect the sessions root to a per-test directory so TimelineWriter's
    /// `timeline_path` resolves inside a disposable sandbox. Holds the
    /// crate-wide ENV_LOCK for the whole test (PINVOU3_HOME is process-wide)
    /// and restores the previous value on drop.
    struct TempSessionsRoot {
        _guard: std::sync::MutexGuard<'static, ()>,
        root: PathBuf,
        previous: Option<String>,
    }

    impl TempSessionsRoot {
        fn new(tag: &str) -> Self {
            let guard = crate::platform::paths::tests::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let root = std::env::temp_dir().join(format!(
                "pinvou3-acp-timeline-writer-{}-{tag}",
                std::process::id(),
            ));
            fs::create_dir_all(&root).expect("create temporary sessions root");
            let previous = std::env::var("PINVOU3_HOME").ok();
            // SAFETY: this struct holds platform::paths::tests::ENV_LOCK; env writes are serialized in-process.
            unsafe { std::env::set_var("PINVOU3_HOME", &root) };
            Self {
                _guard: guard,
                root,
                previous,
            }
        }
    }

    impl Drop for TempSessionsRoot {
        fn drop(&mut self) {
            match &self.previous {
                // SAFETY: drop() runs while self._guard still holds
                // platform::paths::tests::ENV_LOCK (fields drop only after
                // drop() returns); env writes are serialized in-process.
                Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
                // SAFETY: same ENV_LOCK guarantee as the arm above
                // (self._guard is still held inside drop()).
                None => unsafe { std::env::remove_var("PINVOU3_HOME") },
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn writer_event(seq: u64, event_type: &str) -> AcpEventEnvelope {
        let mut envelope = event(seq, Some("turn-writer"), event_type);
        envelope.session_id = "acp-writer-sandbox".into();
        envelope
    }

    fn journal_len() -> u64 {
        timeline_path("acp-writer-sandbox")
            .expect("resolve sandbox journal path")
            .metadata()
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    fn journal_lines() -> Vec<String> {
        let path = timeline_path("acp-writer-sandbox").expect("resolve sandbox journal path");
        if !path.exists() {
            return Vec::new();
        }
        fs::read_to_string(path)
            .expect("read sandbox journal")
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn timeline_writer_buffers_chunks_until_an_explicit_flush() {
        let _root = TempSessionsRoot::new("buffer");
        let mut writer = TimelineWriter::new("acp-writer-sandbox");

        // A buffered chunk append opens the journal lazily but must not put
        // any bytes on disk: the 64KB window is far from full.
        writer
            .append(&writer_event(1, "agent_message_chunk"), false)
            .expect("append buffered chunk");
        assert_eq!(journal_len(), 0);
        assert!(journal_lines().is_empty());

        // An explicit flush (turn boundary / reader entry) drains the whole
        // buffer, including the earlier chunk line.
        writer.flush().expect("flush journal buffer");
        let lines = journal_lines();
        assert_eq!(lines.len(), 1);
        let persisted: AcpEventEnvelope = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(persisted.seq, 1);
    }

    #[test]
    fn timeline_writer_flush_after_persists_buffered_and_current_lines() {
        let _root = TempSessionsRoot::new("flush-after");
        let mut writer = TimelineWriter::new("acp-writer-sandbox");

        writer
            .append(&writer_event(1, "agent_message_chunk"), false)
            .expect("append buffered chunk");
        writer
            .append(&writer_event(2, "turn_started"), true)
            .expect("append boundary event");

        let lines = journal_lines();
        assert_eq!(lines.len(), 2, "boundary flush drains earlier chunks too");
        let first: AcpEventEnvelope = serde_json::from_str(&lines[0]).unwrap();
        let second: AcpEventEnvelope = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(first.seq, 1);
        assert_eq!(second.event.event_type, "turn_started");
    }

    #[test]
    fn timeline_flush_set_is_exactly_the_crash_anchors() {
        // The emit path consults this predicate to decide the synchronous
        // flush, so membership drift here silently moves an event into (or
        // out of) the crash-durable window.
        for event_type in ["turn_started", "turn_completed", "cancel_requested"] {
            assert!(
                flushes_timeline_synchronously(event_type),
                "{event_type} must flush the journal synchronously"
            );
        }
        for event_type in [
            "agent_message_chunk",
            "permission_requested",
            "permission_resolved",
            "elicitation_resolved",
            "runtime_notice",
        ] {
            assert!(
                !flushes_timeline_synchronously(event_type),
                "{event_type} must ride the buffered append window"
            );
        }
    }

    #[test]
    fn timeline_writer_reanchors_when_the_journal_is_removed_externally() {
        let _root = TempSessionsRoot::new("reanchor");
        let mut writer = TimelineWriter::new("acp-writer-sandbox");

        writer
            .append(&writer_event(1, "turn_started"), true)
            .expect("append first boundary");
        let journal = timeline_path("acp-writer-sandbox").expect("resolve journal path");
        fs::remove_file(&journal).expect("remove the journal externally");

        // The flush-point existence check re-anchors onto a fresh file; the
        // line written into the unlinked inode stays lost (documented
        // trade-off), and the recreated journal starts empty.
        writer
            .append(&writer_event(2, "turn_completed"), true)
            .expect("append after external removal");
        assert!(journal.exists(), "flush point must recreate the journal");
        assert!(
            journal_lines().is_empty(),
            "the line lost with the removed inode must not be duplicated"
        );

        // The re-anchored handle keeps appending normally afterwards.
        writer
            .append(&writer_event(3, "agent_message_chunk"), false)
            .expect("append buffered after re-anchor");
        writer
            .append(&writer_event(4, "turn_started"), true)
            .expect("append boundary after re-anchor");
        let seqs: Vec<u64> = journal_lines()
            .iter()
            .map(|line| serde_json::from_str::<AcpEventEnvelope>(line).unwrap().seq)
            .collect();
        assert_eq!(seqs, vec![3, 4]);
    }

    /// Review #463 round-14 B2: acp-state.json is a persisted workspace lane
    /// of its own — the boot recovery reads workspace.path BEFORE the
    /// baseline, so the rebind's metadata pass translates it. Only the
    /// caller-mapped path moves; unrelated fields, unrelated sessions and an
    /// already-converged value persist nothing.
    #[test]
    fn translate_acp_state_workspace_rewrites_only_mapped_paths() {
        let _root = TempSessionsRoot::new("acp-state-rebind");
        let session_id = "acp-state-rebind-session";
        let unique = format!("pinvou3-acp-state-{}", std::process::id());
        let from = std::env::temp_dir().join(format!("{unique}-from"));
        let to = std::env::temp_dir().join(format!("{unique}-to"));
        let unmapped = std::env::temp_dir().join(format!("{unique}-elsewhere"));
        persist_acp_state(
            session_id,
            json!({
                "workspace": {
                    "path": from.to_string_lossy(),
                    // Round-21 #14: the roots array must ride the same
                    // translation — mapped entries rewrite, unmapped entries
                    // stay verbatim, non-string entries pass through.
                    "roots": [
                        from.to_string_lossy().to_string(),
                        unmapped.to_string_lossy().to_string(),
                        1
                    ]
                },
                "other": "untouched"
            }),
        )
        .expect("persist initial state");

        let translate = |path: &Path| -> Option<PathBuf> { (path == from).then(|| to.clone()) };
        assert!(
            translate_acp_state_workspace(session_id, &translate).expect("translate"),
            "a mapped path or root reports the translation"
        );
        let state: Value = serde_json::from_slice(
            &fs::read(state_path(session_id).expect("state path")).expect("read state"),
        )
        .expect("parse state");
        assert_eq!(
            state["workspace"]["path"],
            json!(to.to_string_lossy().to_string())
        );
        assert_eq!(
            state["workspace"]["roots"],
            json!([
                to.to_string_lossy().to_string(),
                unmapped.to_string_lossy().to_string(),
                1
            ]),
            "mapped roots translate, unmapped and non-string roots stay verbatim"
        );
        assert_eq!(state["other"], json!("untouched"));
        // Already converged: persists nothing, reports false.
        assert!(
            !translate_acp_state_workspace(session_id, &translate).expect("idempotent"),
            "an already-converged value persists nothing"
        );
        // No state file at all: false, no error, no file fabricated.
        assert!(
            !translate_acp_state_workspace("acp-state-rebind-absent", &translate)
                .expect("absent state file"),
        );
        assert!(
            !state_path("acp-state-rebind-absent")
                .expect("state path")
                .exists()
        );
    }

    /// Round-32 minor 7: acp-state.json (the durable ACP keychain copy)
    /// persists 0600 like its two sibling artifacts. cfg(unix)-gated: the
    /// PermissionsExt import is unix-only at COMPILE time (the round-32
    /// follow-up caught a runtime-gated spelling failing the Windows test
    /// build); the file-header guard exception covers exactly this test.
    #[cfg(unix)]
    #[test]
    fn acp_state_persists_private() {
        use std::os::unix::fs::PermissionsExt;
        let _root = TempSessionsRoot::new("acp-state-private");
        persist_acp_state("s-private", serde_json::json!({ "workspace": {} })).expect("persist");
        let path = state_path("s-private").expect("state path");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "acp-state.json is keychain-bearing");
    }
}
