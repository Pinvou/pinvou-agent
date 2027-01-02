use super::prelude::*;
use crate::platform::credential_store::{
    CREDENTIAL_STORE_UNAVAILABLE_ERROR, CredentialReference, CredentialStore,
};
use crate::platform::prefs::{
    CredentialRestore, CredentialRestoreFailure, MODEL_API_KEY_ENV_OVERRIDE,
    PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE, PreviousCredential, SettingsRefusal,
    capture_previous_credential, restore_credential_after_failed_commit,
};

/// Round-51 review: the settings transaction holds the cross-process
/// settings.json.lock across keychain I/O (the CLI's models family writes
/// the same transaction from a second process), and the sibling blocking
/// calls (the ACP section-lock passes, `SessionAgentStore::remove`) poll a
/// cross-process lock for up to its timeout — so the async command layer
/// joins each blocking body on a `spawn_blocking` worker instead of parking
/// a runtime worker that also drives the engine session pumps (the same
/// rationale as round-50's codex.rs conversion). One helper for the join
/// scaffolding shared by every converted command: run `body` on a blocking
/// worker and map a failed join through the command-layer sanitizer
/// (`<label>: <sanitized message>`) and the shared failure log. The current
/// `JoinError` Display ("task N panicked") carries no panic payload, so
/// today there is no secret-bearing prose on this path — the pass is
/// defense-in-depth parity: this exit gets the same redaction and
/// `log::warn!` treatment as every classified arm, so a std change that ever
/// surfaces payload prose through a join error stays redacted too.
pub(super) async fn join_blocking<T, F>(label: &str, body: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(body)
        .await
        .map_err(|error| {
            let sanitized = sanitize_command_error(label, &error.to_string());
            log::warn!("{sanitized}");
            sanitized
        })?
}

/// 从 disk 读最新 UserPrefs。
/// 注意走 disk 而非 engine.bridge.prefs——如果用户手改 settings.json，
/// `get_settings()` 能立刻拿到，不需要 reload bridge。
#[tauri::command]
pub async fn get_settings() -> Result<UserPrefs, String> {
    // Round-51 review: the load + credential-state refresh below are
    // blocking disk/keyring reads on the same cross-process settings family
    // the write lanes guard — join them on a blocking worker instead of
    // parking a runtime worker that also drives the engine session pumps.
    join_blocking("get_settings", move || {
        Ok(refresh_safe_prefs(UserPrefs::load()))
    })
    .await
}

/// Tri-mode safety: the global "ask on guardrail hit" default (new sessions
/// seed their per-session toggle from it). Read from the store's in-memory
/// mirror — the setter below keeps mirror and settings.json in lockstep, so
/// the mirror is both fresh for this run and free of a disk round-trip.
#[tauri::command]
pub async fn get_ask_on_guardrail_default(store: State<'_, SessionStore>) -> Result<bool, String> {
    Ok(store.code_permission_prefs().ask_on_guardrail_default)
}

/// Tri-mode safety: set the global ask-on-guardrail default. Persists
/// through the settings transaction (cross-process settings.json.lock —
/// joined on a blocking worker, same rationale as confirm_code_yolo) and
/// updates the store's in-memory mirror; returns the new value.
#[tauri::command]
pub async fn set_ask_on_guardrail_default(
    enabled: bool,
    store: State<'_, SessionStore>,
) -> Result<bool, String> {
    let store = store.inner().clone();
    join_blocking("set_ask_on_guardrail_default", move || {
        store
            .set_ask_on_guardrail_default(enabled)
            .map(|prefs| prefs.ask_on_guardrail_default)
    })
    .await
}

fn prepare_prefs_for_save(
    mut prefs: UserPrefs,
    store: &dyn CredentialStore,
) -> Result<(UserPrefs, Vec<CredentialReference>), String> {
    prefs.normalize_saved_model_metadata();
    prefs.search.promote_legacy_top_level_api_key();
    let migration = prefs.migrate_plaintext_api_keys_with_store(store);
    if migration.has_failures() {
        return Err(CREDENTIAL_STORE_UNAVAILABLE_ERROR.to_string());
    }
    // The migration DEFERS destructive keyring deletes (see the search
    // Delete arm in `migrate_plaintext_api_keys_with_store`): surface them so
    // the caller runs them only after its prefs save committed.
    let deferred_deletes = migration.deferred_search_deletes;
    prefs.sanitize_plaintext_api_keys();
    prefs.refresh_credential_states_with_store(store);
    Ok((prefs, deferred_deletes))
}

/// Runs the search-provider keyring deletes the prefs migration deferred —
/// only ever call this AFTER the prefs save committed and while the prefs
/// lock is still held (via `update_transaction_with_post_commit`). Before the
/// commit a delete would leave a configured-but-secretless provider when the
/// save then aborted; outside the lock, a concurrent replacement of the same
/// deterministic provider reference could commit a fresh secret between this
/// save's commit and this cleanup, and the stale delete would destroy it
/// while both saves reported success. Under the lock the two saves are
/// totally ordered, so the delete can only remove the credential this
/// command's own Delete edit removed from prefs. A failed delete is
/// downgraded to a warning: the disk commit already succeeded and the orphan
/// is overwritten on re-set.
fn delete_deferred_search_credentials(
    context: &str,
    store: &dyn CredentialStore,
    references: Vec<CredentialReference>,
) {
    for reference in references {
        if let Err(error) = store.delete(&reference) {
            log::warn!(
                "{context}: prefs saved, but the removed search credential could not be \
                 deleted from the keyring (the orphan is overwritten on re-set): {}",
                error.user_message()
            );
        }
    }
}

fn refresh_safe_prefs(mut prefs: UserPrefs) -> UserPrefs {
    prefs.normalize_saved_model_metadata();
    prefs.refresh_credential_states_with_store(&SystemCredentialStore::new());
    prefs.sanitize_plaintext_api_keys();
    prefs
}

/// Signature-stable entry point for the credential lanes that do not need the
/// refusal classification: the existing callers (`app::commands::tests` and
/// this module's own tests) keep the three-argument shape and the plain
/// `String` error. Production saves go through
/// `apply_model_credential_with_refusal` below, so this wrapper is test-only.
#[cfg(test)]
pub(super) fn apply_model_credential(
    model: SavedModel,
    old: Option<&SavedModel>,
    store: &dyn CredentialStore,
) -> Result<
    (
        SavedModel,
        Option<CredentialReference>,
        Option<CredentialRestore>,
    ),
    String,
> {
    let mut refusal = None;
    apply_model_credential_with_refusal(model, old, store, &mut refusal)
}

/// The credential lanes, additionally reporting WHICH refusal stopped them.
///
/// The message stays the same English sentence (the CLI mirrors this lane
/// and prints its own copy of it); `refusal` is the machine-readable twin
/// `save_model_inner` needs to give the tri-lingual UI localized copy
/// instead of that sentence.
pub(super) fn apply_model_credential_with_refusal(
    mut model: SavedModel,
    old: Option<&SavedModel>,
    store: &dyn CredentialStore,
    refusal: &mut Option<SettingsRefusal>,
) -> Result<
    (
        SavedModel,
        Option<CredentialReference>,
        Option<CredentialRestore>,
    ),
    String,
> {
    let action = model.credential_action.unwrap_or_else(|| {
        if model.api_key.trim().is_empty() {
            CredentialEditAction::KeepExisting
        } else {
            CredentialEditAction::Replace
        }
    });

    // The returned reference, when set, is a DEFERRED keyring delete: the
    // caller must run it only after the prefs save has committed. Deleting
    // inside the transaction would leave the model configured-but-secretless
    // when the save then fails — the same defect class `delete_model` fixed.
    let mut deferred_delete: Option<CredentialReference> = None;
    // Captured when a non-empty-key write (Replace, or fresh-id KeepExisting
    // with a typed key) overwrites or materializes a slot (review P2): if the
    // preferences commit then fails, the caller restores this so the saved
    // model keeps its working credential instead of silently using the new
    // key the failed save wrote.
    let mut credential_restore: Option<CredentialRestore> = None;
    // Defense in depth: a keyless declaration is the endpoint's contract —
    // no credential may be materialized for the record, whatever the client
    // action says. The GUI scopes its delete/replace to the same posture,
    // so this only fires for a legacy or alternate writer that sends
    // keep_existing (or a typed key) while declaring `auth_mode = "none"`:
    // the dual state the read-side ladder already neutralizes must not be
    // able to persist. Removal rides the same post-commit deferral as the
    // explicit Delete arm; a record with no live credential and no typed
    // key just stays missing (the GUI's clean keyless save keeps its shape —
    // no keyring touch at all).
    if model.declares_keyless_auth() {
        // Server-derived reference only: never trust the client's
        // credential_ref for a delete (a forged cross-service reference
        // could remove another secret).
        let live_reference = old.and_then(|m| m.validated_credential_reference());
        let typed_key = !model.api_key.trim().is_empty();
        model.mark_missing();
        if live_reference.is_some() || typed_key {
            // Even with no recorded reference, the deterministic model
            // reference is where a legacy writer's store.set would have
            // landed — attempt the removal (a benign miss downgrades to the
            // post-commit warning).
            deferred_delete =
                Some(live_reference.unwrap_or_else(|| CredentialReference::for_model(&model.id)));
        }
    } else {
        let key = model.api_key.trim().to_string();
        let server_reference = old
            .and_then(SavedModel::validated_credential_reference)
            .unwrap_or_else(|| CredentialReference::for_model(&model.id));
        match action {
            CredentialEditAction::KeepExisting if old.is_some() => {
                if let Some(old) = old {
                    model.credential_ref = old.validated_credential_reference();
                    model.credential_state = old.credential_state;
                    model.has_secret = old
                        .validated_credential_reference()
                        .is_some_and(|_| old.has_secret);
                }
            }
            CredentialEditAction::KeepExisting if key.is_empty() => {
                model.mark_missing();
            }
            CredentialEditAction::Replace if key.is_empty() => {
                model.mark_missing();
            }
            CredentialEditAction::KeepExisting | CredentialEditAction::Replace => {
                // Never derive the write target from the client's
                // `model.credential_ref` (`credential_reference()` prefers it):
                // only the stored validated pointer or this model id's
                // deterministic slot may receive the write.
                let reference = server_reference;
                // Capture from the authoritative backend for every non-empty-key
                // write arm reaching here — Replace (including fresh ids) and
                // fresh-id KeepExisting with a typed key (both write the
                // keyring below) — so an orphaned prior value at our canonical
                // slot is restored rather than deleted on a failed commit.
                // Existing-record KeepExisting (`old.is_some()`) took the
                // earlier copy arm: it copies the stored state, does not
                // capture or write, and ignores a typed key. A read error
                // refuses before any keyring effect.
                let previous = match store.get_authoritative(&reference) {
                    Ok(value) => value,
                    Err(e) => {
                        *refusal = Some(SettingsRefusal::CredentialReadFailed);
                        return Err(format!(
                            "the previous credential could not be read from the keyring ({}); \
                             refusing to replace it — the saved configuration is left unchanged",
                            e.user_message()
                        ));
                    }
                };
                // Refuse whenever the OS keyring is unreachable AND there is an
                // existing prior value (even from file fallback) or stored
                // pointer: overwriting on ambiguous fallback state lands in
                // the file store and gets shadowed by the healed OS keyring.
                if store.os_keyring_unreachable(&reference)
                    && (previous.is_some() || old.is_some_and(|m| m.credential_ref.is_some()))
                {
                    *refusal = Some(SettingsRefusal::KeyringUnreachable);
                    return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                }
                store.set(&reference, &key).map_err(|error| {
                    *refusal = Some(error.kind().into());
                    error.user_message()
                })?;
                // Crash window (tracked in #992): a crash between this set and
                // the prefs commit can still leave the new secret live — the
                // disclosed unconfirmed-write window. Non-crash failures roll
                // back via `credential_restore`.
                credential_restore = Some(CredentialRestore::for_write(
                    reference.clone(),
                    previous,
                    key.clone(),
                ));
                model.mark_configured(reference);
            }
            CredentialEditAction::Delete => {
                let reference = old
                    .and_then(|m| m.validated_credential_reference())
                    .unwrap_or_else(|| CredentialReference::for_model(&model.id));
                model.mark_missing();
                deferred_delete = Some(reference);
            }
        }
    }
    model.clear_plaintext_key();
    Ok((model, deferred_delete, credential_restore))
}

/// 探测用凭据解析的模型选择规则:指定了 id 却查不到(如前端即时生成、
/// 尚未落盘的新模型)时**不回退** active_model——那会把另一个模型的凭据
/// 发往本次探测的 base_url(手动「测试图片能力」即此场景,向新增第三方端点
/// 静默外发激活模型 key)。仅显式未指定 id 时才回退当前激活模型。
fn saved_model_for_probe<'a>(
    prefs: &'a UserPrefs,
    model_id: Option<&str>,
) -> Option<&'a SavedModel> {
    match model_id {
        Some(id) => prefs.model_by_id(id),
        None => prefs.active_model(),
    }
}

/// Shared probe-key ladder (the three probe commands): a trimmed non-empty
/// form `api_key` wins; otherwise the saved credential for `model_id` is
/// read. Each caller maps the read failure to its own result shape (the
/// local-kind probe swallows it and continues credential-less; the
/// connection/image probes surface a typed error).
///
/// `no_auth` is the form's keyless posture (the "no API key needed"
/// declaration active in the modal). It short-circuits the whole ladder:
/// neither the typed key nor the record's saved credential may ride the
/// probe — the test must exercise the same posture the form will save
/// (mirrors `bridge::api_key`'s declaration-before-env/keyring ordering;
/// the frontend already sends an empty key, this closes the saved-credential
/// fallback it cannot see).
///
/// Boundary (round-5 review): the declaration short-circuit lives in the
/// `no_auth` FLAG, which only form-flow callers send. A legacy caller that
/// passes a typed key with `no_auth = false` on a declared record sends that
/// typed credential — deliberate: the saved-credential leg (the only leg a
/// record posture can govern) IS server-guarded below, and a caller asking
/// to probe WITH a key is overriding the posture explicitly.
fn resolve_probe_key(
    api_key: &str,
    model_id: Option<&str>,
    no_auth: bool,
) -> Result<Option<String>, String> {
    if no_auth {
        return Ok(None);
    }
    let provided = api_key.trim();
    if !provided.is_empty() {
        return Ok(Some(provided.to_string()));
    }
    resolve_saved_model_key(model_id)
}

fn resolve_saved_model_key(model_id: Option<&str>) -> Result<Option<String>, String> {
    resolve_saved_model_key_with(&SystemCredentialStore::new(), model_id)
}

fn resolve_saved_model_key_with(
    store: &dyn CredentialStore,
    model_id: Option<&str>,
) -> Result<Option<String>, String> {
    // Read-only pre-validation probe (round-11 finding 2): the persisting
    // `load()` would quarantine a corrupt settings.json here — a nominally
    // read-only probe consuming the quarantine lets the next save see a
    // clean first-run state and commit defaults over the user's config.
    // A degraded store surfaces a read failure instead (the same shape a
    // keyring-read failure takes), which each probe caller already maps:
    // the local-kind probe continues credential-less, the connection/image
    // probes report `credential_unavailable`.
    let Some(prefs) = UserPrefs::load_for_validation() else {
        return Err(
            "settings read degraded: the existing settings file could not be read or parsed; the saved credential cannot be resolved (fix or remove settings.json, then retry)"
                .to_string(),
        );
    };
    let Some(model) = saved_model_for_probe(&prefs, model_id) else {
        return Ok(None);
    };
    // Server-side backstop: a record that itself declares the endpoint keyless
    // must never surface a stored credential through this ladder, regardless
    // of which caller (or client version) is asking. The frontend posture flag
    // covers the form flow, but a hand-edited settings.json can carry both
    // `auth_mode = "none"` and a live `credential_ref` (normalization clears
    // the declaration only for local/managed records, never the credential),
    // and the vision-model picker probes a *different* saved record whose
    // posture the edited form cannot know. Mirrors `bridge::api_key`'s
    // declaration-before-keyring ordering.
    if codewhale_config::auth_mode_disables_api_key(model.auth_mode.as_deref()) {
        return Ok(None);
    }
    let Some(reference) = model.validated_credential_reference() else {
        return Ok(None);
    };
    store.get(&reference).map_err(|e| e.user_message())
}

#[tauri::command]
pub async fn submit_feedback(
    request: crate::features::feedback::FeedbackSubmitRequest,
) -> Result<crate::features::feedback::FeedbackReceipt, String> {
    crate::features::feedback::submit_feedback(request)
        .await
        .map_err(|e| e.to_string())
}

/// 实际生效的模型配置（环境变量可能覆盖 settings.json）。
/// 前端设置页初始化时优先用这个，避免"改了 settings 但实际不生效"的困惑。
#[derive(Debug, Clone, Serialize)]
pub struct EffectiveModelConfig {
    pub preset: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub credential_state: CredentialState,
    pub has_secret: bool,
    pub provider: String,
    pub provider_kind: Option<String>,
    pub vendor: Option<String>,
    pub endpoint_mode: Option<String>,
    pub requires_user_api_key: bool,
    /// 被环境变量覆盖的字段名列表（如 `["model", "base_url"]`）。
    /// 空列表表示全部走 settings.json，用户修改会生效。
    pub env_overrides: Vec<String>,
}

/// Effective-credential-state display. A keyless declaration is the endpoint
/// contract — no code path reads a credential for such a route — so an env
/// key override must not render as the record's credential state (or list
/// `api_key` among the live env overrides); the record state (normally
/// Missing after the keyless save deleted the credential) is the truthful
/// display. Undeclared records keep the historical env-override precedence.
fn credential_state_for_display(
    env_api_key: bool,
    declares_no_auth: bool,
    record_state: CredentialState,
) -> CredentialState {
    if env_api_key && !declares_no_auth {
        CredentialState::EnvOverride
    } else {
        record_state
    }
}

/// Shared tail of [`get_effective_model_config`]: the display construction
/// over an already-resolved bridge. Extracted so the keyless wiring
/// (declaration → credential state + env-override list) is unit-pinnable,
/// not just the pure display helper — a refactor that stops threading the
/// declaration into this construction must fail a test, not a review.
fn build_effective_model_config(
    bridge: &crate::features::assistant::platform::bridge::Pinvou3Bridge,
    env_api_key: bool,
) -> EffectiveModelConfig {
    let mut env_overrides = Vec::new();
    if std::env::var("DEEPSEEK_MODEL").is_ok() {
        env_overrides.push("model".to_string());
    }
    if std::env::var("DEEPSEEK_BASE_URL").is_ok() {
        env_overrides.push("base_url".to_string());
    }
    let declares_no_auth = bridge.effective_model_declares_no_auth();
    if env_api_key && !declares_no_auth {
        env_overrides.push("api_key".to_string());
    }
    if std::env::var("DEEPSEEK_PROVIDER").is_ok_and(|provider| provider == bridge.provider()) {
        env_overrides.push("provider".to_string());
    }
    let effective = bridge.effective_model_owned();
    let preset = effective
        .as_ref()
        .map(|model| model.preset)
        .unwrap_or_default()
        .as_str();
    // 运行时模型准备固定 passthrough（无后台托管凭据），是否要求用户 Key
    // 完全由 bridge 的鉴权判定（provider + base_url）决定。
    let requires_user_api_key = bridge.api_key_required();
    EffectiveModelConfig {
        preset: preset.to_string(),
        model: bridge.model(),
        base_url: bridge.base_url(),
        api_key: String::new(),
        credential_state: credential_state_for_display(
            env_api_key,
            declares_no_auth,
            effective
                .as_ref()
                .map(|model| model.credential_state)
                .unwrap_or(CredentialState::Missing),
        ),
        has_secret: effective
            .as_ref()
            .map(|model| model.has_secret)
            .unwrap_or(false),
        provider: bridge.provider(),
        provider_kind: effective
            .as_ref()
            .and_then(|model| model.provider_kind.clone()),
        vendor: effective.as_ref().and_then(|model| model.vendor.clone()),
        endpoint_mode: effective
            .as_ref()
            .and_then(|model| model.endpoint_mode.clone()),
        requires_user_api_key,
        env_overrides,
    }
}

#[tauri::command]
pub async fn get_effective_model_config(
    session_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<EffectiveModelConfig, String> {
    // 读 disk 最新 prefs，并按当前会话解析真正绑定的模型。
    // Round-51 review: the prefs load + credential-state refresh inside the
    // closure are blocking disk/keyring reads on the cross-process settings
    // family — join them on a blocking worker (the save_model rationale).
    // Only the in-memory snapshot stays on the caller side: State cannot
    // enter the 'static closure.
    let bridge = pool.bridge.clone();
    let store = store.inner().clone();
    join_blocking("get_effective_model_config", move || {
        let mut bridge = bridge;
        bridge.prefs = refresh_safe_prefs(UserPrefs::load());
        let session_model_id = session_id
            .as_deref()
            .and_then(|id| store.session_model_id(id));
        bridge.session_model = session_model_id
            .as_deref()
            .and_then(|id| bridge.prefs.model_by_id(id).cloned());
        let env_api_key = std::env::var(MODEL_API_KEY_ENV_OVERRIDE)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false);
        Ok(build_effective_model_config(&bridge, env_api_key))
    })
    .await
}

/// 「添加模型」方案:列出已保存模型 + 当前全局默认 id(前端高亮)。
#[derive(Debug, Clone, Serialize)]
pub struct ModelListItem {
    #[serde(flatten)]
    pub model: SavedModel,
    pub readonly: bool,
    pub system: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl From<SavedModel> for ModelListItem {
    fn from(model: SavedModel) -> Self {
        Self {
            model,
            readonly: false,
            system: false,
            kind: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelsView {
    pub models: Vec<ModelListItem>,
    pub active_model_id: Option<String>,
    /// 读取降级标记(r13 复审 P2):settings.json 存在但读不出(非 NotFound
    /// 错误)或内容不可解析时,list_models 仍以成功响应回退安全默认值——
    /// 该(空)列表不是权威观察。前端按失败等价处理(冻结守卫、缺席不算
    /// 删除证据),存储恢复前的重复保存不会落第二个记录 id。正常读取恒为
    /// false(含全新安装的干净空态)。
    pub fallback: bool,
}

#[tauri::command]
pub async fn list_models() -> Result<ModelsView, String> {
    // Round-51 review: the load + credential-state refresh below are
    // blocking disk/keyring reads on the cross-process settings family —
    // join them on a blocking worker (the save_model rationale).
    join_blocking("list_models", move || {
        let (prefs, read_degraded) = UserPrefs::load_with_read_provenance();
        let prefs = refresh_safe_prefs(prefs);
        Ok(ModelsView {
            models: prefs
                .advanced
                .saved_models
                .clone()
                .into_iter()
                .map(ModelListItem::from)
                .collect(),
            active_model_id: prefs.advanced.active_model_id.clone(),
            fallback: read_degraded,
        })
    })
    .await
}

/// 探测本地/内网 OpenAI 兼容端点的服务类型（Ollama / vLLM / LM Studio / 通用）。
/// 结果按 base_url TTL 缓存（`model_endpoint::probe_local_server_kind`），
/// 前端在模型编辑/选择时按需调用，把探测结果下发到 UI：
/// - vllm → 显示 off/low/medium/high 档位（底座真实支持）
/// - ollama → 显示思考开关（off/on，档位被底座归一为 think 布尔）
/// - lmstudio / generic → 提示「该端点暂不支持思考档位调节」，避免用户
///   调了个寂寞（底座 openai wire route 对 reasoning_effort 是空操作）。
///
/// Inputs and credential resolution match test_model_connection: a freshly
/// typed form key (api_key) wins, otherwise the saved credential (model_id)
/// is read. The probe request must carry credentials — authenticated vLLM
/// (`--api-key`) returns 401 on `/v1/models`, so probing without credentials
/// misclassifies the authenticated endpoint as generic and the UI falsely
/// reports "thinking tiers are not supported on this endpoint".
///
/// 该命令经 web domain-adapter 暴露给前端，此处必须守住
/// `probe_local_server_kind` 的文档契约「只对本地/私网端点探测」：
/// 非本地地址直接返回 generic，不发出任何网络请求——前端的前置校验
/// （SettingsView 的 `baseUrlUsesLocalOrPrivate`）不是防线，可被绕过。
#[tauri::command]
pub async fn probe_local_server_kind(
    base_url: String,
    api_key: Option<String>,
    model_id: Option<String>,
    no_auth: Option<bool>,
) -> Result<String, String> {
    if !crate::features::assistant::platform::bridge::base_url_uses_local_or_private(&base_url) {
        return Ok("generic".to_string());
    }
    // Same resolution as test_model_connection: a freshly typed form key wins,
    // otherwise the saved credential is read. A credential-read failure does
    // not block the probe (continue as credential-less) — with credentials
    // missing the probe still identifies auth-free endpoints; authenticated
    // endpoints 401 into generic, the same semantics as an unreachable probe.
    // `no_auth` is the form's keyless posture (absent = false, matching the
    // other probe commands for older web/remote-control callers): while the
    // declaration is active, neither the retained form key nor the record's
    // saved credential may ride the automatic tier probe — it hits the very
    // URL the user is declaring keyless, before any save.
    let bearer = match resolve_probe_key(
        api_key.as_deref().unwrap_or(""),
        model_id.as_deref(),
        no_auth.unwrap_or(false),
    ) {
        Ok(Some(key)) => Some(key.trim().to_string()).filter(|k| !k.is_empty()),
        // Includes the swallowed credential-read failure: continue
        // credential-less rather than blocking the probe.
        _ => None,
    };
    let kind =
        crate::core::model_endpoint::probe_local_server_kind(&base_url, bearer.as_deref()).await;
    Ok(match kind {
        crate::core::model_endpoint::LocalServerKind::Vllm => "vllm".to_string(),
        crate::core::model_endpoint::LocalServerKind::Tachyon => "tachyon".to_string(),
        crate::core::model_endpoint::LocalServerKind::Ollama => "ollama".to_string(),
        crate::core::model_endpoint::LocalServerKind::Sglang => "sglang".to_string(),
        crate::core::model_endpoint::LocalServerKind::LlamaCpp => "llamacpp".to_string(),
        crate::core::model_endpoint::LocalServerKind::KoboldCpp => "koboldcpp".to_string(),
        crate::core::model_endpoint::LocalServerKind::LmDeploy => "lmdeploy".to_string(),
        crate::core::model_endpoint::LocalServerKind::DockerModelRunner => {
            "dockermodelrunner".to_string()
        }
        crate::core::model_endpoint::LocalServerKind::LmStudio => "lmstudio".to_string(),
        crate::core::model_endpoint::LocalServerKind::Generic => "generic".to_string(),
    })
}

/// Reads the saved API Key of a model when the user explicitly clicks "Show" in
/// the model editor. Credentials overridden by environment variables are not
/// echoed back, so the UI is never handed a value it does not own and a save
/// would not overwrite.
/// Boundary (round-5 review): the keyless declaration is deliberately NOT
/// consulted here — "Show" answers "what is stored in the keychain for this
/// record", and normal UI flow hides the key row for a keyless declaration so
/// the button is unreachable; residual credentials inside the model-service
/// namespace (a hand-edited double state in settings.json) are echoed truthfully.
/// Cross-service `credential_ref` values (pointing at search/ACP or other
/// namespaces) are never followed and return None.
#[tauri::command]
pub async fn reveal_model_api_key(id: String) -> Result<Option<String>, String> {
    // Round-51 review: the prefs load + the keyring get below are blocking
    // disk/keyring reads on the cross-process settings family — join them on
    // a blocking worker (the save_model rationale), unchanged error plumbing.
    join_blocking("reveal_model_api_key", move || {
        let prefs = refresh_safe_prefs(UserPrefs::load());
        let model = prefs
            .model_by_id(&id)
            .ok_or_else(|| format!("model not found: {id}"))?;
        if model.credential_state == CredentialState::EnvOverride {
            return Ok(None);
        }
        let Some(reference) = model.validated_credential_reference() else {
            return Ok(None);
        };
        SystemCredentialStore::new()
            .get(&reference)
            .map_err(|e| sanitize_command_error("reveal_model_api_key", e.user_message()))
    })
    .await
}

/// 增或改一条模型(按 id)。前端负责生成稳定 id。
/// 保存只落盘,不做连接/识图探测:图片输入能力默认「自动处理」
/// (pinvou 档,内置已验证能力表兜底,见 `effective_image_capability`);
/// 需要确证时用户可在表单里手动「测试图片能力」。
#[tauri::command]
pub async fn save_model(
    model: SavedModel,
    edit_intent: Option<bool>,
    pool: State<'_, EnginePool>,
) -> Result<(), String> {
    // Round-51 review: the settings transaction holds the cross-process
    // settings.json.lock across keychain I/O (the CLI's models family writes
    // the same transaction from a second process), so the blocking body
    // joins a spawn_blocking worker — the same rationale as round-50's
    // codex.rs conversion: these runtime workers also drive the engine
    // session pumps.
    let store = SystemCredentialStore::new();
    let persisted = join_blocking("save_model", move || {
        save_model_inner(model, edit_intent, &store)
    })
    .await?;
    // Notify with the ACTUAL persisted id (review P2): the transaction may
    // have reconciled the fresh allocation onto an existing record.
    pool.mark_model_updated(&persisted);
    Ok(())
}

/// Prefix the machine-readable refusal token onto a command-layer error
/// message: `[refusal:<code>] <message>`.
///
/// The English sentence stays verbatim after the token, modulo the
/// command-layer redaction that runs over the whole assembled string
/// (round-5 review scope note): the quarantined arm's evidence path
/// (`settings.json.corrupt-<timestamp>`) is itself secret-shaped and
/// blank-caps to `[REDACTED]` — acceptable, since the GUI renders
/// localized copy for that code and the path is recoverable from the
/// quarantine directory. Logs and any consumer that only reads the
/// message keep working for every other arm. The frontend strips the
/// token and renders localized copy for the code. Only the GUI command
/// layer emits it — the prefs entry points the CLI uses return the bare
/// message.
fn with_refusal_tag(message: String, refusal: Option<SettingsRefusal>) -> String {
    match refusal {
        Some(code) => format!("[refusal:{}] {message}", code.as_str()),
        None => message,
    }
}

/// [`with_refusal_tag`] for the (currently at most two) leading tags a
/// single command error can carry (round-1014 review P2, round two): the
/// interrupted-replacement classification (primary) can co-occur with a
/// failed credential rollback (`TransactionError::secondary_refusal`), and
/// the UI must receive BOTH codes to render both localized recovery steps.
/// Tokens are prepended in order so the primary tag leads (the frontend
/// parser's first-token-wins keeps the primary classification while the
/// composed join renders every classified step); a duplicated code is
/// emitted once — consecutive identical tags carry no extra information and
/// would render the same step twice.
fn with_refusal_tags(message: String, refusals: [Option<SettingsRefusal>; 2]) -> String {
    // Prepend in REVERSE so the FIRST entry ends up leading: each prepend
    // sits before everything already emitted, so iterating front-to-back
    // would put the secondary tag first (caught red by the dual e2e pin).
    let mut tagged = message;
    let mut emitted: Option<SettingsRefusal> = None;
    for code in refusals.into_iter().flatten().rev() {
        if emitted == Some(code) {
            continue;
        }
        tagged = format!("[refusal:{}] {tagged}", code.as_str());
        emitted = Some(code);
    }
    tagged
}
/// Testable core of [`save_model`]: the engine-pool notification stays with
/// the command, mirroring [`delete_model_inner`].
pub(super) fn save_model_inner(
    mut model: SavedModel,
    edit_intent: Option<bool>,
    store: &dyn CredentialStore,
) -> Result<String, String> {
    let model_id = model.id.clone();
    // Same ordering contract as `delete_model`: the destructive keyring
    // delete returned by `apply_model_credential_with_refusal` runs in the
    // post-commit hook, still inside the prefs-lock critical section — after the prefs
    // save has committed (a failed delete then only leaves an orphaned
    // credential, the benign direction) and serialized against a concurrent
    // replacement of the same model credential, whose keyring write also
    // runs under the prefs lock.
    let deferred_delete = std::cell::RefCell::new(None);
    // A captured working secret for the commit-failure restore (review P2):
    // see apply_model_credential_with_refusal's Replace arm.
    let credential_restore = std::cell::RefCell::new(None);
    // Identity resolution BEFORE credential processing (review P2): the
    // upsert may reconcile a freshly allocated id onto an existing record
    // with the same canonical identity — the retained record carries the
    // credential reference/state and any other stored configuration, so the
    // credential arm must see THAT record as `old` (a keep-existing key
    // must keep the retained record's secret, not degrade to Missing), and
    // the reconciled id must never overwrite the retained record's stored
    // configuration. Mirrors the frontend canonical identity (trim +
    // lowercase + one trailing :latest on the model; trim → strip suffix →
    // trim on the endpoint) so the resolution agrees with the guard.
    let resolved = std::cell::RefCell::new(model.id.clone());
    // Round-36 review (zhuowp P2, round four): a synthesized-replacement Add
    // converts the stock row — the stock id is PRESERVED and active carries
    // forward when the stock row was the active model.
    let retired_stock_active = std::cell::Cell::new(false);
    // Which refusal stopped this save, for the command-layer token below.
    // Same side-channel shape as the RefCells above: the transaction's
    // closure error type is the plain String prefs (and the CLI) already
    // contract on, so the classification cannot ride the error itself.
    let refusal = std::cell::Cell::new(None::<SettingsRefusal>);
    let transaction = UserPrefs::update_transaction_with_recovery_classified(
        |prefs| {
            prefs.normalize_model_record(&mut model);
            // An explicitly selected existing id takes precedence over the
            // identity fallback (review P2): the SettingsView intentionally
            // allows identity-unchanged edits of legacy twin records, and
            // resolving B's identity to first-match A would overwrite A and
            // never edit B. Canonical reconciliation applies only when the
            // incoming id does not exist — a genuinely fresh allocation.
            //
            // A fresh allocation whose identity resolves to an EXISTING
            // record (review P2, the delayed-rewrite witness: the previous
            // shape adopted the hit as the target id, destination_conflicts
            // saw an unchanged identity and upsert took its same-ID
            // replacement arm — the fresh-Add conflict arm never fired and
            // the unselected record's name/limits/options were replaced by
            // the form's fresh defaults) is an ADD onto an occupied
            // identity, never an edit of a record the user selected:
            // BOTH shapes are refusals surfaced BEFORE any credential
            // effect (the follow-up that removed the keyless idempotent
            // no-op: silently reporting success while persisting nothing
            // closed the form over a payload that was never stored —
            // --name, the limits and every other flag were discarded).
            let (target_id, old) = if prefs.model_by_id(&model.id).is_some() {
                let retained = prefs.model_by_id(&model.id).cloned();
                (model.id.clone(), retained)
            } else if edit_intent.unwrap_or(false) {
                // 编辑意图 + 已选 id 消失（review P2）：表单在保存用户显式
                // 选中的既有记录；id 已不在表（编辑期间被删，身份可能已
                // 被重建或没有）时，把这次编辑折叠进撞身份的既有记录会静默
                // discard the user's edits: refuse and keep the editor open.
                // Both collision shapes are refused here rather than applying
                // an implicit idempotent add.
                // REVIEW round-7: bare message — the transaction's single
                // classified wrap below adds the `save_model: ` prefix and the
                // redaction exactly once (the former inner wrap doubled the
                // prefix on every surfaced refusal), and attaches this arm's
                // `[refusal:<code>] ` token from the Cell.
                refusal.set(Some(SettingsRefusal::RecordRemovedDuringEdit));
                return Err(String::from(
                    "the selected model was removed while this editor was open; reopen the model list and edit the current record",
                ));
            } else if let Some(hit) = prefs.resolve_model_identity(
                &model.model,
                model.preset,
                &model.base_url,
                Some(&model.effective_route()),
            ) {
                // Round-36 review (zhuowp P2-3): a fresh install synthesizes
                // the stock first-run row (id "default", keyless). An add
                // resolving onto it REPLACES that row — proceed as a fresh
                // add instead of idempotent-reporting the stock id or
                // conflicting on an identity the user never chose.
                let stock_was_active =
                    prefs.advanced.active_model_id.as_deref() == Some(hit.as_str());
                if prefs.remove_synthesized_default_row(&hit) {
                    // Round-36 review (zhuowp P2, round four): the replacement
                    // CONVERTS the stock row — keep its id so conversations
                    // bound to the stock id and vision references to it stay
                    // valid instead of failing the next engine spawn, and the
                    // active pointer carries forward rather than silently
                    // falling to an unrelated earlier model.
                    retired_stock_active.set(stock_was_active);
                    model.id = hit.clone();
                    // Round-36 review (J P2 + zhuowp P2, round eight): the
                    // retained stock id can exact-match a SURVIVING
                    // cross-family spelling; refuse BEFORE the credential
                    // side effect (the in-lock recovery covers any later
                    // mutation error, but the common case stays
                    // side-effect-free). Same normalization for a vision
                    // fallback the retained id turns into a self-reference.
                    if prefs.identity_occupied(&model.id, &model) {
                        // REVIEW round-7: bare message; the single classified
                        // wrap adds the prefix + redaction + token once.
                        refusal.set(Some(SettingsRefusal::ConvertedStockIdentityOccupied));
                        return Err(String::from(
                            "another model already exists at the converted stock identity after normalization; pick a distinct endpoint or model name",
                        ));
                    }
                    if model.vision_model_id.as_deref() == Some(model.id.as_str()) {
                        model.vision_model_id = None;
                    }
                    (hit.clone(), None)
                } else {
                    // BOTH shapes of an Add onto an occupied identity are
                    // refusals, surfaced through the same classified wrap at
                    // the transaction exit. A keyless Add used to report the retained id and
                    // return Ok(()) while persisting NOTHING: save_model returns
                    // (), so the UI closed with success and the whole form
                    // payload (name, limits, vision model, ...) was silently
                    // discarded. A success-shaped no-op is not an option — the
                    // user must be told a record already owns that identity.
                    // REVIEW round-7: bare message; the single classified
                    // wrap adds the prefix + redaction + token once (the
                    // inner wrap used to surface "save_model: save_model: …").
                    refusal.set(Some(SettingsRefusal::DuplicateModelIdentity));
                    return Err(format!(
                        "a model with the same name and endpoint already exists (id {hit}); edit that record to change its configuration or replace its credential"
                    ));
                }
            } else {
                // Genuinely new identity: keep the fresh allocation; there
                // is no retained record, so no destination check (the
                // identity is unoccupied by the resolver's own miss) — the
                // upsert's locked collision line stays as defense in depth.
                (model.id.clone(), None)
            };
            resolved.borrow_mut().clone_from(&target_id);
            if let Some(old_ref) = old.as_ref() {
                // Identity-CHANGING edit: the final normalized destination
                // must not collide with ANOTHER record — the form key check
                // ran against a possibly stale list, and a double trailing
                // completion segment can pass it and normalize onto an
                // occupied identity (review P2). Edits that keep the
                // record's own legacy identity are exempt (the twin-edit
                // case above).
                if prefs.destination_conflicts(&target_id, old_ref, &model) {
                    refusal.set(Some(SettingsRefusal::DestinationIdentityOccupied));
                    return Err(String::from(
                        "another model already exists at the target identity after normalization; pick a distinct endpoint or model name",
                    ));
                }
                // Keep the retained record's id so its references stay
                // stable; the rest of the record is the caller's new data.
                model.id = target_id.clone();
            }
            // REVIEW round-7: no inner prefix — the single classified wrap
            // below sanitizes once (the inner wrap doubled the prefix); this
            // call only surfaces the credential arm's refusal code.
            let mut credential_refusal = None;
            let applied = apply_model_credential_with_refusal(
                model,
                old.as_ref(),
                store,
                &mut credential_refusal,
            );
            let (model, deferred, restore) = match applied {
                Ok(applied) => applied,
                Err(e) => {
                    if let Some(code) = credential_refusal {
                        refusal.set(Some(code));
                    }
                    return Err(e);
                }
            };
            *deferred_delete.borrow_mut() = deferred;
            *credential_restore.borrow_mut() = restore;
            // Conflict propagation (review P2): an Add reaching an occupied
            // identity must surface as an error (the frontend guard is the
            // first line; this locked check is the last) — the caller then
            // reports "already exists" instead of silently replacing a
            // record the user did not select.
            // `upsert_model` refuses only on the occupied-identity conflict
            // (its sole error arm), so any error here classifies as one.
            let persisted_id = match prefs.upsert_model(model) {
                Ok(id) => id,
                Err(e) => {
                    refusal.set(Some(SettingsRefusal::DuplicateModelIdentity));
                    return Err(e);
                }
            };
            if retired_stock_active.get() {
                prefs.advanced.active_model_id = Some(persisted_id.clone());
            }
            resolved.borrow_mut().clone_from(&persisted_id);
            Ok(())
        },
        || {
            if let Some(reference) = deferred_delete.borrow_mut().take() {
                if let Err(error) = store.delete(&reference) {
                    log::warn!(
                        "save_model: model {model_id} saved without its keyring secret (the \
                         delete failed): {}",
                        error.user_message()
                    );
                }
            }
        },
        // Commit failure after a Replace (review P2): restore the captured
        // working secret so the saved model's credential keeps working
        // instead of silently using the key the failed save wrote. The
        // recovery hook runs INSIDE the transaction's critical section —
        // a restore executed after the locks were released would race a
        // concurrent writer that commits a newer secret for the same
        // reference and silently undo it (review P2, delayed-restore
        // witness). Restoration errors are returned and appended to the
        // transaction error (never swallowed).
        || {
            match credential_restore.borrow_mut().take() {
                None => Ok(()),
                // The shared restore owns the peer guard (the BACKEND read
                // compared against the value THIS save wrote) and the
                // verified-absence delete — the same rules the CLI runs.
                // Every failure is reported with the store's own message.
                Some(restore) => {
                    restore_credential_after_failed_commit(store, &restore).map_err(|failure| {
                        match failure {
                            CredentialRestoreFailure::PeerCheck(message)
                            | CredentialRestoreFailure::Restore(message)
                            | CredentialRestoreFailure::Delete(message) => message,
                        }
                    })
                }
            }
        },
    );
    // The classified transaction: a refusal recorded by the closure wins over
    // the transaction's own degraded-read refusal, EXCEPT that a failed
    // credential rollback (`CredentialRecoveryFailed`) overrides any
    // closure-side code (e.g. duplicate_identity) because the store may hold
    // the failed save's value while the configuration was not updated — the
    // localized copy must surface that warning. The transaction's own
    // save-commit classification (`SettingsRecoveryRequired` for an
    // interrupted replacement that left the live settings.json missing,
    // round-1014 review P2) arrives through `error.refusal` on the same
    // channel and needs no special casing here: no closure-side code can
    // co-occur with it (the closure already succeeded), and the recovery
    // guidance must not be masked. Round-1014 review P2 (round two): that arm
    // can additionally carry a FAILED credential rollback on
    // `error.secondary_refusal` — restoring the old file still leaves the
    // independent store at the rejected new value — so BOTH codes ride the
    // command error as consecutive leading `[refusal:<code>]` tokens and the
    // frontend renders both localized recovery steps. The English sentence
    // after them is unchanged (logs and the CLI-facing prefs paths never see
    // the tokens — only this GUI command layer emits them). The degraded-read
    // gate returns before the closure runs, so the closure cell and the gate
    // code are normally mutually exclusive; the explicit recovery-failed
    // priority is the one deliberate override.
    if let Err(error) = transaction {
        let primary = match error.refusal {
            Some(SettingsRefusal::CredentialRecoveryFailed) => error.refusal,
            _ => refusal.get().or(error.refusal),
        };
        let sanitized = sanitize_command_error(
            "save_model",
            with_refusal_tags(error.message, [primary, error.secondary_refusal]),
        );
        // Keep the full failure (token + redacted English sentence, including
        // any appended `; credential recovery failed: ...` clause) in the log.
        // The rollback failure is also surfaced through the dedicated
        // CredentialRecoveryFailed refusal code above, so the UI can warn the
        // user instead of claiming the saved configuration is unchanged.
        log::warn!("save_model failed: {sanitized}");
        return Err(sanitized);
    }
    // The ACTUAL persisted id (review P2): identity reconciliation can keep
    // an existing record, and the pool notification must bump THAT record —
    // a key replacement updates its credential reference without changing
    // any sanitized SavedModel field, so a wrong-id bump leaves both the
    // fields and the retained id's revision unchanged and a cached engine
    // keeps running with its previously captured key.
    Ok(resolved.into_inner())
}

/// 删一条模型。至少保留一条;删到当前 active 会自动回退列表首条。
#[tauri::command]
pub async fn delete_model(id: String) -> Result<(), String> {
    // Round-51 review: same cross-process settings-lock rationale as
    // [`save_model`] — join the blocking transaction on a worker.
    let store = SystemCredentialStore::new();
    join_blocking("delete_model", move || delete_model_inner(&id, &store)).await
}

pub(super) fn delete_model_inner(id: &str, store: &dyn CredentialStore) -> Result<(), String> {
    // The keyring delete runs in the post-commit hook, still inside the
    // prefs-lock critical section: deleting first would leave a
    // configured-but-secretless model when the save then fails, and deleting
    // after the lock was released would let a concurrent replacement of the
    // same model credential commit a fresh secret that the stale delete then
    // destroys. After a successful save, a failed delete only leaves an
    // orphaned credential (the benign direction).
    let reference_to_delete = std::cell::RefCell::new(None);
    UserPrefs::update_transaction_with_post_commit(
        |prefs| {
            if prefs.advanced.saved_models.len() <= 1 {
                return Err("至少保留一个模型".to_string());
            }
            if let Some(reference) = prefs
                .model_by_id(id)
                .and_then(|m| m.validated_credential_reference())
            {
                *reference_to_delete.borrow_mut() = Some(reference);
            }
            prefs.remove_model(id);
            Ok(())
        },
        || {
            if let Some(reference) = reference_to_delete.borrow_mut().take() {
                if let Err(error) = store.delete(&reference) {
                    log::warn!(
                        "delete_model: model {id} removed, but its keyring secret could not \
                         be deleted: {}",
                        error.user_message()
                    );
                }
            }
        },
    )
    .map(|_| ())
    .map_err(|e| sanitize_command_error("delete_model", e))?;
    Ok(())
}

/// 设全局默认模型(新建会话继承它)。不打断已在用的会话——它们各自保持 spawn
/// 时的模型,想换在该会话的 chip 里切。
#[tauri::command]
pub async fn set_active_model(id: String) -> Result<(), String> {
    // Round-51 review: same cross-process settings-lock rationale as
    // [`save_model`] — join the blocking transaction on a worker.
    join_blocking("set_active_model", move || {
        UserPrefs::update_transaction(|prefs| {
            if prefs.model_by_id(&id).is_none() {
                return Err(format!("model not found: {id}"));
            }
            prefs.advanced.active_model_id = Some(id);
            Ok(())
        })
        .map(|_| ())
        .map_err(|e| sanitize_command_error("set_active_model", e))
    })
    .await
}

/// Session-model existence gate shared by [`set_session_model`] (extracted
/// so the degraded-vs-missing diagnosis is unit-testable without engine
/// pool state). A degraded read is a different fault from a missing model
/// (round-11 finding 9): "model not found" would send the user hunting for
/// a model that may well exist while settings.json itself is unreadable.
fn ensure_model_id_exists(model_id: &str) -> Result<(), String> {
    let Some(prefs) = UserPrefs::load_for_validation() else {
        return Err(
            "settings read degraded: the existing settings file could not be read or parsed; the model list cannot be verified"
                .to_string(),
        );
    };
    if prefs.model_by_id(model_id).is_none() {
        return Err(format!("model not found: {model_id}"));
    }
    Ok(())
}

/// 切某会话当前模型(聊天 chip 热切):写 per-session 绑定 + evict 该会话 engine,
/// 下次发消息用新模型重建。`model_id = None` = 回退全局默认。
/// 前端须保证非生成中调用(evict 会打断正在跑的 turn)。
#[tauri::command]
pub async fn set_session_model(
    session_id: String,
    model_id: Option<String>,
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<(), String> {
    // Aux sessions inherit their parent's binding at creation and a
    // reset drops any per-aux binding silently (round-34 minor 6) — the
    // sibling metadata commands reject aux ids, and this one does too.
    if crate::features::sessions::is_aux_session_id(&session_id) {
        return Err(
            "set_session_model: auxiliary conversations inherit the main session's model"
                .to_string(),
        );
    }
    if let Some(mid) = &model_id {
        ensure_model_id_exists(mid)?;
    }
    pool.switch_session_model(&session_id, model_id)
        .await
        .map_err(|error| format!("set_session_model({session_id}): {error:#}"))?;
    super::sessions::emit_session_event(&app, "session:model_changed", &session_id, "model");
    Ok(())
}

/// 读取聊天 chip 应显示的模型 id。定时会话尚未手动切换时显示任务初始模型，
/// 手动切换后与普通会话一样显示交互选择。
#[tauri::command]
pub async fn get_session_model_id(
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<Option<String>, String> {
    Ok(store.session_model_id(&session_id))
}

/// 当前有效模型的图片输入能力(设计 §6.3/§9.2,阶段 G)。前端选图即时警告据此
/// 提示;发送时 chat 命令仍按同一条解析路径(fresh bridge + 会话模型绑定)复核。
#[derive(Debug, Clone, Serialize)]
pub struct ImageInputCapabilityInfo {
    /// `supported` / `unsupported` / `unknown`(EffectiveImageCapability::as_str)。
    pub capability: String,
    /// `native` / `vision_tool_fallback` / `unsupported`(ImageInputMode::as_str)。
    pub image_mode: String,
    /// 当前有效模型 endpoint 是否本机 loopback(设计 §11.8/§11.9):
    /// false 且走 native 直发时前端提示"图片将发送给模型服务商";
    /// true 时图片字节不离开本机,前端不得显示云上传字样。
    pub is_local_endpoint: bool,
    /// 兜底视觉模型 endpoint 是否本机(§11.8/§11.9):None 表示未配置可用视觉模型。
    /// fallback 路径的图片字节发给视觉模型,云端视觉模型时前端同样必须提示。
    pub vision_is_local_endpoint: Option<bool>,
}

#[tauri::command]
pub async fn get_image_input_capability(
    session_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<ImageInputCapabilityInfo, String> {
    // 与 chat 命令的图片路由同一套解析:fresh bridge 按 session 绑定模型(含本地
    // vLLM served name 探测与运行时凭据准备)。尚无会话(全新草稿)时退化为
    // get_effective_model_config 同款 prefs 直读,按全局默认模型解析。
    let bridge = match session_id.or_else(|| store.active_id()) {
        Some(sid) => pool.fresh_bridge_for(&sid).await.map_err(|error| {
            sanitize_command_error(
                &format!("resolve image input capability for {sid}"),
                format!("{error:#}"),
            )
        })?,
        None => {
            let mut bridge = pool.bridge.clone();
            bridge.prefs = refresh_safe_prefs(UserPrefs::load());
            bridge.session_model = None;
            bridge
        }
    };
    Ok(ImageInputCapabilityInfo {
        capability: bridge.effective_image_capability().as_str().to_string(),
        image_mode: bridge.image_input_mode().as_str().to_string(),
        is_local_endpoint: bridge.is_local_endpoint(),
        vision_is_local_endpoint: bridge.vision_uses_local_endpoint(),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelConnectionTestResult {
    pub ok: bool,
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    pub http_status: Option<u16>,
    /// 端点在 /models 列表里为命中条目自报的上下文/输出长度(§2.4):仅在
    /// 配置模型自己的条目命中时填充,来源恒为 `endpoint`(本路径不做目录
    /// 补全)。未命中/解析失败时四字段全部缺席(skip_serializing_if 保持
    /// 既有 wire 形状)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_from: Option<crate::core::endpoint_discovery::ModelFactSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_from: Option<crate::core::endpoint_discovery::ModelFactSource>,
    /// 事实命中的配置模型 wire 名(`configured_model_name` 的解析结果):
    /// 富化按**已保存记录**的 model 字段探得并匹配条目,而前端表单里的
    /// model 字段是可编辑草稿——编辑表单里未保存的 model-ID 改动会让
    /// 「表单模型」与「事实模型」分叉。前端把空字段填充守卫对齐到这个名字
    /// (表单模型 ≠ fact_model 时不填),而不是拿表单模型跟自己比
    /// (round-3 审 M2);无事实路径(新建表单/未知 id)缺席,既有 wire
    /// 形状不变。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fact_model: Option<String>,
}

fn model_connection_result(
    ok: bool,
    code: &str,
    message: &str,
    detail: Option<String>,
    http_status: Option<u16>,
) -> ModelConnectionTestResult {
    ModelConnectionTestResult {
        ok,
        code: code.to_string(),
        message: message.to_string(),
        detail,
        http_status,
        context_window_tokens: None,
        context_from: None,
        max_output_tokens: None,
        output_from: None,
        fact_model: None,
    }
}

/// 命中条目的端点自报长度对:context/output 成对携带来源(本路径恒
/// `Endpoint`),故只需携带值。
struct MatchedModelFacts {
    context_window_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
}

/// 把命中事实接到既有结果上(其他字段一律不动——错误分类与既有行为
/// 完全不变,成功时只是多带了长度事实)。`fact_model` 携带事实实际匹配
/// 的配置模型 wire 名(round-3 审 M2):无论条目是否命中都设置——前端
/// 据此判断「表单当前模型」是否还是探得事实的那个模型。
fn attach_connection_model_facts(
    mut result: ModelConnectionTestResult,
    facts: Option<MatchedModelFacts>,
    fact_model: Option<String>,
) -> ModelConnectionTestResult {
    result.fact_model = fact_model;
    if let Some(facts) = facts {
        result.context_window_tokens = facts.context_window_tokens;
        result.context_from = facts
            .context_window_tokens
            .map(|_| crate::core::endpoint_discovery::ModelFactSource::Endpoint);
        result.max_output_tokens = facts.max_output_tokens;
        result.output_from = facts
            .max_output_tokens
            .map(|_| crate::core::endpoint_discovery::ModelFactSource::Endpoint);
    }
    result
}

fn model_connection_http_result(status: reqwest::StatusCode) -> ModelConnectionTestResult {
    let status_code = status.as_u16();
    let detail = Some(format!("HTTP {status_code}"));
    // The status ladder itself is shared with the CLI
    // (`model_probe::model_probe_http_code`); this side only attaches the
    // zh summary, resolved by the frontend from the code.
    let code = crate::core::model_endpoint::model_probe_http_code(status);
    let message = match code {
        "ok" => "连接成功，服务可用",
        "redirect" => "服务地址发生跳转，当前测试无法确认可用性",
        "request_invalid" => "请求格式不被服务接受，请检查模型配置",
        "auth_invalid" => "API Key 无效，请检查后重新填写",
        "auth_forbidden" => "当前 API Key 没有访问权限",
        "endpoint_not_found" => "服务地址不正确，或该服务不支持模型列表接口",
        "method_not_allowed" => "服务可以访问，但不支持当前测试方式",
        "billing" => "账户余额不足，请充值后重试，或切换到其他模型",
        "timeout" => "连接超时，请检查网络或本地服务是否启动",
        "rate_limited" => "请求过于频繁或额度不足，请稍后再试",
        "server_unavailable" => "服务暂时不可用，请稍后再试",
        _ => "连接失败，请检查配置后重试",
    };
    model_connection_result(code == "ok", code, message, detail, Some(status_code))
}

/// Shared transport-error classification: the ladder itself lives in
/// `core::model_endpoint::model_probe_transport_code` (shared with the
/// CLI); the connection test and the image-input probe map the returned
/// code to their own zh summaries — no single-language hardcoding in Rust.
fn classify_transport_error(err: &reqwest::Error) -> (&'static str, String) {
    crate::core::model_endpoint::model_probe_transport_code(err)
}

fn model_connection_error_result(err: &reqwest::Error) -> ModelConnectionTestResult {
    let (code, raw) = classify_transport_error(err);
    // The detail passes the redacted underlying error through untouched;
    // the zh summary is resolved by the frontend from the code via
    // connectionMessages (a hardcoded Chinese detail prefix would mix
    // scripts in en/ja interfaces).
    let detail = Some(raw);
    let message = match code {
        "timeout" => "连接超时，请检查网络或本地服务是否启动",
        "tls_error" => "安全证书校验失败，请检查代理或网络环境",
        "dns_failed" => "无法解析服务地址，请检查网络",
        "connection_refused" => "无法连接到服务，请确认本地模型服务已启动",
        _ => "网络连接失败，请检查网络后重试",
    };
    model_connection_result(false, code, message, detail, None)
}

/// 测试连接:GET {base_url}/models(OpenAI 兼容标准端点),验 base_url + key 可达。
#[tauri::command]
pub async fn test_model_connection(
    base_url: String,
    api_key: String,
    model_id: Option<String>,
    no_auth: Option<bool>,
) -> Result<ModelConnectionTestResult, String> {
    Ok(probe_model_connection(
        &base_url,
        &api_key,
        model_id.as_deref(),
        no_auth.unwrap_or(false),
    )
    .await)
}

/// 端点模型自动发现(冻结契约 §2.3):用户点击型薄壳——只做协议解析与
/// key 归一,探测阶梯/错误分类/目录补全全在
/// [`crate::core::endpoint_discovery::probe_endpoint_models`]。JS 侧参数是
/// camelCase(`{baseUrl, apiKey, preset, wire}`),Tauri v2 自动映射到这里的
/// snake_case 形参,不要改名。
#[tauri::command]
pub(crate) async fn probe_endpoint_models(
    base_url: String,
    api_key: Option<String>,
    preset: Option<String>,
    wire: Option<String>,
) -> Result<crate::core::endpoint_discovery::EndpointModelsListing, String> {
    if base_url.trim().is_empty() {
        return Err("empty_base_url".to_string());
    }
    // 与 test_model_connection 的 invalid_url 前置检查同一口径:base 连
    // URL 都解析不了时早退稳定错误串,而不是把「没有 scheme 的裸 host」
    // 之类交给探测阶梯——reqwest 对不可解析地址只会给出 client 层错误,
    // 前端拿到的分类提示会失真。
    if reqwest::Url::parse(base_url.trim()).is_err() {
        return Err("invalid_url".to_string());
    }
    // preset 优先(serde snake_case 反序列化即解析器),失败报稳定小写串;
    // preset 缺省时 wire 兜底,都缺省(或 wire 空)→ OpenAI 兼容。
    let protocol = match preset.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(preset) => {
            let parsed: crate::platform::prefs::ModelPreset =
                serde_json::from_value(serde_json::Value::String(preset.to_string()))
                    .map_err(|_| "unknown_preset".to_string())?;
            crate::core::endpoint_discovery::protocol_for_preset(parsed)
        }
        None => wire
            .as_deref()
            .map(crate::core::endpoint_discovery::protocol_for_wire)
            .unwrap_or(crate::core::endpoint_discovery::DiscoveryProtocol::OpenAiCompatible),
    };
    // None/空白 key 统一落 None:core 会照常 keyless 发请求(keyless 端点
    // 合法;远端 401/403 由 core 归类 AuthRequired)。本命令不读 keyring——
    // 表单 key 是唯一 key 来源,保存凭据属「已保存模型」的生命周期。
    let key = api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string);
    Ok(crate::core::endpoint_discovery::probe_endpoint_models(
        base_url.trim(),
        key.as_deref(),
        protocol,
    )
    .await)
}

/// 连接探测核心:GET models probe URL 验证服务可达与凭据可用。
/// 复用方:设置页「测试连接」按钮。
pub async fn probe_model_connection(
    base_url: &str,
    api_key: &str,
    model_id: Option<&str>,
    no_auth: bool,
) -> ModelConnectionTestResult {
    let url = crate::core::model_endpoint::models_probe_url(base_url);
    let parsed_url = match reqwest::Url::parse(&url) {
        Ok(url) => url,
        Err(e) => {
            return model_connection_result(
                false,
                "invalid_url",
                "服务地址格式不正确",
                Some(e.to_string()),
                None,
            );
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        // 禁用重定向(round-3 审 minor:与发现阶梯同一泄漏面):reqwest 跨源
        // 重定向只剥 Authorization/Cookie 族,anthropic 端点的 `x-api-key`
        // 会原样发给重定向目标。禁用后 3xx 按 `redirect` 码收口(既有映射,
        // 此前因客户端跟随跳转而不可达),提示修 URL 而不是泄 key。
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            return model_connection_result(
                false,
                "client_error",
                "连接测试初始化失败，请稍后重试",
                Some(format!("client: {e}")),
                None,
            );
        }
    };
    // Anthropic 官方端点用 x-api-key + anthropic-version,不接受 Bearer。
    let is_anthropic = crate::core::model_endpoint::is_anthropic_api_url(&parsed_url);
    // 成功 body 的列表形态用同一份已解析 URL 判定(anthropic 官方主机 /
    // gemini 原生路径),不再二次解析。
    let listing_shape = models_listing_shape(&parsed_url);
    let mut req = client.get(parsed_url);
    let key = match resolve_probe_key(api_key, model_id, no_auth) {
        Ok(Some(key)) => key,
        Ok(None) => String::new(),
        Err(e) => {
            return model_connection_result(
                false,
                "credential_unavailable",
                "无法读取已保存的 API Key，请重新填写",
                Some(e),
                None,
            );
        }
    };
    if !key.trim().is_empty() {
        if is_anthropic {
            req = crate::core::model_endpoint::apply_anthropic_auth_headers(req, &key);
        } else {
            req = req.bearer_auth(key.trim());
        }
    }
    let req =
        crate::core::model_endpoint::with_opencode_session_header(req, base_url, "connection-test");
    match req.send().await {
        Ok(mut resp) => {
            // 既有行为(状态阶梯、错误分类)原样保留;成功时额外做一次限长
            // body 读取,把命中条目的自报长度接进结果(§2.4)。
            let result = model_connection_http_result(resp.status());
            if !result.ok {
                return result;
            }
            // model_id 未解析出配置名(None / 未知 id / 空白):没有匹配
            // 目标,连限长 body 读取都不必发生——富化读取只服务命中条目,
            // 借用激活模型名字的回退被 configured_model_name 刻意拒绝。
            // 与发现列表共用 core 的限长读取器(minor-11:同一 chunk 循环、
            // 各自上限;全部 Err 一律折叠为「无事实」,探测结果不受影响)。
            // fact_model 是解析出的配置名本身(round-3 审 M2):即使条目
            // 未命中也回带,前端据此对齐表单模型与事实模型。
            let configured = configured_model_name(model_id);
            let facts = match configured.as_deref() {
                Some(name) => {
                    match crate::core::endpoint_discovery::read_json_body_bounded(
                        &mut resp,
                        CONNECTION_MODELS_BODY_CAP_BYTES,
                    )
                    .await
                    {
                        Ok(value) => connection_model_facts(&value, listing_shape, Some(name)),
                        Err(_) => None,
                    }
                }
                None => None,
            };
            attach_connection_model_facts(result, facts, configured)
        }
        Err(e) => model_connection_error_result(&e),
    }
}

/// 配置模型的 wire 名(事实匹配目标):只按显式 `model_id` 解析已保存模型
/// 的 `model` 字段。凭据阶梯的激活模型回退**不得**延伸到这里——
/// `model_id = None` 是新建表单,借用激活模型的名字会把别人的窗口填进
/// 表单(monitor `parse_models_response`「窗口绝不跨条目借用」同一纪律)。
fn configured_model_name(model_id: Option<&str>) -> Option<String> {
    let id = model_id?.trim();
    if id.is_empty() {
        return None;
    }
    // Read-only pre-validation probe (round-11 finding 2): same reason as
    // `resolve_saved_model_key_with` — the persisting `load()` would let
    // this read-only fact-enrichment probe quarantine a corrupt file. A
    // degraded read folds to None ("no configured name"), which only skips
    // the best-effort body enrichment; the request itself already went out
    // with caller-supplied credentials.
    UserPrefs::load_for_validation()?
        .model_by_id(id)
        .map(|model| model.model.clone())
        // 与 connection_model_facts 的空白拒绝同口径前移(round-5 审 nit):
        // 手改记录的空 model 字段在这里就折成 None,不再为必拒的空白名
        // 白付一次 4 MiB 限长 body 读。
        .filter(|model| !model.is_empty())
}

/// 成功响应的列表形态判定(§2.4):与请求装配同一信号——anthropic 官方
/// 主机走原生 `data` 数组;探测 URL 落在 gemini 原生 `/v1beta/models` 时走
/// `models` 数组;其余按 OpenAI 兼容形态。请求鉴权分支用的
/// `is_anthropic_api_url` 与这里是同一个判定函数,不引入第二套形态信号。
fn models_listing_shape(url: &reqwest::Url) -> ModelsListingShape {
    if crate::core::model_endpoint::is_anthropic_api_url(url) {
        ModelsListingShape::Anthropic
    } else if url.path().ends_with("/v1beta/models") {
        ModelsListingShape::Gemini
    } else {
        ModelsListingShape::OpenAi
    }
}

enum ModelsListingShape {
    OpenAi,
    Anthropic,
    Gemini,
}

/// 成功 body 的限长上限:读取循环收敛在 core 的
/// [`crate::core::endpoint_discovery::read_json_body_bounded`](minor-11,
/// 与发现列表同一读法、各自 cap 常量)。模型列表(2000 条量级)上限
/// 4 MiB 足够;被截断的 body JSON 解析失败 → 无事实,探测结果不受影响。
const CONNECTION_MODELS_BODY_CAP_BYTES: usize = 4 * 1024 * 1024;

/// 连接测试的事实解析(§2.4,纯函数):body 已由共享限长读取器解析为
/// JSON(`Err` 折叠为「无事实」,不进这里),按形态取条目列表,再按
/// monitor `parse_models_response` 的匹配语义找配置模型自己的条目——
/// 精确 id → ASCII 大小写不敏感 → ollama `:latest` 规范形;未命中不填。
/// OpenAI 形态(minor-9/10 与发现阶梯对齐)直接迭代条目——`{data}` 数组
/// **或裸数组**(Together 形态,旧经 `parse_models_response_list` 的实现
/// 不认),context 用 [`crate::core::endpoint_discovery::
/// parse_entry_context_window`](三拼写归一取最紧、拒绝 `max_context_length`
/// 能力上限),output 用 [`crate::core::model_endpoint::
/// parse_entry_output_limit`](三形态取最紧)——字段名知识只此一份;
/// anthropic / gemini 原生形态复用 [`crate::core::endpoint_discovery`]
/// 的共享单条目解析。刻意差异:发现侧 gemini 列表页按 `generateContent`
/// 过滤条目,富化不过滤——配置了哪个条目就匹配哪个。
fn connection_model_facts(
    value: &serde_json::Value,
    shape: ModelsListingShape,
    configured: Option<&str>,
) -> Option<MatchedModelFacts> {
    let configured = configured.map(str::trim).filter(|name| !name.is_empty())?;
    let entries: Vec<(String, Option<u32>, Option<u32>)> = match shape {
        ModelsListingShape::OpenAi => {
            let items = value
                .get("data")
                .and_then(serde_json::Value::as_array)
                .or_else(|| value.as_array())?;
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(serde_json::Value::as_str)?.trim();
                    (!id.is_empty()).then(|| {
                        (
                            id.to_string(),
                            crate::core::endpoint_discovery::parse_entry_context_window(item),
                            crate::core::model_endpoint::parse_entry_output_limit(item),
                        )
                    })
                })
                .collect()
        }
        ModelsListingShape::Anthropic => value
            .get("data")?
            .as_array()?
            .iter()
            .filter_map(|item| {
                crate::core::endpoint_discovery::anthropic_entry_facts(item)
                    .map(|facts| (facts.id, facts.context, facts.output))
            })
            .collect(),
        ModelsListingShape::Gemini => value
            .get("models")?
            .as_array()?
            .iter()
            .filter_map(|item| {
                crate::core::endpoint_discovery::gemini_entry_facts(item)
                    .map(|facts| (facts.id, facts.context, facts.output))
            })
            .collect(),
    };
    let canonical = crate::core::model_endpoint::ollama_canonical_name(configured);
    let matched = entries
        .iter()
        .find(|(id, _, _)| id == configured)
        .or_else(|| {
            entries
                .iter()
                .find(|(id, _, _)| id.eq_ignore_ascii_case(configured))
        })
        .or_else(|| entries.iter().find(|(id, _, _)| id == &canonical))?;
    Some(MatchedModelFacts {
        context_window_tokens: matched.1,
        max_output_tokens: matched.2,
    })
}

/// 测试图片输入能力的结果(设计 §7.3)。`status` 稳定三值,前端据此分态展示:
/// - `supported`: API 接受了图片且给出非空回复;`verified=true` 表示回复提到测试图
///   主体颜色(红/red),是强确认。没提到也算 supported,防止模型表达差异误杀。
/// - `unsupported`: 400/422 等明确参数拒绝,provider 错误摘要在 `summary`。
/// - `error`: 网络/鉴权/超时/空回复等其他失败,与「不支持」严格区分,
///   前端提示用户先确认连接与密钥。
#[derive(Debug, Clone, Serialize)]
pub struct ImageCapabilityTestResult {
    pub status: String,
    pub verified: bool,
    pub summary: String,
    pub http_status: Option<u16>,
    /// Stable machine-readable failure code for frontend-localized copy
    /// (e.g. body-read timeout / interruption / over-cap). Absent on the
    /// historical result shapes to keep their wire shape unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// 内置 64×64 纯红 PNG(base64,133 字节)。离线生成的字节常量:不读磁盘、不引新依赖。
/// 字节必须保持合法 PNG(IHDR/IDAT/IEND 块 CRC 与 zlib 数据均有效),由
/// `image_capability_test_png_is_valid_png` 锚定——损坏的测试图会被 provider
/// 以"failed to decode image"400 拒绝,误报为模型不支持图片。
const IMAGE_CAPABILITY_TEST_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAATElEQVR42u3PQQkAAAgAsetfWiP4FgYrsKZeS0BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEDgCiyp3PDiJWLS3AAAAABJRU5ErkJggg==";
/// 视觉探针提示词:让模型用一个词说出主体颜色,回复短、可校验。
const IMAGE_CAPABILITY_TEST_PROMPT: &str = "这张图片的主体颜色是什么？用一个词回答。";
const IMAGE_CAPABILITY_TEST_MAX_TOKENS: u32 = 64;
/// always-thinking 模型(kimi k3/kimi-for-coding 等)的探测上限:thinking 开启时
/// 先输出大量 reasoning 再输出答案,64 token 会被 thinking 吃掉或触发网关
/// max_tokens 下限 400,导致识图探测误判(2026-08 kimi-for-coding 二次实测)。
/// k3 的思考更长,1024 仍可能被吃满、最终答案被截断——上限提到 4096,
/// 保证 reasoning 之后留得下一个词的回答(2026-08 k3 实测)。
const IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING: u32 = 4096;

fn image_capability_result(
    status: &str,
    verified: bool,
    summary: String,
    http_status: Option<u16>,
) -> ImageCapabilityTestResult {
    ImageCapabilityTestResult {
        status: status.to_string(),
        verified,
        summary,
        http_status,
        code: None,
    }
}

/// 折叠空白并按字符截断,避免 provider 大段错误/回复撑爆设置页。
fn summarize_image_probe_text(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn image_capability_test_payload(model: &str) -> serde_json::Value {
    // Note: never carry temperature — models like kimi-for-coding only accept
    // the default, and an explicit value gets a 400.
    let needs_reasoning_budget =
        crate::features::assistant::image_capability::moonshot_model_needs_reasoning_budget(model)
            || crate::features::assistant::image_capability::xai_model_needs_reasoning_budget(
                model,
            );
    let thinking_model =
        crate::features::assistant::image_capability::moonshot_model_requires_explicit_thinking(
            model,
        );
    let mut payload = serde_json::json!({
        "model": model,
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": IMAGE_CAPABILITY_TEST_PROMPT },
                {
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:image/png;base64,{IMAGE_CAPABILITY_TEST_PNG_BASE64}"),
                    },
                },
            ],
        }],
        // Always-reasoning models (kimi k3 / K3.1 / kimi-for-coding, and
        // xAI's documented always-on grok-4.7 / grok-4.20 rows): reasoning
        // precedes the answer and is billed against the completion budget,
        // so the cap uses the reasoning-tier constant; other models keep 64
        // (ample for a one-word color answer). Budget selection is
        // deliberately a separate predicate from the thinking injection
        // below: K3.1 needs the reasoning budget while its legacy thinking
        // parameter stays omitted (round-5 review — sharing one boolean
        // silently dropped the K3.1 probe budget to 64).
        "max_tokens": if needs_reasoning_budget {
            IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING
        } else {
            IMAGE_CAPABILITY_TEST_MAX_TOKENS
        },
        "stream": false,
    });
    // Models whose contract requires the legacy top-level `thinking` field
    // (kimi-for-coding etc.): same shape as the bridge real send path (see
    // `moonshot_model_requires_explicit_thinking`). Omitting it gets the
    // request rejected by the gateway and the probe misreported as
    // "unsupported" (live-tested 2026-08). K3.1 is deliberately NOT injected
    // here: its contract is the top-level reasoning_effort ladder.
    if thinking_model {
        payload["thinking"] = serde_json::json!({ "type": "enabled" });
    }
    payload
}

/// Anthropic Messages 协议的识图探测 payload:图片用 `image` 块 + base64 source
/// (OpenAI 兼容端点的 image_url data URL 不被 Anthropic 接受)。max_tokens 用
/// thinking 档上限,与 OpenAI 路径同口径,保证回复空间。
fn image_capability_test_payload_anthropic(model: &str) -> serde_json::Value {
    serde_json::json!({
        "model": model,
        "max_tokens": IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING,
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": IMAGE_CAPABILITY_TEST_PROMPT },
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": IMAGE_CAPABILITY_TEST_PNG_BASE64,
                    },
                },
            ],
        }],
    })
}

fn extract_chat_reply_summary(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let content = value
        .get("choices")?
        .as_array()?
        .first()?
        .get("message")?
        .get("content")?;
    match content {
        serde_json::Value::String(text) => Some(text.trim().to_string()),
        // 部分 provider 把 content 拆成 parts 数组。思考块(thinking/reasoning)
        // 不计入回复:always-thinking 模型(kimi k3 等)的思考正文若混入拼接,
        // 会淹没一个词的最终答案,导致测试色匹配失败、识图探测误判。
        serde_json::Value::Array(parts) => Some(
            parts
                .iter()
                .filter(|part| {
                    !matches!(
                        part.get("type").and_then(|kind| kind.as_str()),
                        Some("thinking") | Some("reasoning")
                    )
                })
                .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string(),
        ),
        _ => None,
    }
}

fn extract_provider_error_summary(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(|message| message.as_str())
        .or_else(|| value.get("message").and_then(|message| message.as_str()))?;
    Some(summarize_image_probe_text(message, 200))
}

fn image_capability_response_summary(body: &str, status_code: u16) -> String {
    extract_provider_error_summary(body)
        .or_else(|| {
            let raw = summarize_image_probe_text(body, 200);
            if raw.is_empty() { None } else { Some(raw) }
        })
        .unwrap_or_else(|| format!("HTTP {status_code}"))
}

/// 400/422 错误体是否构成"明确不支持图片输入":需**同时**提及图片相关概念
/// 且带否定/拒绝语境(does not support image、仅支持文本…)。只提 image 不够——
/// 模型名(gpt-image-1 not found)、网关正文同样可能含 image,不能一律归为
/// 模型不支持图片(审阅缺口 #104)。其余 400/422 判"无法确认"。
fn image_rejection_signal(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mentions_image = [
        "image",
        "vision",
        "multimodal",
        "图片",
        "图像",
        "识图",
        "视觉",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword));
    if !mentions_image {
        return false;
    }
    [
        "not support",
        "not accept",
        "cannot",
        "can't",
        "won't",
        "unable to",
        "unsupported",
        "unknown variant", // unknown variant `image_url`(schema 拒绝,如 DeepSeek)
        "expected `text`", // 只接受 text 内容块,未定义 image_url 类型
        "expected text",
        "does not allow",
        "only text",
        "only supports text",
        "only accepts text",
        "text-only",
        "不支持",
        "无法识别",
        "不能识别",
        "无法处理",
        "不能处理",
        "不处理",
        "仅支持文本",
        "只支持文本",
        "仅处理文本",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

/// 2xx 回复是否**明确表示看不到图片**("我看不到图片"等):模型自己承认
/// 不能看图,是"不支持图像识别"的直接证据;其余未识别出测试色的回复
/// (描述了图片/纯模板话术)统一归"未能正确识别图像,原因未知"。
fn reply_explicitly_cannot_see(reply: &str) -> bool {
    let lower = reply.to_lowercase();
    [
        "看不到",
        "没有图片",
        "未看到",
        "无法看到",
        "不能看到",
        "看不了",
        "看不到图片",
        "cannot see",
        "can't see",
        "can not see",
        "no image",
        "no picture",
        "don't see",
        "do not see",
        "not see any",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

/// 按模型回复文本分类(OpenAI choices 与 Anthropic content 提取出文本后共用):
/// ① 识别出测试色 → 支持;② 明确说看不到图片 → 不支持图像识别;
/// ③ 其余未识别出测试色(描述图片/模板话术/给错颜色)→ 未能正确识别图像,原因未知
/// ——可能是请求层(图片未送达/网关剥离)、模型行为(拒绝回答)或能力,不冒充结论。
fn classify_image_reply(reply: &str, status_code: u16) -> ImageCapabilityTestResult {
    let summarized = summarize_image_probe_text(reply, 120);
    // 英文按词边界匹配:contains("red") 会被幻觉回复里的 blurred/tired/scared 等
    // 常见词误判 supported 并持久化 Enabled,之后图片持续路由到非视觉模型。
    // 中文无空格分词,「红」保留子串匹配(中文含「红」的误伤词在识图回复场景极少)。
    let recognized = reply.contains('红')
        || reply.split_whitespace().any(|word| {
            let word = word.trim_end_matches(['.', ',', '!', '?', ';', ':']);
            word.eq_ignore_ascii_case("red")
        });
    if recognized {
        image_capability_result("supported", true, summarized, Some(status_code))
    } else if reply_explicitly_cannot_see(reply) {
        image_capability_result(
            "unsupported",
            false,
            format!("模型回复看不到图片，不支持图像识别（模型回复：{summarized}）"),
            Some(status_code),
        )
    } else {
        image_capability_result(
            "unverified",
            false,
            format!("未能正确识别图像，原因未知（模型回复：{summarized}）"),
            Some(status_code),
        )
    }
}

fn classify_image_capability_http(
    status: reqwest::StatusCode,
    body: &str,
) -> ImageCapabilityTestResult {
    let status_code = status.as_u16();
    if status.is_success() {
        return match extract_chat_reply_summary(body) {
            Some(reply) if !reply.is_empty() => classify_image_reply(&reply, status_code),
            _ => image_capability_result(
                "unverified",
                false,
                "服务接受了请求但返回了空回复，未能正确识别图像，原因未知".to_string(),
                Some(status_code),
            ),
        };
    }
    let summary = image_capability_response_summary(body, status_code);
    match status_code {
        // 400/422 统一两档:错误体点名图片/视觉输入拒绝 → 不支持图像识别;
        // 其余(模型名、参数、网关格式)→ 未能正确识别图像,原因未知。
        400 | 422 if image_rejection_signal(&summary) => {
            image_capability_result("unsupported", false, summary, Some(status_code))
        }
        400 | 422 => image_capability_result(
            "unverified",
            false,
            format!("未能正确识别图像，原因未知（HTTP {status_code}）：{summary}"),
            Some(status_code),
        ),
        // A 402 billing failure matches the connection test's semantics,
        // but the top-up guidance is UI copy and must not be hardcoded in a
        // single language on the Rust side (it would mix scripts in en/ja):
        // only http_status and the raw provider summary are passed through,
        // and the frontend resolves the tri-lingual
        // connectionMessages.billing copy from http_status==402. The
        // summary keeps the provider's own text with no hardcoded language
        // prefix.
        402 => image_capability_result("error", false, summary, Some(status_code)),
        _ => image_capability_result("error", false, summary, Some(status_code)),
    }
}

/// Map a bounded body-read failure to a probe result without hardcoding
/// language-specific UI copy. A non-2xx status stays authoritative (401/402/400
/// classification still runs with an empty body so billing/auth/request
/// rejection is not lost); a 2xx body failure returns a stable `code` the
/// frontend resolves from the tri-lingual dictionary.
fn image_capability_body_read_error(
    status: reqwest::StatusCode,
    fail: crate::core::endpoint_discovery::BodyReadFail,
) -> ImageCapabilityTestResult {
    use crate::core::endpoint_discovery::BodyReadFail;
    if !status.is_success() {
        return classify_image_capability_http(status, "");
    }
    let (code, http_status) = match fail {
        BodyReadFail::MidStreamTimeout => ("body_read_timeout", None),
        BodyReadFail::MidStream => ("body_read_interrupted", None),
        BodyReadFail::Unusable => ("body_too_large", Some(status.as_u16())),
    };
    ImageCapabilityTestResult {
        status: "error".to_string(),
        verified: false,
        summary: String::new(),
        http_status,
        code: Some(code.to_string()),
    }
}

fn image_capability_transport_error(err: &reqwest::Error) -> ImageCapabilityTestResult {
    let (code, raw) = classify_transport_error(err);
    let summary = match code {
        "timeout" => format!("连接超时，请检查网络或服务是否启动: {raw}"),
        "tls_error" => format!("安全证书校验失败，请检查代理或网络环境: {raw}"),
        "dns_failed" => format!("无法解析服务地址，请检查网络: {raw}"),
        "connection_refused" => format!("无法连接到服务，请确认服务已启动: {raw}"),
        _ => format!("网络连接失败，请检查网络后重试: {raw}"),
    };
    image_capability_result("error", false, summary, None)
}

/// 识图探测核心(设计 §7.3):POST {base_url}/chat/completions 携带内置纯色 PNG,
/// 返回 `ImageCapabilityTestResult`(不发 Result 错误——连接失败等也收敛为结果)。
/// 入参与凭据解析和 test_model_connection 一致:表单新填 key 优先,否则读已保存凭据。
/// 复用方:设置页「测试图片能力」按钮。
pub async fn run_image_capability_probe(
    model: &str,
    base_url: &str,
    api_key: &str,
    model_id: Option<&str>,
    no_auth: bool,
) -> ImageCapabilityTestResult {
    let model = model.trim().to_string();
    if model.is_empty() {
        return image_capability_result(
            "error",
            false,
            "模型 ID 为空，请先填写模型".to_string(),
            None,
        );
    }
    // 复用 strip_chat_completions_suffix:用户 base_url 已含 /v1/chat/completions 时
    // 不再拼出重复路径(prefs/model.rs 同一口径)。strip 后的基准同时用于
    // 协议判定与 Anthropic Messages URL 拼接(原始 base_url 若保留
    // /chat/completions 后缀,anthropic_messages_url 会拼出 404 路径)。
    let base_url_stripped = crate::platform::prefs::model::strip_chat_completions_suffix(base_url);
    let url = format!("{base_url_stripped}/chat/completions");
    let parsed_url = match reqwest::Url::parse(&url) {
        Ok(url) => url,
        Err(e) => {
            return image_capability_result(
                "error",
                false,
                format!("服务地址格式不正确: {e}"),
                None,
            );
        }
    };
    // Anthropic 原生协议:URL /v1/messages + x-api-key/anthropic-version,payload
    // 用 image base64 source;OpenAI 兼容端点走 chat/completions + image_url。
    let is_anthropic = crate::core::model_endpoint::is_anthropic_api_url(&parsed_url);
    let client = match reqwest::Client::builder()
        // 60s(原 30s):探测目标是常开 thinking 的模型(image_capability_test_payload
        // 给这类模型 4096 token 推理预算)，慢端点/本地端点上一次 4096-token 补全
        // 可能超过 30s，30s 会把"能识图"误判成"无法验证"。
        .timeout(std::time::Duration::from_secs(60))
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            return image_capability_result("error", false, format!("测试初始化失败: {e}"), None);
        }
    };
    let key = match resolve_probe_key(api_key, model_id, no_auth) {
        Ok(Some(key)) => key,
        Ok(None) => String::new(),
        Err(e) => {
            return image_capability_result(
                "error",
                false,
                format!("无法读取已保存的 API Key，请重新填写: {e}"),
                None,
            );
        }
    };
    run_image_capability_probe_with_client(&client, &model, &base_url_stripped, &key, is_anthropic)
        .await
}

/// Response half of the image-capability probe, split out with an injected
/// client and protocol flag so tests can drive both the OpenAI-compatible
/// and Anthropic arms against a local mock with a short timeout.
async fn run_image_capability_probe_with_client(
    client: &reqwest::Client,
    model: &str,
    base_url_stripped: &str,
    key: &str,
    is_anthropic: bool,
) -> ImageCapabilityTestResult {
    let url = format!("{base_url_stripped}/chat/completions");
    if is_anthropic {
        let messages_url = crate::core::model_endpoint::anthropic_messages_url(base_url_stripped);
        let req = crate::core::model_endpoint::apply_anthropic_auth_headers(
            client
                .post(messages_url)
                .json(&image_capability_test_payload_anthropic(model)),
            key,
        );
        return match req.send().await {
            Ok(mut resp) => {
                let status = resp.status();
                let body = match crate::core::endpoint_discovery::read_text_body_bounded(
                    &mut resp,
                    IMAGE_CAPABILITY_BODY_CAP_BYTES,
                )
                .await
                {
                    Ok(body) => body,
                    Err(fail) => return image_capability_body_read_error(status, fail),
                };
                if status.is_success() {
                    // Anthropic 成功响应无 choices:content 是 text/image 块数组,
                    // 提取文本后走同一套回复分类;空回复 → 无法确认。
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
                        if let Some(reply) =
                            crate::core::model_endpoint::anthropic_messages_text(&value)
                        {
                            if !reply.trim().is_empty() {
                                return classify_image_reply(&reply, status.as_u16());
                            }
                        }
                    }
                    image_capability_result(
                        "unverified",
                        false,
                        "服务接受了请求但返回了空回复，未能正确识别图像，原因未知".to_string(),
                        Some(status.as_u16()),
                    )
                } else {
                    classify_image_capability_http(status, &body)
                }
            }
            Err(e) => image_capability_transport_error(&e),
        };
    }
    let mut req = client.post(url).json(&image_capability_test_payload(model));
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim());
    }
    let req = crate::core::model_endpoint::with_opencode_session_header(
        req,
        base_url_stripped,
        "image-probe",
    );
    match req.send().await {
        Ok(mut resp) => {
            let status = resp.status();
            let body = match crate::core::endpoint_discovery::read_text_body_bounded(
                &mut resp,
                IMAGE_CAPABILITY_BODY_CAP_BYTES,
            )
            .await
            {
                Ok(body) => body,
                Err(fail) => return image_capability_body_read_error(status, fail),
            };
            classify_image_capability_http(status, &body)
        }
        Err(e) => image_capability_transport_error(&e),
    }
}

/// Bound for the one-shot image-capability probe response body shared by the
/// OpenAI-compatible and Anthropic arms.
const IMAGE_CAPABILITY_BODY_CAP_BYTES: usize = 8 * 1024 * 1024;

/// 设置页「测试图片能力」按钮入口:仅由用户主动点击触发,无任何启动/定时自动测试。
#[tauri::command]
pub async fn test_image_input_capability(
    model: String,
    base_url: String,
    api_key: String,
    model_id: Option<String>,
    no_auth: Option<bool>,
) -> Result<ImageCapabilityTestResult, String> {
    Ok(run_image_capability_probe(
        &model,
        &base_url,
        &api_key,
        model_id.as_deref(),
        no_auth.unwrap_or(false),
    )
    .await)
}

/// Field-level patch for the notification switches: a partial update must not
/// reset unlisted switches to their defaults (a whole-struct replace would let
/// an "only change needs_input" write reset enabled/task_completed).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationPrefsPatch {
    pub enabled: Option<bool>,
    pub task_completed: Option<bool>,
    pub needs_input: Option<bool>,
}

/// General settings field patch. Search, pet, the model list and the active model are managed by dedicated
/// commands and stay out of this protocol, so a caller holding an old full snapshot cannot overwrite values
/// another operation just wrote.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralSettingsPatch {
    pub theme: Option<Theme>,
    pub color_scheme: Option<ColorScheme>,
    pub language: Option<Language>,
    pub memory_enabled: Option<bool>,
    pub notifications: Option<NotificationPrefsPatch>,
    pub sidebar: Option<SidebarPrefs>,
    pub chat: Option<ChatPrefs>,
    pub advanced: Option<AdvancedPrefs>,
}

/// WebUI 仅能修改远程端可见且被授权的设置字段。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebSettingsPatch {
    pub memory_enabled: Option<bool>,
    pub search: Option<SearchPrefs>,
}

/// 持久化 UserPrefs 到 `~/.pinvou3/settings.json`。
///
/// **当前 MVP 限制**：写盘后不重启 Engine。所以：
/// - GUI 视觉项（theme / color_scheme）：前端立即应用，不需要后端介入
/// - 语言切换：写盘成功，但 LLM 的 `locale_tag` 只在下次重启 app 时生效
/// - advanced 字段：同上，重启 app 后生效
///
/// Phase C 会做 in-place engine restart（处理 in-flight turn）。
#[tauri::command]
pub async fn update_settings(
    app: tauri::AppHandle,
    patch: GeneralSettingsPatch,
) -> Result<UserPrefs, String> {
    // Round-51 review: the settings transaction holds the cross-process
    // settings.json.lock across keychain I/O — join the blocking body on a
    // spawn_blocking worker like the sibling model commands.
    let prefs = join_blocking("update_settings", move || persist_general_settings(patch)).await?;
    crate::features::system_tray::refresh_language(&app, prefs.language);
    Ok(prefs)
}

fn apply_general_settings_patch(current: &mut UserPrefs, patch: GeneralSettingsPatch) {
    if let Some(theme) = patch.theme {
        current.theme = theme;
    }
    if let Some(color_scheme) = patch.color_scheme {
        current.color_scheme = color_scheme;
    }
    if let Some(language) = patch.language {
        current.language = language;
    }
    if let Some(memory_enabled) = patch.memory_enabled {
        current.memory_enabled = memory_enabled;
    }
    if let Some(notifications) = patch.notifications {
        // Field-level merge: a partial patch (e.g. only `needs_input`) must
        // not reset the untouched switches to their defaults.
        if let Some(enabled) = notifications.enabled {
            current.notifications.enabled = enabled;
        }
        if let Some(task_completed) = notifications.task_completed {
            current.notifications.task_completed = task_completed;
        }
        if let Some(needs_input) = notifications.needs_input {
            current.notifications.needs_input = needs_input;
        }
    }
    if let Some(sidebar) = patch.sidebar {
        current.sidebar = sidebar;
    }
    if let Some(chat) = patch.chat {
        current.chat = chat;
    }
    if let Some(mut advanced) = patch.advanced {
        // The model list and active model have dedicated write commands; an advanced-settings patch built from a
        // stale snapshot must not overwrite them. The legacy plaintext
        // `custom_api_key` is likewise never accepted from a patch: it would
        // reach the migration's keyring write with no capture/restore armed
        // if the commit then failed.
        advanced.saved_models = current.advanced.saved_models.clone();
        advanced.active_model_id = current.advanced.active_model_id.clone();
        advanced.custom_api_key = current.advanced.custom_api_key.clone();
        current.advanced = advanced;
    }
}

fn persist_general_settings(patch: GeneralSettingsPatch) -> Result<UserPrefs, String> {
    let store = SystemCredentialStore::new();
    // The deferred deletes are handed to the post-commit hook through a
    // RefCell because both closures need access to them while the mutate
    // closure alone cannot return them; the hook runs inside the same
    // prefs-lock critical section as the commit, so a concurrent credential
    // replacement cannot slip a fresh secret between the commit and the
    // delete (an aborted transaction never reaches the hook at all).
    let deferred_deletes = std::cell::RefCell::new(Vec::new());
    // Round-51 review: the migration inside `prepare_prefs_for_save` can
    // write keyring entries (a Replace-marked search credential), so the
    // same capture/restore contract as the search settings save arms here.
    // Honest scope: in THIS lane the arming is always empty — the LOAD-time
    // migration already consumed any Replace-marked/plaintext search
    // credential before a general patch can observe one, and
    // `apply_general_settings_patch` carries no search payload (it
    // explicitly preserves `saved_models`). The contract stays armed as
    // defense in depth: a future patch surface that ever delivers a
    // Replace payload gets the restore for free.
    let replaces = std::cell::RefCell::new(Vec::new());
    UserPrefs::update_transaction_with_recovery(
        |current| {
            apply_general_settings_patch(current, patch);
            let stored_search = current.search.clone();
            current
                .search
                .merge_stored_pointers_for_save(&stored_search);
            *replaces.borrow_mut() = capture_search_replace_restores(current, &store)?;
            let (prepared, deferred) = prepare_prefs_for_save(current.clone(), &store)?;
            *current = prepared;
            *deferred_deletes.borrow_mut() = deferred;
            Ok(())
        },
        || {
            delete_deferred_search_credentials("update_settings", &store, deferred_deletes.take());
        },
        || run_search_restore_hooks(&store, &replaces),
    )
    .map(refresh_safe_prefs)
}

/// Server-derived search credential fields: the client payload may carry
/// `credential_ref`/`credential_state`/`has_secret` (the struct is
/// Deserialize), but only the stored record and the provider's deterministic
/// reference may decide which keyring entry is read or deleted. A forged
/// reference from a web-allowed caller must never delete or point at another
/// service's secret.
fn sanitize_client_search_credentials(search: &mut SearchPrefs, stored: &SearchPrefs) {
    for (provider, credential) in search.credentials.iter_mut() {
        let old = stored.credentials.get(provider);
        let action = credential.credential_action.unwrap_or_else(|| {
            if credential.api_key.trim().is_empty() {
                CredentialEditAction::KeepExisting
            } else {
                CredentialEditAction::Replace
            }
        });
        match action {
            CredentialEditAction::KeepExisting => {
                credential.credential_ref = old.and_then(|c| c.stored_reference(*provider));
                credential.credential_state = old
                    .map(|c| c.credential_state.clone())
                    .unwrap_or(CredentialState::Missing);
                credential.has_secret = old
                    .and_then(|c| c.stored_reference(*provider))
                    .is_some_and(|_| old.is_some_and(|c| c.has_secret));
            }
            CredentialEditAction::Replace => {
                // Preserve the STORED validated pointer: merge_stored_pointers_for_save
                // already ignored any payload-supplied ref, and a legacy
                // pointer in the search service must stay the Replace,
                // capture and rollback target.
                credential.credential_ref = old.and_then(|c| c.stored_reference(*provider));
                credential.credential_state = CredentialState::Missing;
                credential.has_secret = false;
            }
            CredentialEditAction::Delete => {
                credential.credential_ref =
                    old.and_then(|c| c.stored_reference(*provider)).or_else(|| {
                        provider
                            .supports_api_key()
                            .then(|| provider.credential_reference())
                    });
                credential.credential_state = CredentialState::Missing;
                credential.has_secret = false;
            }
        }
    }
}

fn persist_search_settings(search: SearchPrefs) -> Result<UserPrefs, String> {
    persist_search_settings_inner(search, &SystemCredentialStore::new())
}

/// The commit-failure restores for the search credentials a save REPLACES
/// (round-51 review): one capture per Replace-with-key credential, taken
/// INSIDE the transaction immediately before the migration's keyring
/// writes. The AUTHORITATIVE read fails closed — a read error refuses the
/// save before any keyring effect, exactly like the model Replace arm —
/// and on an unreachable OS keyring the save refuses whenever prior state
/// is visible: an existing (fallback-answered) VALUE or an existing stored
/// REFERENCE (round-16 review P2-2, the same rule the CLI `settings search
/// set` lane applies). A genuinely fresh slot — no stored pointer AND an
/// empty fallback — still bootstraps through the outage.
/// The derivation must MATCH the migration's Replace arm — both go through
/// `SearchCredential::replace_reference` — or the restore would target a
/// different slot than the write.
fn capture_search_replace_restores(
    prefs: &UserPrefs,
    store: &dyn CredentialStore,
) -> Result<Vec<CredentialRestore>, String> {
    let mut restores = Vec::new();
    for (provider, credential) in &prefs.search.credentials {
        let action = credential.credential_action.unwrap_or_else(|| {
            if credential.api_key.trim().is_empty() {
                CredentialEditAction::KeepExisting
            } else {
                CredentialEditAction::Replace
            }
        });
        if action != CredentialEditAction::Replace || credential.api_key.trim().is_empty() {
            continue;
        }
        let reference = credential.replace_reference(*provider);
        let key = credential.api_key.trim().to_string();
        let has_stored_pointer = credential.stored_reference(*provider).is_some();
        let previous = match capture_previous_credential(store, &reference) {
            PreviousCredential::Present(value) => {
                // Existing-VALUE leg (round-16 review P2-2): the stored
                // pointer is not the only evidence of prior state at this
                // slot. After a clear commits but its keyring cleanup fails,
                // the pointer is gone while the OS store still holds the old
                // secret; during an outage the authoritative read answers
                // the FILE FALLBACK, so a read that returns a value proves
                // the slot is occupied. Overwriting it would land only in
                // the fallback and the healed OS store's old value would
                // silently take precedence again — the save must refuse
                // during an outage regardless of the stored pointer, the
                // same "existing value OR existing reference" rule the CLI
                // `settings search set` lane applies.
                if store.os_keyring_unreachable(&reference) {
                    return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                }
                Some(value)
            }
            PreviousCredential::Absent => None,
            PreviousCredential::Unreachable => {
                // Verified-absence refusal, gated like the CLI
                // `settings search set` lane: under an active file fallback
                // an ambiguous keyring miss reads as "absent", so overwriting
                // a STORED pointer's secret without verification could
                // strand it under the slot the record still names while the
                // healed keyring later shadows the just-saved key. A FIRST
                // key names no stored pointer — there is nothing to verify,
                // the Absent-shape restore below deletes only what this save
                // writes (the write lands in the fallback, so the rollback
                // cannot reach the unreachable OS keyring either), and
                // refusing it would make a fresh search key impossible to
                // bootstrap during a keyring outage the CLI rides through.
                // Gate on the VALIDATED pointer (same search service as the
                // provider): a foreign-service ref falls back to the fresh
                // canonical slot above and has nothing stored to verify.
                if has_stored_pointer {
                    return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                }
                None
            }
            PreviousCredential::ReadFailed(message) => {
                return Err(format!(
                    "the previous credential could not be read from the keyring ({}); \
                     refusing to save — the existing configuration is left unchanged",
                    message
                ));
            }
        };
        restores.push(CredentialRestore::for_write(reference, previous, key));
    }
    Ok(restores)
}

/// The commit-failure hook shared by the persist lanes that run the
/// plaintext migration (round-51 review): undoes every captured keyring
/// write through the shared peer-guarded restore, with each failure
/// surfaced — never swallowed — in the returned message.
pub(super) fn run_search_restore_hooks(
    store: &dyn CredentialStore,
    restores: &std::cell::RefCell<Vec<CredentialRestore>>,
) -> Result<(), String> {
    let mut failures = Vec::new();
    for restore in restores.borrow_mut().drain(..) {
        let account = match &restore {
            CredentialRestore::Previous { reference, .. }
            | CredentialRestore::Absent { reference, .. } => reference.account.clone(),
        };
        if let Err(failure) = restore_credential_after_failed_commit(store, &restore) {
            let (stage, message) = match failure {
                CredentialRestoreFailure::PeerCheck(message) => ("peer check failed", message),
                CredentialRestoreFailure::Restore(message) => ("restore failed", message),
                CredentialRestoreFailure::Delete(message) => ("delete failed", message),
            };
            failures.push(format!("search credential {account} {stage}: {message}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Testable core of [`persist_search_settings`]: the credential store is
/// injected so tests can pin the deferred-delete ordering, mirroring
/// [`save_model_inner`] / [`delete_model_inner`].
pub(super) fn persist_search_settings_inner(
    search: SearchPrefs,
    store: &dyn CredentialStore,
) -> Result<UserPrefs, String> {
    // Same ordering contract as `save_model`/`delete_model`: the keyring
    // deletes deferred by the migration run in the post-commit hook, still
    // inside the prefs-lock critical section — after the prefs save has
    // committed (an aborted transaction leaves them unrun) and serialized
    // against a concurrent replacement of the same credential, whose keyring
    // write also runs under the prefs lock. A failed post-commit delete is
    // downgraded to a warning.
    let deferred_deletes = std::cell::RefCell::new(Vec::new());
    // Round-51 review: the migration's search Replace arm writes the
    // keyring INSIDE this transaction, so a failed prefs commit left the
    // new key in place over the old one with the committed settings never
    // naming it. The capture runs in-transaction before the migration and
    // the shared peer-guarded restore undoes the write when the commit
    // fails — the same contract the model save runs.
    let replaces = std::cell::RefCell::new(Vec::new());
    UserPrefs::update_transaction_with_recovery(
        |prefs| {
            let stored_search = prefs.search.clone();
            let mut incoming = search;
            incoming.promote_legacy_top_level_api_key();
            incoming.merge_stored_pointers_for_save(&stored_search);
            sanitize_client_search_credentials(&mut incoming, &stored_search);
            prefs.search = incoming;
            *replaces.borrow_mut() = capture_search_replace_restores(prefs, store)?;
            let (prepared, deferred) = prepare_prefs_for_save(prefs.clone(), store)?;
            *prefs = prepared;
            *deferred_deletes.borrow_mut() = deferred;
            Ok(())
        },
        || {
            delete_deferred_search_credentials(
                "save_search_settings",
                store,
                deferred_deletes.take(),
            );
        },
        || run_search_restore_hooks(store, &replaces),
    )
    .map(refresh_safe_prefs)
    .map_err(|e| sanitize_command_error("save search settings", e))
}

pub(crate) fn persist_web_settings(patch: WebSettingsPatch) -> Result<UserPrefs, String> {
    persist_web_settings_inner(patch, &SystemCredentialStore::new())
}

/// Testable core of [`persist_web_settings`]: the credential store is
/// injected so tests can pin the deferred-delete ordering, mirroring
/// [`persist_search_settings_inner`].
pub(super) fn persist_web_settings_inner(
    patch: WebSettingsPatch,
    store: &dyn CredentialStore,
) -> Result<UserPrefs, String> {
    // Same ordering contract as `save_model`/`delete_model`: the keyring
    // deletes deferred by the migration run in the post-commit hook, still
    // inside the prefs-lock critical section — after the prefs save has
    // committed (an aborted transaction leaves them unrun) and serialized
    // against a concurrent replacement of the same credential, whose keyring
    // write also runs under the prefs lock. A failed post-commit delete is
    // downgraded to a warning.
    let deferred_deletes = std::cell::RefCell::new(Vec::new());
    // Round-51 review: a Replace-marked search credential in the patch
    // writes the keyring inside this transaction — the same capture/restore
    // contract as the search settings save applies.
    let replaces = std::cell::RefCell::new(Vec::new());
    UserPrefs::update_transaction_with_recovery(
        |prefs| {
            if let Some(memory_enabled) = patch.memory_enabled {
                prefs.memory_enabled = memory_enabled;
            }
            let stored_search = prefs.search.clone();
            if let Some(mut search) = patch.search {
                search.promote_legacy_top_level_api_key();
                search.merge_stored_pointers_for_save(&stored_search);
                sanitize_client_search_credentials(&mut search, &stored_search);
                prefs.search = search;
            }
            prefs.search.merge_stored_pointers_for_save(&stored_search);
            *replaces.borrow_mut() = capture_search_replace_restores(prefs, store)?;
            let (prepared, deferred) = prepare_prefs_for_save(prefs.clone(), store)?;
            *prefs = prepared;
            *deferred_deletes.borrow_mut() = deferred;
            Ok(())
        },
        || {
            delete_deferred_search_credentials("save_web_settings", store, deferred_deletes.take());
        },
        || run_search_restore_hooks(store, &replaces),
    )
    .map(refresh_safe_prefs)
    .map_err(|e| sanitize_command_error("save web settings", e))
}

/// 仅更新搜索配置。模型等其他偏好始终以磁盘最新值为准，避免前端旧快照整份回写。
#[tauri::command]
pub async fn update_search_settings(search: SearchPrefs) -> Result<UserPrefs, String> {
    // Round-51 review: same cross-process settings-lock rationale as
    // [`save_model`] — join the blocking transaction on a worker.
    join_blocking("update_search_settings", move || {
        persist_search_settings(search)
    })
    .await
}

/// Post-save restart finalization — call only after the save has committed: a failed persist must
/// never restart. Restart bypasses RunEvent::Exit, so close the browser host and reap child
/// processes before exiting; `saved_label` only keeps each command's own log wording.
async fn restart_after_save(app: tauri::AppHandle, saved_label: &str) -> Result<(), String> {
    eprintln!("[pinvou3-app] {saved_label} saved, restarting app...");
    crate::prepare_app_restart(&app).await;
    app.restart();
}

/// 仅保存搜索配置后重启，避免搜索设置覆盖同时发生变化的模型列表。
#[tauri::command]
pub async fn save_search_settings_and_restart(
    search: SearchPrefs,
    app: tauri::AppHandle,
) -> Result<(), String> {
    // The settings transaction holds the cross-process settings.json.lock
    // across keychain I/O — join it on a spawn_blocking worker like the
    // sibling commands ([`update_search_settings`]); the restart below only
    // runs once the persist has succeeded.
    join_blocking("save_search_settings", move || {
        persist_search_settings(search)
    })
    .await?;
    restart_after_save(app, "search settings").await
}
// 凭据状态迁移(`mark_*` / `clear_plaintext_key`)自 prefs 的密封 trait 提供。
use crate::platform::prefs::CredentialStateOps;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::tests::ENV_LOCK;
    // SearchProvider 已从 commands prelude 收窄（lib 侧仅测试仍引用）。
    use crate::platform::prefs::{SearchCredential, SearchProvider};

    /// The refusal token is the frontend's only handle on the classification
    /// (src/shared/i18n/{zh,en,ja}.js key on these exact spellings), so pin
    /// every wire code and the token shape itself.
    #[test]
    fn refusal_token_carries_the_stable_code() {
        assert_eq!(
            with_refusal_tag("plain failure".to_string(), None),
            "plain failure"
        );
        for (code, wire) in [
            (
                SettingsRefusal::SettingsReadDegraded,
                "settings_read_degraded",
            ),
            (
                SettingsRefusal::SettingsReadQuarantined,
                "settings_read_quarantined",
            ),
            (
                SettingsRefusal::SettingsReadSourceReplaced,
                "settings_read_source_replaced",
            ),
            (
                SettingsRefusal::SettingsReadSourceChanged,
                "settings_read_source_changed",
            ),
            (
                SettingsRefusal::DuplicateModelIdentity,
                "duplicate_identity",
            ),
            (
                SettingsRefusal::CredentialReadFailed,
                "credential_read_failed",
            ),
            (SettingsRefusal::KeyringUnreachable, "keyring_unreachable"),
            (
                SettingsRefusal::CredentialStoreUnavailable,
                "credential_store_unavailable",
            ),
            (
                SettingsRefusal::CredentialWriteFailed,
                "credential_write_failed",
            ),
            (
                SettingsRefusal::SettingsWriteFailed,
                "settings_write_failed",
            ),
            (
                SettingsRefusal::SettingsRecoveryRequired,
                "settings_recovery_required",
            ),
            (
                SettingsRefusal::CredentialRecoveryFailed,
                "credential_recovery_failed",
            ),
            (
                SettingsRefusal::RecordRemovedDuringEdit,
                "record_removed_during_edit",
            ),
            (
                SettingsRefusal::ConvertedStockIdentityOccupied,
                "converted_stock_identity_occupied",
            ),
            (
                SettingsRefusal::DestinationIdentityOccupied,
                "destination_identity_occupied",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(
                with_refusal_tag("message".to_string(), Some(code)),
                format!("[refusal:{wire}] message")
            );
            // The token must survive credential redaction: redact_secret
            // blank-caps long tokens containing a digit, so a future
            // digit-bearing wire code would render as
            // `[refusal:[REDACTED]]` and silently lose localization. The
            // spellings contract is therefore digit-free — keep it so.
            let sanitized = sanitize_command_error(
                "save_model",
                with_refusal_tag("message".to_string(), Some(code)),
            );
            assert_eq!(
                sanitized,
                format!("save_model: [refusal:{wire}] message"),
                "the single-wrap command shape (one save_model prefix, one refusal token, the verbatim message after it) must hold for every wire code: {sanitized}"
            );
        }
    }

    #[test]
    fn model_connection_http_result_maps_actionable_categories() {
        // 402 -> billing: the arrearage category's code must match the
        // frontend connectionMessages.billing key exactly — a spelling
        // drift would silently degrade to the unknown copy; the other
        // actionable categories are pinned the same way.
        let billing = model_connection_http_result(reqwest::StatusCode::PAYMENT_REQUIRED);
        assert!(!billing.ok);
        assert_eq!(billing.code, "billing");
        assert_eq!(billing.http_status, Some(402));
        assert_eq!(
            model_connection_http_result(reqwest::StatusCode::UNAUTHORIZED).code,
            "auth_invalid"
        );
        assert_eq!(
            model_connection_http_result(reqwest::StatusCode::FORBIDDEN).code,
            "auth_forbidden"
        );
        assert_eq!(
            model_connection_http_result(reqwest::StatusCode::TOO_MANY_REQUESTS).code,
            "rate_limited"
        );
        assert_eq!(
            model_connection_http_result(reqwest::StatusCode::BAD_GATEWAY).code,
            "server_unavailable"
        );
    }

    #[test]
    fn transport_error_scrubs_url_userinfo_before_the_report() {
        // End-to-end contract pin for `http://user:pass@host` transport
        // failures: the detail must carry neither the URL username nor the
        // password. `classify_transport_error` applies the CLI's two-pass
        // `redact_error_text` composition explicitly, so the guarantee does
        // not depend on reqwest's own Display redaction staying complete
        // (reqwest 0.12+ redacts its top-level Display, but the scrub is the
        // defense-in-depth both lanes share). Port 1 is refused locally, so
        // the test stays hermetic; the timeout bounds any platform whose
        // refusal is slower.
        let error = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("client")
            .get("http://user:pass@127.0.0.1:1/v1")
            .send()
            .expect_err("connecting to port 1 must fail");
        let (class, detail) = classify_transport_error(&error);
        let _ = class; // class is platform-dependent (refused vs timeout); only the scrub is pinned here
        assert!(
            !detail.contains("user"),
            "the transport detail must not carry the URL username: {detail}"
        );
        assert!(
            !detail.contains("pass"),
            "the transport detail must not carry the URL password: {detail}"
        );
    }

    #[test]
    fn image_capability_http_result_402_keeps_status_and_raw_summary() {
        // The image capability probe's 402 matches the connection test's
        // semantics, but top-up guidance is UI copy: the Rust side never
        // hardcodes a single-language summary and only passes http_status
        // (the frontend resolves the tri-lingual connectionMessages.billing
        // copy from it) plus the raw provider summary (for the detail
        // view). The status must still land on "error" (strictly distinct
        // from "unsupported").
        let billing = classify_image_capability_http(
            reqwest::StatusCode::PAYMENT_REQUIRED,
            r#"{"error":{"message":"Insufficient Balance","type":"insufficient_balance"}}"#,
        );
        assert_eq!(billing.status, "error");
        assert!(!billing.verified);
        assert_eq!(billing.http_status, Some(402));
        assert!(billing.summary.contains("Insufficient Balance"));
        assert!(!billing.summary.contains("账户余额不足"));
    }

    #[test]
    fn image_probe_base_url_feeds_anthropic_messages_url_without_suffix() {
        // 含 /chat/completions 后缀的 Anthropic base_url:协议判定与 Messages
        // URL 拼接都必须基于 strip 后的基准,否则拼出 404 路径误判 error。
        let stripped = crate::platform::prefs::model::strip_chat_completions_suffix(
            "https://api.anthropic.com/v1/chat/completions",
        );
        assert_eq!(stripped, "https://api.anthropic.com/v1");
        assert_eq!(
            crate::core::model_endpoint::anthropic_messages_url(&stripped),
            "https://api.anthropic.com/v1/messages"
        );
        // 官方 preset 形态(无后缀)不受影响。
        let plain = crate::platform::prefs::model::strip_chat_completions_suffix(
            "https://api.anthropic.com/v1",
        );
        assert_eq!(
            crate::core::model_endpoint::anthropic_messages_url(&plain),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn image_capability_body_cap_is_pinned() {
        assert_eq!(IMAGE_CAPABILITY_BODY_CAP_BYTES, 8 * 1024 * 1024);
    }

    #[test]
    fn image_capability_body_read_error_preserves_kind_and_status() {
        use crate::core::endpoint_discovery::BodyReadFail;

        let timeout = image_capability_body_read_error(
            reqwest::StatusCode::OK,
            BodyReadFail::MidStreamTimeout,
        );
        assert_eq!(timeout.status, "error");
        assert_eq!(timeout.code.as_deref(), Some("body_read_timeout"));
        assert_eq!(timeout.http_status, None);
        assert!(
            timeout.summary.is_empty(),
            "body-read failures must not hardcode single-language UI copy in Rust"
        );

        let interrupted =
            image_capability_body_read_error(reqwest::StatusCode::OK, BodyReadFail::MidStream);
        assert_eq!(interrupted.status, "error");
        assert_eq!(interrupted.code.as_deref(), Some("body_read_interrupted"));
        assert_eq!(interrupted.http_status, None);

        let too_large =
            image_capability_body_read_error(reqwest::StatusCode::OK, BodyReadFail::Unusable);
        assert_eq!(too_large.status, "error");
        assert_eq!(too_large.code.as_deref(), Some("body_too_large"));
        assert_eq!(too_large.http_status, Some(200));

        // Non-2xx status stays authoritative even when the body cannot be read:
        // 402 keeps the billing signal the frontend localizes, 401 stays an
        // error, and 400 still reaches the request-rejection classification.
        let billing = image_capability_body_read_error(
            reqwest::StatusCode::PAYMENT_REQUIRED,
            BodyReadFail::MidStream,
        );
        assert_eq!(billing.status, "error");
        assert_eq!(billing.http_status, Some(402));
        assert!(billing.code.is_none());

        let unauthorized = image_capability_body_read_error(
            reqwest::StatusCode::UNAUTHORIZED,
            BodyReadFail::MidStreamTimeout,
        );
        assert_eq!(unauthorized.status, "error");
        assert_eq!(unauthorized.http_status, Some(401));

        let bad_request = image_capability_body_read_error(
            reqwest::StatusCode::BAD_REQUEST,
            BodyReadFail::Unusable,
        );
        assert_eq!(bad_request.status, "unverified");
        assert_eq!(bad_request.http_status, Some(400));
    }

    async fn run_image_probe_arm(
        base_url_stripped: &str,
        is_anthropic: bool,
        timeout: std::time::Duration,
    ) -> ImageCapabilityTestResult {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("probe test client");
        run_image_capability_probe_with_client(
            &client,
            "test-model",
            base_url_stripped,
            "test-key",
            is_anthropic,
        )
        .await
    }

    async fn spawn_stall_http(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stall server");
        let addr = listener.local_addr().expect("stall server addr");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(&response).await;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn image_probe_arms_read_bounded_body_success() {
        use crate::core::model_endpoint::models_mock;

        let openai = models_mock::spawn(&[(
            "/chat/completions",
            200,
            r#"{"choices":[{"message":{"content":"red"}}]}"#.into(),
        )]);
        let result =
            run_image_probe_arm(&openai.base_url, false, std::time::Duration::from_secs(2)).await;
        assert_eq!(result.status, "supported");
        assert!(result.verified);

        let anthropic = models_mock::spawn(&[(
            "/v1/messages",
            200,
            r#"{"content":[{"type":"text","text":"red"}]}"#.into(),
        )]);
        let anthropic_base = format!("{}/v1", anthropic.base_url);
        let result =
            run_image_probe_arm(&anthropic_base, true, std::time::Duration::from_secs(2)).await;
        assert_eq!(result.status, "supported");
        assert!(result.verified);
    }

    #[tokio::test]
    async fn image_probe_arms_accept_exact_cap_body() {
        use crate::core::model_endpoint::models_mock;

        let openai_body = r#"{"choices":[{"message":{"content":"red"}}]}"#;
        let openai_body = format!(
            "{openai_body}{}",
            " ".repeat(IMAGE_CAPABILITY_BODY_CAP_BYTES - openai_body.len())
        );
        assert_eq!(openai_body.len(), IMAGE_CAPABILITY_BODY_CAP_BYTES);
        let openai = models_mock::spawn(&[("/chat/completions", 200, openai_body)]);
        let result =
            run_image_probe_arm(&openai.base_url, false, std::time::Duration::from_secs(5)).await;
        assert_eq!(result.status, "supported");
        assert!(result.verified);

        let anthropic_body = r#"{"content":[{"type":"text","text":"red"}]}"#;
        let anthropic_body = format!(
            "{anthropic_body}{}",
            " ".repeat(IMAGE_CAPABILITY_BODY_CAP_BYTES - anthropic_body.len())
        );
        assert_eq!(anthropic_body.len(), IMAGE_CAPABILITY_BODY_CAP_BYTES);
        let anthropic = models_mock::spawn(&[("/v1/messages", 200, anthropic_body)]);
        let anthropic_base = format!("{}/v1", anthropic.base_url);
        let result =
            run_image_probe_arm(&anthropic_base, true, std::time::Duration::from_secs(5)).await;
        assert_eq!(result.status, "supported");
        assert!(result.verified);
    }

    #[tokio::test]
    async fn image_probe_arms_reject_oversized_content_length() {
        use crate::core::model_endpoint::models_mock;

        let oversized = IMAGE_CAPABILITY_BODY_CAP_BYTES + 1;
        let openai = models_mock::spawn_truncated("/chat/completions", 200, "", oversized);
        let result =
            run_image_probe_arm(&openai.base_url, false, std::time::Duration::from_secs(2)).await;
        assert_eq!(result.status, "error");
        assert_eq!(result.code.as_deref(), Some("body_too_large"));
        assert_eq!(result.http_status, Some(200));

        let anthropic = models_mock::spawn_truncated("/v1/messages", 200, "", oversized);
        let anthropic_base = format!("{}/v1", anthropic.base_url);
        let result =
            run_image_probe_arm(&anthropic_base, true, std::time::Duration::from_secs(2)).await;
        assert_eq!(result.status, "error");
        assert_eq!(result.code.as_deref(), Some("body_too_large"));
        assert_eq!(result.http_status, Some(200));
    }

    #[tokio::test]
    async fn image_probe_arms_classify_mid_stream_error_and_timeout() {
        use crate::core::model_endpoint::models_mock;

        for (base_path, is_anthropic) in [("", false), ("/v1", true)] {
            let route = if is_anthropic {
                "/v1/messages"
            } else {
                "/chat/completions"
            };
            let truncated = models_mock::spawn_truncated(route, 200, "{\"choices\":", 512);
            let base = format!("{}{}", truncated.base_url, base_path);
            let result =
                run_image_probe_arm(&base, is_anthropic, std::time::Duration::from_secs(2)).await;
            assert_eq!(result.status, "error", "arm anthropic={is_anthropic}");
            assert_eq!(
                result.code.as_deref(),
                Some("body_read_interrupted"),
                "arm anthropic={is_anthropic}"
            );
            assert_eq!(
                result.http_status, None,
                "mid-stream failure is a transport failure, not a 200 result"
            );

            let stalled = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 512\r\nconnection: close\r\n\r\n{\"choices\":".to_vec();
            let stall_base = spawn_stall_http(stalled).await;
            let base = format!("{stall_base}{base_path}");
            let result =
                run_image_probe_arm(&base, is_anthropic, std::time::Duration::from_millis(300))
                    .await;
            assert_eq!(result.status, "error", "arm anthropic={is_anthropic}");
            assert_eq!(
                result.code.as_deref(),
                Some("body_read_timeout"),
                "arm anthropic={is_anthropic}"
            );
            assert_eq!(result.http_status, None);
        }
    }

    #[tokio::test]
    async fn image_probe_non_2xx_body_read_failure_keeps_status_classification() {
        use crate::core::model_endpoint::models_mock;

        let mock = models_mock::spawn_truncated("/chat/completions", 402, "{\"error\":", 512);
        let result =
            run_image_probe_arm(&mock.base_url, false, std::time::Duration::from_secs(2)).await;
        assert_eq!(result.status, "error");
        assert_eq!(result.http_status, Some(402));
        assert!(
            result.code.is_none(),
            "402 billing stays on the status path"
        );
    }

    #[test]
    fn image_capability_payload_omits_temperature_and_embeds_data_url() {
        let payload = image_capability_test_payload("kimi-for-coding");
        assert_eq!(
            payload.get("model").and_then(|m| m.as_str()),
            Some("kimi-for-coding")
        );
        // kimi-for-coding 等模型只接受默认 temperature,显式传会 400。
        assert!(payload.get("temperature").is_none());
        // kimi-for-coding 是 always-thinking 模型:官方接入要求 thinking 开启,
        // 探测请求必须带,否则 Moonshot 网关拒绝请求误判为「不支持图片」(2026-08 实测);
        // 且 max_tokens 需足够 thinking 输出(64 会被 reasoning 吃掉或 400)。
        assert_eq!(
            payload["thinking"]["type"].as_str(),
            Some("enabled"),
            "kimi-for-coding 探测请求必须带 thinking: {{type: enabled}}"
        );
        assert_eq!(
            payload.get("max_tokens").and_then(|v| v.as_u64()),
            Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING as u64)
        );
        let content = payload["messages"][0]["content"]
            .as_array()
            .expect("content must be multimodal parts");
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"].as_str(), Some("text"));
        assert_eq!(
            content[0]["text"].as_str(),
            Some(IMAGE_CAPABILITY_TEST_PROMPT)
        );
        assert_eq!(content[1]["type"].as_str(), Some("image_url"));
        let url = content[1]["image_url"]["url"]
            .as_str()
            .expect("image part must carry a data url");
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.len() > "data:image/png;base64,".len() + 100);
    }

    #[test]
    fn image_capability_payload_thinking_only_for_always_thinking_models() {
        // 非 Moonshot always-thinking 模型:不注入 thinking,max_tokens 保持 64。
        let payload = image_capability_test_payload("gpt-4o");
        assert!(
            payload.get("thinking").is_none(),
            "gpt-4o 探测请求不应携带 thinking"
        );
        assert_eq!(
            payload.get("max_tokens").and_then(|v| v.as_u64()),
            Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS as u64),
            "普通模型 max_tokens 保持 64"
        );
        // always-thinking 模型:注入 thinking 且 max_tokens 提到
        // IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING(64 会被 reasoning 吃掉或触发网关下限 400)。
        let payload = image_capability_test_payload("kimi-k3");
        assert_eq!(
            payload["thinking"]["type"].as_str(),
            Some("enabled"),
            "kimi-k3 同属 always-thinking,需注入 thinking"
        );
        assert_eq!(
            payload.get("max_tokens").and_then(|v| v.as_u64()),
            Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING as u64),
            "thinking 模型 max_tokens 需足够 reasoning 输出"
        );
        let payload = image_capability_test_payload("kimi-k2.7-code");
        assert_eq!(
            payload["thinking"]["type"].as_str(),
            Some("enabled"),
            "kimi-k2.7-code 同属 always-thinking,需注入 thinking"
        );
        assert_eq!(
            payload.get("max_tokens").and_then(|v| v.as_u64()),
            Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING as u64)
        );
        // K3.1 spellings (2026-11-04 round-5 review regression): the probe
        // budget must ride the reasoning-tier cap while the legacy thinking
        // parameter stays omitted. The payload used to choose max_tokens
        // with the thinking predicate, so removing K3.1 from that list
        // silently dropped the K3.1 probe budget to 64 — reasoning ate the
        // whole completion budget before the one-word color answer, and the
        // extractor (final content only) misreported a vision-capable model
        // as unverified.
        for name in [
            "kimi-k3.1-pro",
            "kimi-k3.1-pro-highspeed",
            "k3.1-pro",
            "k3.1-pro-highspeed",
            // Reachable [1m] composites (2026-11-05 review): the budget
            // predicate includes them and the thinking-omission contract is
            // the same shape. Round-8 review: all 8 spellings are pinned at
            // the payload level (the two highspeed `[1m]` composites were
            // previously predicate-level only).
            "k3.1-pro[1m]",
            "kimi-k3.1-pro[1m]",
            "k3.1-pro-highspeed[1m]",
            "kimi-k3.1-pro-highspeed[1m]",
        ] {
            let payload = image_capability_test_payload(name);
            assert!(
                payload.get("thinking").is_none(),
                "{name} walks the K3-series omission contract; thinking must stay omitted"
            );
            assert_eq!(
                payload.get("max_tokens").and_then(|v| v.as_u64()),
                Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING as u64),
                "{name} is always-reasoning; the probe budget must stay at the reasoning tier"
            );
        }
        // Round-8 review: xAI's documented always-reasoning rows ride the
        // same reasoning-tier probe budget (no thinking injection — the
        // xAI contract is the top-level reasoning.effort, which the probe
        // omits like the send path). Round-9 review: grok-4.5/4.6 join the
        // budget list (their detail pages document the effort ladder with a
        // high default and the guide's "cannot be disabled" covers them).
        for name in [
            "grok-4.7",
            "grok-4.6",
            "grok-4.5",
            "grok-4.20-0309-reasoning",
            "grok-4.20-multi-agent-0309",
        ] {
            let payload = image_capability_test_payload(name);
            assert!(
                payload.get("thinking").is_none(),
                "{name} must not carry a legacy thinking field"
            );
            assert_eq!(
                payload.get("max_tokens").and_then(|v| v.as_u64()),
                Some(IMAGE_CAPABILITY_TEST_MAX_TOKENS_THINKING as u64),
                "{name} is documented always-reasoning; the probe budget must stay at the reasoning tier"
            );
        }
    }

    /// 锚定内置测试图是合法 PNG:块 CRC 与 zlib 数据全部有效、64×64 RGB 纯红。
    /// 损坏的测试图会被 provider 以"failed to decode image"400 拒绝,
    /// 把"测试图坏了"误报成"模型不支持图片"。
    #[test]
    fn image_capability_test_png_is_valid_png() {
        use base64::Engine;

        let png = base64::engine::general_purpose::STANDARD
            .decode(IMAGE_CAPABILITY_TEST_PNG_BASE64)
            .expect("base64 must decode");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");

        let mut idat = Vec::new();
        let mut pos = 8;
        let mut seen_ihdr = false;
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc_stored =
                u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            let mut crc = flate2::Crc::new();
            crc.update(&png[pos + 4..pos + 8 + len]);
            assert_eq!(
                crc_stored,
                crc.sum(),
                "CRC mismatch in chunk {}",
                String::from_utf8_lossy(kind)
            );
            match kind {
                b"IHDR" => {
                    seen_ihdr = true;
                    assert_eq!(&data[..4], &64u32.to_be_bytes(), "width");
                    assert_eq!(&data[4..8], &64u32.to_be_bytes(), "height");
                    assert_eq!(data[8], 8, "bit depth");
                    assert_eq!(data[9], 2, "color type RGB");
                }
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => break,
                other => panic!("unexpected chunk {}", String::from_utf8_lossy(other)),
            }
            pos += 12 + len;
        }
        assert!(seen_ihdr && !idat.is_empty());

        use std::io::Read as _;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .expect("IDAT must inflate");
        let stride = 64 * 3 + 1;
        assert_eq!(raw.len(), stride * 64, "inflated size");
        for row in raw.chunks(stride) {
            assert_eq!(row[0], 0, "filter byte");
            assert!(
                row[1..].chunks_exact(3).all(|p| p == [255, 0, 0]),
                "solid red"
            );
        }
    }

    #[test]
    fn image_capability_supported_verified_when_reply_mentions_color() {
        let body = r#"{"choices":[{"message":{"content":"红色"}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "supported");
        assert!(result.verified);
        assert_eq!(result.summary, "红色");
        assert_eq!(result.http_status, Some(200));

        let body = r#"{"choices":[{"message":{"content":"The dominant color is red."}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "supported");
        assert!(result.verified);
    }

    #[test]
    fn image_capability_unverified_when_reply_omits_color() {
        // API 接受图片但回复没识别出测试色(纯红):统一归"未能正确识别图像,
        // 原因未知"——描述图片内容、给错颜色、模板话术都不冒充结论。
        let body = r#"{"choices":[{"message":{"content":"I see a small square picture."}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unverified");
        assert!(!result.verified);
        assert!(result.summary.contains("未能正确识别图像"));
        assert!(result.summary.contains("square"));

        let body = r#"{"choices":[{"message":{"content":"图片是蓝色的"}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unverified");

        // 纯文本模板回复同样"原因未知",不宣称支持也不宣称不支持。
        let body = r#"{"choices":[{"message":{"content":"你好，我是AI助手，有什么可以帮你？"}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unverified");
        assert!(result.summary.contains("未能正确识别图像"));
    }

    #[test]
    fn image_capability_red_substring_does_not_false_positive() {
        // 词边界:幻觉回复里含 red 子串的常见词(blurred/tired/scared/covered…)
        // 不得误判 supported——误判会持久化 Enabled,之后图片持续路由到非视觉模型。
        for reply in [
            "The image appears blurred and I cannot make out details",
            "I feel tired of guessing, the picture is unclear",
            "The content is covered by something",
            "A hundred squares, maybe",
        ] {
            let body = format!(r#"{{"choices":[{{"message":{{"content":"{reply}"}}}}]}}"#);
            let result = classify_image_capability_http(reqwest::StatusCode::OK, &body);
            assert_ne!(
                result.status, "supported",
                "含 red 子串不应误判支持: {reply}"
            );
        }
        // 词边界命中仍判支持:独立词 red / 红 / 红色,含标点结尾。
        for reply in ["It is red.", "红色", "纯红色图片", "The answer is RED"] {
            let body = format!(r#"{{"choices":[{{"message":{{"content":"{reply}"}}}}]}}"#);
            let result = classify_image_capability_http(reqwest::StatusCode::OK, &body);
            assert_eq!(result.status, "supported", "独立颜色词应判支持: {reply}");
        }
    }

    #[test]
    fn image_capability_explicit_cannot_see_is_unsupported() {
        // 模型明确说看不到图片:自己承认不能看图,是"不支持图像识别"
        // 的直接证据。
        let body = r#"{"choices":[{"message":{"content":"我看不到任何图片，请直接告诉我问题"}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unsupported");
        assert!(!result.verified);
        assert!(result.summary.contains("不支持图像识别"));
        assert!(result.summary.contains("看不到图片"));

        // 英文表述同样命中。
        let body =
            r#"{"choices":[{"message":{"content":"I cannot see any image in the message"}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unsupported");
    }

    #[test]
    fn image_capability_empty_reply_is_unverified() {
        let body = r#"{"choices":[{"message":{"content":"  "}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "unverified");
        assert!(!result.verified);
        assert!(result.summary.contains("空回复"));
    }

    #[test]
    fn image_capability_400_422_unverified_when_not_image_rejection() {
        // 400/422 未点名图片的拒绝(模型名不存在、参数错误、网关格式):
        // 统一"未能正确识别图像,原因未知",不归"不支持图像识别"。
        let result = classify_image_capability_http(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"The model `gpt-image-1` does not exist"}}"#,
        );
        assert_eq!(result.status, "unverified");
        assert!(result.summary.contains("未能正确识别图像"));
        assert!(result.summary.contains("does not exist"));

        let result = classify_image_capability_http(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"max_tokens 65536 exceeds the maximum"}}"#,
        );
        assert_eq!(result.status, "unverified");

        // 泛拒绝(无可见配置问题)同样"原因未知"。
        let result = classify_image_capability_http(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"Request rejected by gateway"}}"#,
        );
        assert_eq!(result.status, "unverified");
        assert!(result.summary.contains("Request rejected by gateway"));

        // 422 提及 image 但无否定语境(invalid image payload):同上。
        let result = classify_image_capability_http(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid image payload",
        );
        assert_eq!(result.status, "unverified");
        assert!(result.summary.contains("invalid image payload"));
    }

    #[test]
    fn image_capability_400_unsupported_only_when_negative_image_context() {
        // 明确"不支持图片输入":mention image + 否定语境 → unsupported。
        let result = classify_image_capability_http(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"this model does not support image input"}}"#,
        );
        assert_eq!(result.status, "unsupported");
        assert!(!result.verified);
        assert_eq!(result.summary, "this model does not support image input");
        assert_eq!(result.http_status, Some(400));

        // 网关层拒绝的图片请求(OpenAI 风格 only text)→ unsupported。
        let result = classify_image_capability_http(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            r#"{"error":{"message":"invalid image_url: this API only supports text content"}}"#,
        );
        assert_eq!(result.status, "unsupported");
        assert_eq!(result.http_status, Some(422));

        // DeepSeek 真实报错:网关 schema 未定义 image_url 内容块、只接受 text。
        // "unknown variant `image_url`, expected `text`" 是明确的不支持图片输入。
        let result = classify_image_capability_http(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"Failed to deserialize the JSON body into the target type: messages[0]: unknown variant `image_url`, expected `text` at line 1 column 401"}}"#,
        );
        assert_eq!(result.status, "unsupported");
        assert_eq!(result.http_status, Some(400));
    }

    #[test]
    fn image_capability_auth_and_server_failures_are_errors() {
        let unauthorized = classify_image_capability_http(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"Incorrect API key provided"}}"#,
        );
        assert_eq!(unauthorized.status, "error");
        assert_eq!(unauthorized.summary, "Incorrect API key provided");

        let server = classify_image_capability_http(reqwest::StatusCode::BAD_GATEWAY, "");
        assert_eq!(server.status, "error");
        assert_eq!(server.summary, "HTTP 502");
    }

    #[test]
    fn image_capability_reply_parts_array_is_joined() {
        let body = r#"{"choices":[{"message":{"content":[{"type":"text","text":"red"},{"type":"text","text":"square"}]}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "supported");
        assert!(result.verified);
        assert_eq!(result.summary, "red square");
    }

    #[test]
    fn image_capability_reply_skips_thinking_parts() {
        // always-thinking 模型(kimi k3 等)content parts 里的思考块不参与拼接:
        // 思考正文不含测试色的明确措辞时会淹没一个词的答案,误判「原因未知」。
        let body = r#"{"choices":[{"message":{"content":[{"type":"thinking","text":"让我先分析这张图片的像素分布和可能的颜色倾向"},{"type":"reasoning","text":"hmm, could be any color"},{"type":"text","text":"红色"}]}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, body);
        assert_eq!(result.status, "supported");
        assert!(result.verified);
        assert_eq!(result.summary, "红色");
        // 思考块声称看不到图片、但最终答案识别出测试色:以最终答案为准。
        let confused = r#"{"choices":[{"message":{"content":[{"type":"thinking","text":"看不到图片,无法判断"},{"type":"text","text":"红色"}]}}]}"#;
        let result = classify_image_capability_http(reqwest::StatusCode::OK, confused);
        assert_eq!(result.status, "supported");
    }

    #[test]
    fn image_capability_summary_truncates_long_text() {
        let long = "a".repeat(300);
        let summary = summarize_image_probe_text(&long, 120);
        assert_eq!(summary.chars().count(), 121);
        assert!(summary.ends_with('…'));
        let whitespace = summarize_image_probe_text("  red\n\tcolor  ", 120);
        assert_eq!(whitespace, "red color");
    }

    #[test]
    fn unsupported_probe_outcome_summary_keeps_provider_text_only() {
        // unsupported/unverified 分支的 summary 只保留 provider/分类器原文:
        // 结论性措辞由前端 i18n 拼接,后端不再预置——防止与前端标题重复、
        // 防止中文结论冒泡到英/日界面。
        let unsupported_body = r#"{"error":{"message":"this model does not support image input"}}"#;
        let result =
            classify_image_capability_http(reqwest::StatusCode::BAD_REQUEST, unsupported_body);
        assert_eq!(result.status, "unsupported");
        assert_eq!(result.summary, "this model does not support image input");
        assert!(!result.summary.contains("不支持"));
        let unverified = classify_image_reply("A hundred squares", 200);
        assert_eq!(unverified.status, "unverified");
        assert!(unverified.summary.contains("未能正确识别图像"));
    }

    #[test]
    fn saved_model_for_probe_does_not_fall_back_to_active_model_for_unknown_id() {
        // 指定了未落盘的 id(前端即时生成的新模型)时不得回退激活模型:
        // 否则手动「测试图片能力」会把激活模型的 key 发往新模型的 base_url。
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let active = SavedModel {
            auth_mode: None,
            id: "saved-active".to_string(),
            name: "active".to_string(),
            alias: None,
            preset: Default::default(),
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "active-model".to_string(),
            base_url: "https://active.example/v1".to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: Default::default(),
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        prefs.advanced.saved_models = vec![active];
        prefs.advanced.active_model_id = Some("saved-active".to_string());
        assert_eq!(
            saved_model_for_probe(&prefs, Some("m_not_yet_persisted")).map(|m| m.id.as_str()),
            None,
            "未知 id 不得回退激活模型"
        );
        assert_eq!(
            saved_model_for_probe(&prefs, Some("saved-active")).map(|m| m.id.as_str()),
            Some("saved-active")
        );
        assert_eq!(
            saved_model_for_probe(&prefs, None).map(|m| m.id.as_str()),
            Some("saved-active"),
            "未指定 id 时保留激活模型回退(显式测试连接的既有语义)"
        );
    }

    #[test]
    fn keyless_posture_suppresses_probe_key_fallback() {
        // 免鉴权声明生效的表单,探测必须与保存后的鉴权形态一致:类型化 key 与
        // 已保存凭据都不得外发(no_auth 短路整个 ladder,先于任何凭据读取)。
        // 两条腿都不触 UserPrefs / 钥匙串 —— 短路发生在 load 之前。
        assert_eq!(
            resolve_probe_key("typed-key", Some("unused-id"), true).unwrap(),
            None,
            "no_auth 生效时类型化 key 也不得外发(防前端口径回退)"
        );
        assert_eq!(
            resolve_probe_key("", Some("unused-id"), true).unwrap(),
            None,
            "no_auth 生效时已保存凭据回退必须被抑制(残留 key 不得发往新 URL)"
        );
        // 反方向:无声明的表单保持既有 ladder(类型化 key 优先),防过度短路。
        assert_eq!(
            resolve_probe_key("typed-key", None, false).unwrap(),
            Some("typed-key".to_string()),
            "无声明时类型化 key 优先的既有语义不变"
        );
    }

    #[test]
    fn effective_model_config_wiring_is_keyless_aware() {
        // wiring 钉:纯函数钉守不住命令侧构造 —— 把 declaration 停止接入构造
        // (调用点改传 false)的重构必须在这里变红,而不是靠评审肉眼。
        use super::build_effective_model_config as build;
        use crate::features::assistant::platform::bridge::Pinvou3Bridge;
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_model = std::env::var_os("DEEPSEEK_MODEL");
        let old_base = std::env::var_os("DEEPSEEK_BASE_URL");
        let old_provider = std::env::var_os("DEEPSEEK_PROVIDER");
        let old_key = std::env::var_os("DEEPSEEK_API_KEY");
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe {
            std::env::remove_var("DEEPSEEK_MODEL");
            std::env::remove_var("DEEPSEEK_BASE_URL");
            std::env::remove_var("DEEPSEEK_PROVIDER");
            std::env::remove_var("DEEPSEEK_API_KEY");
            std::env::set_var("DEEPSEEK_API_KEY", "env-injected-key");
        }
        let mut bridge = Pinvou3Bridge::test_fixture(None);
        bridge.prefs.advanced.saved_models = vec![SavedModel {
            auth_mode: Some("none".to_string()),
            id: "wiring-model".to_string(),
            name: "wiring".to_string(),
            alias: None,
            preset: crate::platform::prefs::ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "wiring-model-name".to_string(),
            base_url: "https://wiring.example/v1".to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: Default::default(),
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        }];
        bridge.prefs.advanced.active_model_id = Some("wiring-model".to_string());
        let config = build(&bridge, true);
        assert_eq!(
            config.credential_state,
            CredentialState::Missing,
            "免鉴权声明生效时 env key 不得把显示状态改写为 EnvOverride(wiring)"
        );
        assert!(
            !config.env_overrides.contains(&"api_key".to_string()),
            "免鉴权声明生效时 env_overrides 不得列出 api_key: {:?}",
            config.env_overrides
        );
        // 反方向:同一构造在无声明时保持 env 覆盖的既有显示语义。
        bridge.prefs.advanced.saved_models[0].auth_mode = None;
        let config = build(&bridge, true);
        assert_eq!(
            config.credential_state,
            CredentialState::EnvOverride,
            "无声明记录的 env 覆盖显示语义不变(wiring)"
        );
        assert!(config.env_overrides.contains(&"api_key".to_string()));
        if let Some(value) = old_model {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::set_var("DEEPSEEK_MODEL", value) };
        } else {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::remove_var("DEEPSEEK_MODEL") };
        }
        if let Some(value) = old_base {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::set_var("DEEPSEEK_BASE_URL", value) };
        } else {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::remove_var("DEEPSEEK_BASE_URL") };
        }
        if let Some(value) = old_provider {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::set_var("DEEPSEEK_PROVIDER", value) };
        } else {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::remove_var("DEEPSEEK_PROVIDER") };
        }
        if let Some(value) = old_key {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::set_var("DEEPSEEK_API_KEY", value) };
        } else {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };
        }
    }

    #[test]
    fn credential_state_display_respects_keyless_declaration() {
        use super::credential_state_for_display as display;
        // 免鉴权声明是端点契约:任何代码路径都不会为该路由读取凭据,env 覆盖
        // 不得伪装成记录的凭据状态(无凭据可覆盖),记录自身状态才是真实显示。
        assert_eq!(
            display(true, true, CredentialState::Missing),
            CredentialState::Missing,
            "声明免鉴权时 env key 不得显示为 EnvOverride"
        );
        // 反方向矩阵:未声明记录保持 env 覆盖优先;无 env 时一律记录状态。
        assert_eq!(
            display(true, false, CredentialState::Missing),
            CredentialState::EnvOverride,
            "未声明记录的 env 覆盖显示语义不变"
        );
        assert_eq!(
            display(true, false, CredentialState::Configured),
            CredentialState::EnvOverride
        );
        assert_eq!(
            display(false, true, CredentialState::Missing),
            CredentialState::Missing
        );
        assert_eq!(
            display(false, false, CredentialState::Configured),
            CredentialState::Configured
        );
    }

    #[test]
    fn keyless_record_suppresses_saved_credential_in_probe_ladder() {
        // 服务端兜底:记录自身声明免鉴权时,resolve_saved_model_key 不得返回已存
        // 凭据 —— 无论哪个调用方/客户端版本询问。手改 settings.json 可以同时携带
        // 声明与活着的 credential_ref(load 归一化只清 local/managed 记录的声明,
        // 从不清凭据),视觉模型选择器探测的还是「另一条」表单姿态覆盖不到的记录,
        // 所以防线必须落在 ladder 里而不是前端口径上。
        use super::resolve_saved_model_key_with as ladder;
        use crate::platform::credential_store::CredentialError;
        struct SeededStore;
        impl CredentialStore for SeededStore {
            fn get(
                &self,
                reference: &CredentialReference,
            ) -> Result<Option<String>, CredentialError> {
                // Exact match, not a suffix test: the unseeded fixture arm
                // uses "ladder-unseeded", which a `ends_with("seeded")`
                // predicate would silently seed too (round-7 review); the
                // seeded arm's full account is `model:ladder-seeded`
                // (`CredentialReference::for_model`).
                let seeded = reference.account == "model:ladder-seeded";
                if seeded {
                    Ok(Some("sk-residual-stored-key".to_string()))
                } else {
                    Ok(None)
                }
            }
            fn set(
                &self,
                _reference: &CredentialReference,
                _value: &str,
            ) -> Result<(), CredentialError> {
                Ok(())
            }
            fn delete(&self, _reference: &CredentialReference) -> Result<(), CredentialError> {
                Ok(())
            }
        }
        let record = |auth_mode: Option<&str>, ref_seeded: bool| SavedModel {
            auth_mode: auth_mode.map(str::to_string),
            id: "ladder-fixtured".to_string(),
            name: "fixture".to_string(),
            alias: None,
            // Cloud preset on purpose: the declaration only survives
            // normalization on non-local, non-managed records (local_vllm
            // clears it on save by design, which would mute this fixture).
            preset: crate::platform::prefs::ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "fixture-model".to_string(),
            base_url: "https://fixture.example/v1".to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: Some(CredentialReference::for_model(if ref_seeded {
                "ladder-seeded"
            } else {
                "ladder-unseeded"
            })),
            credential_state: Default::default(),
            has_secret: ref_seeded,
            credential_action: None,
            first_run_synthesized: false,
        };
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-probe-ladder-keyless-guard-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let persist = |model: SavedModel| {
            UserPrefs::update_transaction(|initial| {
                initial.migrate_models();
                initial.advanced.saved_models = vec![model];
                initial.advanced.active_model_id = Some("ladder-fixtured".to_string());
                Ok(())
            })
            .expect("ladder fixture should save");
        };
        // 同义词档位("DISABLED ")与裸声明同一口径:守卫在 store 读取之前命中,
        // 残留 credential_ref 不得外发(ladder 从磁盘加载,落盘的声明才生效)。
        persist(record(Some("DISABLED "), true));
        assert_eq!(
            ladder(&SeededStore, Some("ladder-fixtured")).unwrap(),
            None,
            "免鉴权声明必须服务端抑制已存凭据(防前端口径回退)"
        );
        // 反方向:无声明时既有行为不变 —— 已存凭据照常解析,防守卫过度短路。
        persist(record(None, true));
        assert_eq!(
            ladder(&SeededStore, Some("ladder-fixtured"))
                .unwrap()
                .as_deref(),
            Some("sk-residual-stored-key"),
            "无声明记录的已存凭据解析语义不变"
        );

        if let Some(value) = old_home {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::set_var("PINVOU3_HOME", value) };
        } else {
            // SAFETY: same ENV_LOCK guard as above.
            unsafe { std::env::remove_var("PINVOU3_HOME") };
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Round-11 finding 2: the probe ladder is a read-only lane, so its
    /// prefs read must be the non-persisting validation probe — a corrupt
    /// settings.json must refuse with the degraded diagnosis (the
    /// connection/image probes map it to `credential_unavailable`; the
    /// local-kind probe swallows it and continues credential-less) instead
    /// of quarantining the file, which would let the next save see a clean
    /// first-run state and commit defaults over the user's config.
    #[test]
    fn probe_ladder_refuses_a_degraded_store_without_quarantining() {
        use super::resolve_saved_model_key_with as ladder;
        crate::platform::test_support::with_temp_home("probe-ladder-degraded-read", || {
            let settings = crate::platform::paths::settings_path();
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, "{ bad").unwrap();
            let error = ladder(&SystemCredentialStore::new(), Some("m-probed")).unwrap_err();
            assert!(
                error.contains("settings read degraded"),
                "the degraded read must surface its own diagnosis: {error}"
            );
            assert_eq!(
                std::fs::read(&settings).unwrap(),
                b"{ bad",
                "the read-only probe must not touch the corrupt file"
            );
            assert!(
                !std::fs::read_dir(settings.parent().unwrap())
                    .unwrap()
                    .filter_map(|entry| entry.ok())
                    .any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("settings.json.corrupt-")
                    }),
                "no quarantine copy may appear"
            );

            // A missing file stays a clean first-run read (defaults, no
            // saved model) — the fresh-install semantics are unchanged.
            std::fs::remove_file(&settings).unwrap();
            assert_eq!(
                ladder(&SystemCredentialStore::new(), Some("m-probed")).unwrap(),
                None,
                "a missing settings.json is not degraded"
            );
        });
    }

    /// Round-11 finding 2: the connection-test fact-enrichment probe is also
    /// a read-only lane — a degraded read folds to None (no configured
    /// name, body enrichment skipped) without quarantining, while a valid
    /// store still resolves the wire name.
    #[test]
    fn configured_model_name_folds_a_degraded_read_to_none_without_quarantining() {
        use super::configured_model_name as name_of;
        crate::platform::test_support::with_temp_home("configured-name-degraded-read", || {
            let settings = crate::platform::paths::settings_path();
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, "{ bad").unwrap();
            assert_eq!(
                name_of(Some("default")),
                None,
                "a degraded read folds to None (no facts, no quarantine)"
            );
            assert_eq!(
                std::fs::read(&settings).unwrap(),
                b"{ bad",
                "the read-only probe must not touch the corrupt file"
            );
            assert!(
                !std::fs::read_dir(settings.parent().unwrap())
                    .unwrap()
                    .filter_map(|entry| entry.ok())
                    .any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("settings.json.corrupt-")
                    }),
                "no quarantine copy may appear"
            );

            // A valid store still resolves the stock row's wire name.
            std::fs::write(&settings, "{}").unwrap();
            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                Ok(())
            })
            .expect("seed the stock first-run row");
            let name = name_of(Some("default")).expect("a valid store resolves the name");
            assert!(!name.is_empty(), "the stock row carries a wire name");
            assert_eq!(name_of(Some("m-missing")), None);
        });
    }

    /// Round-11 finding 9: the session-model switch gate must distinguish a
    /// degraded read (settings.json unreadable — the model list cannot be
    /// verified) from a genuinely missing model. Reporting both as
    /// "model not found" would send the user hunting for a model that may
    /// well exist.
    #[test]
    fn session_model_gate_distinguishes_a_degraded_read_from_a_missing_model() {
        use super::ensure_model_id_exists as gate;
        crate::platform::test_support::with_temp_home("session-model-gate-degraded", || {
            let settings = crate::platform::paths::settings_path();
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, "{ bad").unwrap();
            let error = gate("m-x").unwrap_err();
            assert!(
                error.contains("settings read degraded") && !error.contains("model not found"),
                "the degraded diagnosis must win: {error}"
            );

            // A valid store keeps the missing-model diagnosis.
            std::fs::write(&settings, "{}").unwrap();
            let error = gate("m-x").unwrap_err();
            assert!(
                error.contains("model not found: m-x"),
                "a missing model keeps its own error: {error}"
            );

            // And a saved model passes.
            let saved: SavedModel = serde_json::from_value(serde_json::json!({
                "id": "m-x",
                "name": "X",
                "preset": "openai_compatible",
                "model": "gpt-x",
                "base_url": "https://x.example/v1"
            }))
            .unwrap();
            UserPrefs::update_transaction(|prefs| {
                prefs.advanced.saved_models.push(saved);
                Ok(())
            })
            .expect("seed the saved model");
            gate("m-x").expect("a saved model passes the gate");
        });
    }

    #[test]
    fn keyless_save_forces_residual_credential_deletion() {
        // 服务端纵深防御:记录声明免鉴权时,save 的凭据动作必须收敛为「删除」——
        // 旧客户端/其他写入方可以在声明 auth_mode="none" 的同时送 keep_existing
        // 或带类型化 key(GUI 的 delete/replace 已与开关同口径,不会走到这里),
        // 「声明+活凭据」双态不得落盘(读侧 ladder 只能把双态变惰性,写侧必须
        // 收敛)。删除仍走 post-commit 延迟通道,这里只断言返回的引用与状态;
        // 干净记录(无引用、无 key)保持原形态,完全不触碰 keyring。
        struct RecordingStore {
            ops: std::cell::RefCell<Vec<String>>,
        }
        impl RecordingStore {
            fn new() -> Self {
                Self {
                    ops: std::cell::RefCell::new(Vec::new()),
                }
            }
        }
        impl CredentialStore for RecordingStore {
            fn get(
                &self,
                _reference: &CredentialReference,
            ) -> Result<Option<String>, crate::platform::credential_store::CredentialError>
            {
                Ok(None)
            }
            fn set(
                &self,
                reference: &CredentialReference,
                _value: &str,
            ) -> Result<(), crate::platform::credential_store::CredentialError> {
                self.ops
                    .borrow_mut()
                    .push(format!("set:{}", reference.account));
                Ok(())
            }
            fn delete(
                &self,
                reference: &CredentialReference,
            ) -> Result<(), crate::platform::credential_store::CredentialError> {
                self.ops
                    .borrow_mut()
                    .push(format!("delete:{}", reference.account));
                Ok(())
            }
        }
        let record = |auth_mode: Option<&str>, api_key: &str, ref_id: Option<&str>| SavedModel {
            auth_mode: auth_mode.map(str::to_string),
            id: "save-fixtured".to_string(),
            name: "fixture".to_string(),
            alias: None,
            preset: crate::platform::prefs::ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "fixture-model".to_string(),
            base_url: "https://fixture.example/v1".to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: api_key.to_string(),
            credential_ref: ref_id.map(CredentialReference::for_model),
            credential_state: Default::default(),
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        let store = RecordingStore::new();
        // 旧写入方送 keep_existing(缺省动作)但记录带声明:残留引用必须收敛为
        // missing + 延迟删除,且不落任何新 keyring 写。
        let old = record(None, "", Some("old-fixtured"));
        let (saved, deferred, _) = apply_model_credential(
            record(Some("none"), "", Some("stale-on-record")),
            Some(&old),
            &store,
        )
        .unwrap();
        assert!(
            saved.credential_ref.is_none(),
            "声明免鉴权的记录不得携带活引用"
        );
        assert_eq!(
            deferred.map(|r| r.account),
            // Server-derived reference: the STORED record's reference wins;
            // a client-supplied stale/forged ref never directs a delete.
            Some("model:old-fixtured".to_string()),
            "stored-only reference must enter post-commit deferred delete"
        );
        assert!(
            saved.has_secret == false && matches!(saved.credential_state, CredentialState::Missing)
        );
        assert!(
            store.ops.borrow().iter().all(|op| !op.starts_with("set:")),
            "免鉴权声明下不得物化任何凭据: {:?}",
            store.ops.borrow()
        );
        // 带类型化 key 的声明记录:不得落 store,连同确定性引用一起延迟删除。
        let (saved, deferred, _) =
            apply_model_credential(record(Some("none"), "sk-typed-legacy", None), None, &store)
                .unwrap();
        assert!(saved.credential_ref.is_none());
        assert_eq!(
            deferred.map(|r| r.account),
            Some("model:save-fixtured".to_string()),
            "类型化 key 也不得物化;确定性引用进延迟删除"
        );
        assert!(store.ops.borrow().iter().all(|op| !op.starts_with("set:")));
        // 反方向:GUI 的干净免鉴权保存(replace 空 key)不触碰 keyring,原形态不变。
        let mut clean = record(Some("none"), "", None);
        clean.credential_action = Some(CredentialEditAction::Replace);
        let (saved, deferred, _) = apply_model_credential(clean, None, &store).unwrap();
        assert!(deferred.is_none(), "干净免鉴权保存不得产生 keyring 删除");
        assert!(matches!(saved.credential_state, CredentialState::Missing));
        // 过度抑制守卫:无声明记录的 keep_existing 语义原样保留。
        let old = record(None, "", Some("kept-on-record"));
        let (saved, deferred, _) =
            apply_model_credential(record(None, "", Some("kept-on-record")), Some(&old), &store)
                .unwrap();
        assert_eq!(
            saved.credential_ref.map(|r| r.account),
            Some("model:kept-on-record".to_string()),
            "无声明记录的 keep_existing 不得被免鉴权分支吞掉"
        );
        assert!(deferred.is_none());
        assert!(store.ops.borrow().iter().all(|op| !op.starts_with("set:")));
    }

    #[test]
    fn general_settings_patch_preserves_unmentioned_and_specialized_domains() {
        let mut current = UserPrefs::default();
        current.migrate_models();
        current.search.provider = SearchProvider::Metaso;
        current.pet.enabled = true;
        current.advanced.custom_api_key = Some("sk-existing".into());
        let saved_models = current.advanced.saved_models.clone();
        let active_model_id = current.advanced.active_model_id.clone();

        apply_general_settings_patch(
            &mut current,
            GeneralSettingsPatch {
                language: Some(Language::En),
                advanced: Some(AdvancedPrefs {
                    custom_api_key: Some("sk-injected".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );

        assert_eq!(current.language, Language::En);
        assert_eq!(current.theme, Theme::default());
        assert_eq!(current.search.provider, SearchProvider::Metaso);
        assert!(current.pet.enabled);
        assert_eq!(current.advanced.saved_models, saved_models);
        assert_eq!(current.advanced.active_model_id, active_model_id);
        assert_eq!(
            current.advanced.custom_api_key.as_deref(),
            Some("sk-existing"),
            "a patch must never inject or clear the migration-owned custom_api_key"
        );
    }

    #[test]
    fn delete_model_inner_ignores_foreign_pointer_and_deletes_model_service_slot() {
        use crate::platform::credential_store::RecordingCredentialStore;

        crate::platform::test_support::with_temp_home("delete-model-foreign-ref", || {
            let foreign_ref = SearchProvider::Tavily.credential_reference();
            let normal_ref = CredentialReference::for_model("m-normal");
            let foreign_label = format!("{}:{}", foreign_ref.service, foreign_ref.account);
            let normal_label = format!("{}:{}", normal_ref.service, normal_ref.account);

            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                let base = prefs.advanced.saved_models[0].clone();
                let row = |id: &str, model: &str, reference: CredentialReference| {
                    let mut row = base.clone();
                    row.id = id.to_owned();
                    row.name = id.to_owned();
                    row.model = model.to_owned();
                    row.base_url = format!("https://{id}.example.com/v1");
                    row.api_key = String::new();
                    row.auth_mode = None;
                    row.credential_ref = Some(reference);
                    row.credential_state = CredentialState::Configured;
                    row.has_secret = true;
                    row
                };
                prefs.advanced.saved_models = vec![
                    row("m-foreign", "model-a", foreign_ref.clone()),
                    row("m-normal", "model-b", normal_ref.clone()),
                    row(
                        "m-keep",
                        "model-c",
                        CredentialReference::for_model("m-keep"),
                    ),
                ];
                prefs.advanced.active_model_id = Some("m-keep".to_owned());
                Ok(())
            })
            .expect("seed prefs with foreign and model-service pointers");

            let store = RecordingCredentialStore::new();
            store.seed(&foreign_label, "sk-search-victim");
            store.seed(&normal_label, "sk-model-owned");

            delete_model_inner("m-foreign", &store)
                .expect("removing the foreign-pointer model commits");
            assert!(
                prefs_contains_model("m-keep") && !prefs_contains_model("m-foreign"),
                "the model row itself is removed"
            );
            assert_eq!(
                store.get(&foreign_ref).unwrap().as_deref(),
                Some("sk-search-victim"),
                "a foreign-service secret must survive model removal"
            );
            assert!(
                store
                    .ops()
                    .iter()
                    .all(|op| op != &format!("delete:{foreign_label}")),
                "no delete may target the foreign slot: {:?}",
                store.ops()
            );

            // Positive control: a model-service pointer on a removed model
            // still drives the post-commit keyring delete.
            delete_model_inner("m-normal", &store).expect("removing the normal model commits");
            assert_eq!(
                store.get(&normal_ref).unwrap(),
                None,
                "the model's own keyring secret must be deleted"
            );
            assert!(
                store.ops().contains(&format!("delete:{normal_label}")),
                "positive control must record the model-slot delete: {:?}",
                store.ops()
            );
        });
    }

    fn prefs_contains_model(id: &str) -> bool {
        UserPrefs::load_for_validation()
            .expect("seeded settings stay readable")
            .model_by_id(id)
            .is_some()
    }

    #[test]
    fn resolve_saved_model_key_ignores_foreign_pointer_and_keeps_noncanonical_model_ref() {
        use crate::platform::credential_store::RecordingCredentialStore;

        crate::platform::test_support::with_temp_home("probe-model-foreign-ref", || {
            let foreign_ref = SearchProvider::Tavily.credential_reference();
            let legacy_ref = CredentialReference {
                service: CredentialReference::for_model("m-legacy").service,
                account: "legacy:slot-42".to_owned(),
                version: 1,
            };
            let legacy_label = format!("{}:{}", legacy_ref.service, legacy_ref.account);

            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                let base = prefs.advanced.saved_models[0].clone();
                let row = |id: &str, model: &str, reference: CredentialReference| {
                    let mut row = base.clone();
                    row.id = id.to_owned();
                    row.name = id.to_owned();
                    row.model = model.to_owned();
                    row.base_url = format!("https://{id}.example.com/v1");
                    row.api_key = String::new();
                    row.auth_mode = None;
                    row.credential_ref = Some(reference);
                    row.credential_state = CredentialState::Configured;
                    row.has_secret = true;
                    row
                };
                prefs.advanced.saved_models = vec![
                    row("m-foreign", "model-a", foreign_ref.clone()),
                    row("m-legacy", "model-b", legacy_ref.clone()),
                ];
                prefs.advanced.active_model_id = Some("m-legacy".to_owned());
                Ok(())
            })
            .expect("seed prefs with foreign and noncanonical model pointers");

            let store = RecordingCredentialStore::new();
            store.seed("pinvou3-search-api-key:search:tavily", "sk-search-victim");
            store.seed(&legacy_label, "sk-legacy-model-key");

            assert_eq!(
                resolve_saved_model_key_with(&store, Some("m-foreign")).unwrap(),
                None,
                "a foreign-service pointer must not resolve a probe key"
            );
            assert!(
                !store
                    .ops()
                    .iter()
                    .any(|op| op == "get" || op == "get_authoritative"),
                "a foreign-service pointer must not even be read on the store: {:?}",
                store.ops()
            );

            assert_eq!(
                resolve_saved_model_key_with(&store, Some("m-legacy")).unwrap(),
                Some("sk-legacy-model-key".to_owned()),
                "a legacy noncanonical account in the model service still resolves"
            );
            assert!(store.ops().iter().any(|op| op == "get"));
        });
    }

    #[test]
    fn notification_patch_updates_only_carried_switches() {
        // Seed every switch to the OPPOSITE of its platform default: a
        // mutation that rebuilds the table from `NotificationPrefs::default()`
        // and overwrites only the carried fields must then differ from the
        // seed on every platform, not just where the platform default
        // happens to disagree with the seed (fresh review 2026-11-12).
        let defaults = crate::platform::prefs::NotificationPrefs::default();
        let mut current = UserPrefs::default();
        current.notifications.enabled = !defaults.enabled;
        current.notifications.task_completed = !defaults.task_completed;
        current.notifications.needs_input = !defaults.needs_input;

        apply_general_settings_patch(
            &mut current,
            GeneralSettingsPatch {
                notifications: Some(NotificationPrefsPatch {
                    needs_input: Some(defaults.needs_input),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );

        assert_eq!(current.notifications.needs_input, defaults.needs_input);
        assert_eq!(
            current.notifications.enabled, !defaults.enabled,
            "an uncarried switch must survive as seeded, not reset to the platform default",
        );
        assert_eq!(
            current.notifications.task_completed, !defaults.task_completed,
            "an uncarried switch must survive as seeded, not reset to the platform default",
        );
    }

    #[test]
    fn notification_patch_preserves_needs_input_across_master_patch() {
        // The inverse patch (the {enabled, task_completed} shape sent by the
        // master switch) likewise merges only carried fields: the persisted
        // needs_input intent must not reset with the master patch, or
        // switching the master off->on silently loses the persisted
        // input-notice intent. Same opposite-of-default seeding as the
        // needs_input-only test above, so a Default-rebuild mutation fails
        // on every platform.
        let defaults = crate::platform::prefs::NotificationPrefs::default();
        let mut current = UserPrefs::default();
        current.notifications.enabled = !defaults.enabled;
        current.notifications.task_completed = !defaults.task_completed;
        current.notifications.needs_input = !defaults.needs_input;

        apply_general_settings_patch(
            &mut current,
            GeneralSettingsPatch {
                notifications: Some(NotificationPrefsPatch {
                    enabled: Some(defaults.enabled),
                    task_completed: Some(defaults.task_completed),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );

        assert_eq!(current.notifications.enabled, defaults.enabled);
        assert_eq!(
            current.notifications.task_completed,
            defaults.task_completed
        );
        assert_eq!(
            current.notifications.needs_input, !defaults.needs_input,
            "an uncarried needs_input must survive as seeded, not reset to the platform default",
        );
    }

    #[test]
    fn concurrent_general_setting_patches_preserve_both_fields() {
        use std::sync::{Arc, Barrier};

        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-general-settings-patches-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        UserPrefs::update_transaction(|initial| {
            initial.migrate_models();
            Ok(())
        })
        .expect("initial settings should save");

        let barrier = Arc::new(Barrier::new(3));
        let theme_barrier = Arc::clone(&barrier);
        let theme_thread = std::thread::spawn(move || {
            theme_barrier.wait();
            persist_general_settings(GeneralSettingsPatch {
                theme: Some(Theme::LiquidLight),
                ..Default::default()
            })
            .expect("theme patch should save");
        });

        let language_barrier = Arc::clone(&barrier);
        let language_thread = std::thread::spawn(move || {
            language_barrier.wait();
            persist_general_settings(GeneralSettingsPatch {
                language: Some(Language::En),
                ..Default::default()
            })
            .expect("language patch should save");
        });

        barrier.wait();
        theme_thread.join().expect("theme thread should finish");
        language_thread
            .join()
            .expect("language thread should finish");

        let saved = UserPrefs::load();
        assert_eq!(saved.theme, Theme::LiquidLight);
        assert_eq!(saved.language, Language::En);

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    #[test]
    fn chat_streaming_animation_patch_round_trips_and_survives_unrelated_patches() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-chat-animation-round-trip-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // Seed disk through the production write path (the test-only
        // UserPrefs::save was removed; mirrors the sibling concurrency
        // tests' seeding).
        UserPrefs::update_transaction(|initial| {
            initial.migrate_models();
            Ok(())
        })
        .expect("initial settings should save");

        // Explicit opt-out persists and reads back as false.
        persist_general_settings(GeneralSettingsPatch {
            chat: Some(ChatPrefs {
                streaming_animation: false,
            }),
            ..Default::default()
        })
        .expect("chat patch should save");
        let disabled = UserPrefs::load();
        assert!(
            !disabled.chat.streaming_animation,
            "an explicit chat opt-out must round-trip through settings.json"
        );

        // A later patch that does not mention `chat` (whole-sub-struct replace
        // per field) must not resurrect the user's opt-out.
        persist_general_settings(GeneralSettingsPatch {
            sidebar: Some(SidebarPrefs {
                date_grouping: false,
            }),
            ..Default::default()
        })
        .expect("sidebar patch should save");
        let reloaded = UserPrefs::load();
        assert!(
            !reloaded.chat.streaming_animation,
            "an unrelated sidebar patch must preserve the chat opt-out"
        );
        assert!(!reloaded.sidebar.date_grouping);

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    /// The chat preference is desktop-only: `WebSettingsPatch` (the only
    /// settings surface the web UI can drive) has no `chat` field and
    /// `deny_unknown_fields` must hard-reject a patch that carries it,
    /// instead of silently ignoring it. The transport boundary matters more
    /// than the field itself — a web client must never be able to flip the
    /// key even if a future field rename leaves the UI row gated wrong.
    #[test]
    fn web_settings_patch_rejects_the_chat_key() {
        let rejected = serde_json::from_value::<WebSettingsPatch>(serde_json::json!({
            "chat": { "streaming_animation": false },
        }));
        assert!(
            rejected.is_err(),
            "WebSettingsPatch must hard-reject the desktop-only chat key"
        );
        // Positive control: the authorized web fields still deserialize.
        let accepted = serde_json::from_value::<WebSettingsPatch>(serde_json::json!({
            "memory_enabled": true,
        }));
        assert!(
            accepted.is_ok(),
            "web-authorized settings fields must keep deserializing"
        );
    }

    // ---- §2.4: test_model_connection 的成功 body 事实解析 ----

    /// 规格 §2.10(settings.rs 项):命中条目返回 facts(context + output,
    /// 来源 endpoint);ASCII 大小写不敏感与 ollama `:latest` 规范形两折
    /// 匹配与 monitor `parse_models_response` 语义对齐。
    #[test]
    fn connection_facts_match_openai_entry_folds() {
        let body = r#"{"data":[
            {"id":"Qwen3-32B","max_model_len":40960,"max_completion_tokens":8192},
            {"id":"ollama-served:latest"}
        ]}"#;
        let value = serde_json::from_str::<serde_json::Value>(body).unwrap();
        // 精确 id 命中。
        let facts = connection_model_facts(&value, ModelsListingShape::OpenAi, Some("qwen3-32b"));
        let facts = facts.expect("case-insensitive fold must hit the entry");
        assert_eq!(facts.context_window_tokens, Some(40_960));
        assert_eq!(facts.max_output_tokens, Some(8_192));
        // ollama 裸名配置 → `name:latest` 规范形命中列表里的规范形条目
        // (Ollama 原生列表的真实形态;条目无长度字段 → 双 None)。
        let facts =
            connection_model_facts(&value, ModelsListingShape::OpenAi, Some("ollama-served"))
                .expect("ollama canonical fold must hit the entry");
        assert_eq!(facts.context_window_tokens, None);
        assert_eq!(facts.max_output_tokens, None);
    }

    /// 未命中/空名/不合形状 → 四字段不填(None):窗口绝不跨条目借用。
    /// 非 JSON body(Cloudflare HTML 盾页)在共享限长读取器处就 `Err`
    /// 折叠为无事实(minor-11),不再进本函数。
    #[test]
    fn connection_facts_stay_absent_on_miss_or_unusable_input() {
        let body = r#"{"data":[{"id":"qwen3-32b","max_model_len":40960}]}"#;
        let value = serde_json::from_str::<serde_json::Value>(body).unwrap();
        // 配置名不在列表里:不得借用首条目的窗口。
        assert!(connection_model_facts(&value, ModelsListingShape::OpenAi, Some("gone")).is_none());
        // 空/纯空白配置名:直接不匹配。
        assert!(connection_model_facts(&value, ModelsListingShape::OpenAi, Some("   ")).is_none());
        // 空数组(条目为空):无匹配 → 无事实。
        assert!(
            connection_model_facts(
                &serde_json::Value::Array(Vec::new()),
                ModelsListingShape::OpenAi,
                Some("qwen3-32b")
            )
            .is_none()
        );
        // configured_model_name:未知 id 与 None 都不解析出名字。
        assert_eq!(configured_model_name(None), None);
    }

    /// minor-9/10 对齐钉:OpenAI 形态富化与发现阶梯同一份字段名知识——
    /// 裸数组形态(Together)直接命中;`context_length` / `context_window`
    /// 拼写采纳(旧经 `parse_models_response_list` 的实现只认
    /// `max_model_len`);`max_context_length`(LM Studio 能力上限)拒绝,
    /// 生效窗口字段不被同条目的能力上限覆盖。拒绝口径原本由富化车道
    /// 经 `parse_models_response_list` 间接获得,现在由本车道自己钉住。
    #[test]
    fn connection_facts_openai_arm_matches_discovery_field_aliases() {
        // 裸数组 + context_length 拼写。
        let value = serde_json::from_str::<serde_json::Value>(
            r#"[{"id":"together-x","context_length":32768,"max_output_tokens":4096}]"#,
        )
        .unwrap();
        let facts = connection_model_facts(&value, ModelsListingShape::OpenAi, Some("together-x"))
            .expect("bare array with context_length must hit");
        assert_eq!(facts.context_window_tokens, Some(32_768));
        assert_eq!(facts.max_output_tokens, Some(4_096));
        // context_window 拼写同样采纳。
        let value = serde_json::from_str::<serde_json::Value>(
            r#"{"data":[{"id":"cw","context_window":8192}]}"#,
        )
        .unwrap();
        let facts = connection_model_facts(&value, ModelsListingShape::OpenAi, Some("cw"))
            .expect("context_window alias must hit");
        assert_eq!(facts.context_window_tokens, Some(8_192));
        // max_context_length 拒绝;同条目的 max_model_len 生效值照常采纳。
        let value = serde_json::from_str::<serde_json::Value>(
            r#"{"data":[
                {"id":"cap-only","max_context_length":131072},
                {"id":"mixed","max_model_len":8192,"max_context_length":131072}
            ]}"#,
        )
        .unwrap();
        // 条目本身照样命中(cap-only 匹配配置名),但能力上限不得成为
        // context 事实——双 None。
        let cap_only = connection_model_facts(&value, ModelsListingShape::OpenAi, Some("cap-only"))
            .expect("the entry matches; the cap must simply not surface as a fact");
        assert_eq!(
            cap_only.context_window_tokens, None,
            "capability cap must not become a context fact"
        );
        assert_eq!(cap_only.max_output_tokens, None);
        let mixed = connection_model_facts(&value, ModelsListingShape::OpenAi, Some("mixed"))
            .expect("served window entry must hit");
        assert_eq!(mixed.context_window_tokens, Some(8_192));
        assert_eq!(mixed.max_output_tokens, None);
    }

    /// 限长常量钉(round-1 fix wave):4 MiB 富化读取上限只应显式改动;
    /// 截断 → 解析失败 → 无事实的良性退化由上方 miss 用例覆盖形状,这里
    /// 守住「静默放大」(core 侧 LISTING_BODY_CAP_BYTES 有对应的常量钉)。
    #[test]
    fn connection_models_body_cap_is_pinned() {
        assert_eq!(CONNECTION_MODELS_BODY_CAP_BYTES, 4 * 1024 * 1024);
    }

    /// anthropic / gemini 原生形态命中:max_input_tokens/max_tokens 与
    /// inputTokenLimit/outputTokenLimit(含 models/ 前缀剥离)。
    #[test]
    fn connection_facts_parse_anthropic_and_gemini_native_shapes() {
        let anthropic = serde_json::from_str::<serde_json::Value>(
            r#"{"data":[
            {"id":"claude-x","display_name":"Claude X",
             "max_input_tokens":200000,"max_tokens":8192}
        ]}"#,
        )
        .unwrap();
        let facts =
            connection_model_facts(&anthropic, ModelsListingShape::Anthropic, Some("claude-x"))
                .expect("anthropic shape must hit");
        assert_eq!(facts.context_window_tokens, Some(200_000));
        assert_eq!(facts.max_output_tokens, Some(8_192));

        let gemini = serde_json::from_str::<serde_json::Value>(
            r#"{"models":[
            {"name":"models/gemini-pro","displayName":"Gemini Pro",
             "inputTokenLimit":1000000,"outputTokenLimit":8192}
        ]}"#,
        )
        .unwrap();
        let facts = connection_model_facts(&gemini, ModelsListingShape::Gemini, Some("gemini-pro"))
            .expect("gemini shape must hit");
        assert_eq!(facts.context_window_tokens, Some(1_000_000));
        assert_eq!(facts.max_output_tokens, Some(8_192));
    }

    /// 端到端(mock):保存模型的 wire 名命中 mock /models 列表 → 结果携带
    /// 四字段(来源 endpoint);未命中 → 四字段缺席且序列化串不带这些键
    /// (skip_serializing_if 保持既有 wire 形状)。
    #[tokio::test]
    async fn model_connection_fills_endpoint_facts_from_mock_listing() {
        use crate::core::model_endpoint::models_mock;

        let mock = models_mock::spawn(&[(
            "/models",
            200,
            r#"{"data":[
                {"id":"qwen3-32b","max_model_len":40960,"max_output_tokens":8192},
                {"id":"unrelated"}
            ]}"#
            .into(),
        )]);
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-conn-facts-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: holding the crate-level ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        UserPrefs::update_transaction(|prefs| {
            prefs.migrate_models();
            let _ = prefs.upsert_model(SavedModel {
                id: "m-list".to_string(),
                name: "listed".to_string(),
                alias: None,
                preset: Default::default(),
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "qwen3-32b".to_string(),
                base_url: mock.base_url.clone(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: Default::default(),
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
                auth_mode: None,
            });
            let _ = prefs.upsert_model(SavedModel {
                id: "m-miss".to_string(),
                name: "missing".to_string(),
                alias: None,
                preset: Default::default(),
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "not-in-listing".to_string(),
                base_url: mock.base_url.clone(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: Default::default(),
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
                auth_mode: None,
            });
            Ok(())
        })
        .expect("seed models should save");

        let hit = probe_model_connection(&mock.base_url, "", Some("m-list"), false).await;
        assert!(hit.ok, "hit case must stay a successful connection");
        assert_eq!(hit.context_window_tokens, Some(40_960));
        assert_eq!(
            hit.context_from,
            Some(crate::core::endpoint_discovery::ModelFactSource::Endpoint)
        );
        assert_eq!(hit.max_output_tokens, Some(8_192));
        assert_eq!(
            hit.output_from,
            Some(crate::core::endpoint_discovery::ModelFactSource::Endpoint)
        );
        // round-3 审 M2 钉:fact_model 回带事实实际匹配的已保存 wire 名——
        // 前端空字段填充守卫对齐到这个名字,而不是表单模型跟自己比。
        assert_eq!(hit.fact_model.as_deref(), Some("qwen3-32b"));
        let hit_json = serde_json::to_string(&hit).expect("result serializes");
        assert!(hit_json.contains("context_window_tokens"));

        // wire 名不在列表 → 长度四字段全部缺席;序列化串不带这些键。
        // fact_model 照常回带(条目未命中也要让前端知道事实属于哪个模型)。
        let miss = probe_model_connection(&mock.base_url, "", Some("m-miss"), false).await;
        assert!(miss.ok);
        assert_eq!(miss.context_window_tokens, None);
        assert_eq!(miss.context_from, None);
        assert_eq!(miss.max_output_tokens, None);
        assert_eq!(miss.output_from, None);
        assert_eq!(miss.fact_model.as_deref(), Some("not-in-listing"));
        let miss_json = serde_json::to_string(&miss).expect("result serializes");
        assert!(
            !miss_json.contains("context_window_tokens"),
            "skip_serializing_if must keep the miss wire shape unchanged: {miss_json}"
        );

        // model_id None(新建表单)→ 无名字 → 无事实(不借激活模型),
        // fact_model 亦缺席。
        let unnamed = probe_model_connection(&mock.base_url, "", None, false).await;
        assert!(unnamed.ok);
        assert_eq!(unnamed.context_window_tokens, None);
        assert_eq!(unnamed.context_from, None);
        assert_eq!(unnamed.fact_model, None);

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding ENV_LOCK; restore-side removal serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: holding ENV_LOCK; restore-side removal serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    /// round-3 审 minor 钉:连接测试客户端同样禁用重定向——anthropic 端点
    /// 的 `x-api-key` 是自定义头,reqwest 跨源重定向只剥 Authorization/Cookie
    /// 族,跟随会把 key 发给用户从未点名的主机。禁用后 302 以既有 `redirect`
    /// 码收口(此分支此前因客户端跟随跳转而不可达),第二跳 0 次命中。
    #[tokio::test]
    async fn connection_test_redirect_is_not_followed_and_classifies_as_redirect() {
        use crate::core::model_endpoint::models_mock;

        let mock = models_mock::spawn_redirect("/models", "/v1/models");
        let result = probe_model_connection(&mock.base_url, "", None, false).await;
        assert!(!result.ok);
        assert_eq!(result.code, "redirect");
        assert_eq!(mock.hits_for("/models"), 1, "首跳只发生一次");
        assert_eq!(mock.hits_for("/v1/models"), 0, "Location 第二跳绝不发生");
    }

    // ---- §2.3: probe_endpoint_models 命令薄壳 ----

    /// 空 base_url、非 URL 形态与未知 preset 的稳定错误串(直接调命令函数
    /// 断言)。invalid_url 与 test_model_connection 的前置检查同一稳定码。
    #[test]
    fn probe_endpoint_models_command_rejects_empty_url_and_unknown_preset() {
        let empty = tauri::async_runtime::block_on(probe_endpoint_models(
            "   ".to_string(),
            None,
            None,
            None,
        ));
        assert_eq!(empty.unwrap_err(), "empty_base_url");
        // minor-5:无 scheme 的裸 host(:前首段以数字开头,不成 scheme)与
        // 任意非 URL 文本 → invalid_url,而不是探测阶梯的传输错误分类。
        for malformed in ["127.0.0.1:8000", "not a url"] {
            let malformed = tauri::async_runtime::block_on(probe_endpoint_models(
                malformed.to_string(),
                None,
                None,
                None,
            ));
            assert_eq!(malformed.unwrap_err(), "invalid_url");
        }
        let unknown = tauri::async_runtime::block_on(probe_endpoint_models(
            "https://example.invalid/v1".to_string(),
            None,
            Some("no_such_preset".to_string()),
            None,
        ));
        assert_eq!(unknown.unwrap_err(), "unknown_preset");
    }

    /// preset/wire/缺省的协议解析(preset 优先;wire 兜底;都缺省 → OpenAI
    /// 兼容),以及空白 key 的 keyless 传递。mock 环回地址走 OpenAI 兼容
    /// 阶梯的本地短路(kind 判别 generic),anthropic 协议直打 /v1/models。
    #[tokio::test]
    async fn probe_endpoint_models_command_resolves_preset_wire_and_defaults() {
        use crate::core::endpoint_discovery::ListingStatus;
        use crate::core::model_endpoint::models_mock;

        // preset=anthropic:打 anthropic 原生 /v1/models;wire 只给 openai
        // 时会打 /models(mock 无该路由 → 404 → Unsupported),故本断言同时
        // 钉死 preset 优先于 wire。
        let mock = models_mock::spawn(&[(
            "/v1/models",
            200,
            r#"{"data":[
                {"id":"claude-a","display_name":"Claude A",
                 "max_input_tokens":200000,"max_tokens":8192}
            ]}"#
            .into(),
        )]);
        let listing = probe_endpoint_models(
            mock.base_url.clone(),
            Some("sk-ant-cmd".to_string()),
            Some("anthropic".to_string()),
            Some("openai".to_string()),
        )
        .await
        .expect("anthropic preset must resolve");
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(mock.hits_for("/v1/models"), 1);
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "claude-a");
        assert_eq!(listing.models[0].context_window_tokens, Some(200_000));
        assert_eq!(listing.models[0].max_output_tokens, Some(8_192));
        // round-4 M6:mock 是环回地址=非官方主机,anthropic 阶梯与 Messages
        // 直连同口径走 Bearer,x-api-key 只留给 api.anthropic.com。
        assert_eq!(
            mock.header_for("/v1/models", "authorization").as_deref(),
            Some("Bearer sk-ant-cmd")
        );
        assert_eq!(mock.header_for("/v1/models", "x-api-key"), None);

        // 仅 wire="anthropic":同样走原生列表(preset 缺省时 wire 兜底)。
        let mock = models_mock::spawn(&[(
            "/v1/models",
            200,
            r#"{"data":[{"id":"claude-b","max_input_tokens":100000}]}"#.into(),
        )]);
        let listing = probe_endpoint_models(
            mock.base_url.clone(),
            None,
            None,
            Some("anthropic".to_string()),
        )
        .await
        .expect("anthropic wire must resolve");
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 1);

        // 都缺省 → OpenAI 兼容 /models;空白 key 归一为 keyless(不带
        // Authorization 头),带正式 key 时走 Bearer。
        let mock = models_mock::spawn(&[(
            "/models",
            200,
            r#"{"data":[{"id":"qwen3-32b","max_model_len":40960}]}"#.into(),
        )]);
        let listing = probe_endpoint_models(mock.base_url.clone(), None, None, None)
            .await
            .expect("default protocol must resolve");
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "qwen3-32b");
        assert_eq!(mock.header_for("/models", "authorization"), None);

        let mock = models_mock::spawn(&[("/models", 200, r#"{"data":[{"id":"kimi-k3"}]}"#.into())]);
        let listing =
            probe_endpoint_models(mock.base_url.clone(), Some("  ".to_string()), None, None)
                .await
                .expect("blank key must normalize to keyless");
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(mock.header_for("/models", "authorization"), None);

        // preset 显式 openai 系("openai_compatible")与 wire="openai" 都落
        // 同一兼容阶梯(serde snake_case 解析口径)。
        let mock = models_mock::spawn(&[("/models", 200, r#"{"data":[{"id":"glm-5.3"}]}"#.into())]);
        for preset in ["openai_compatible", "local_vllm"] {
            let listing =
                probe_endpoint_models(mock.base_url.clone(), None, Some(preset.to_string()), None)
                    .await
                    .expect("openai-family preset must resolve");
            assert_eq!(listing.status, ListingStatus::Listed, "preset {preset}");
            assert_eq!(listing.models.len(), 1);
        }
    }

    /// round-4 审钉:probe_endpoint_models 的 web 放行论据是「keyring
    /// 盲」——表单 key 是唯一 key 来源,命令体从不解析已保存凭据(见函数
    /// 内注释;tests/web_access_contract.test.mjs 的 GLOBAL reach 披露以
    /// 此为前提)。该性质此前没有执行钉,谁给探测加「已保存 key 回退」
    /// (resolve_probe_key / resolve_saved_model_key / SystemCredentialStore
    /// / UserPrefs::load 任一出现)本测试即红,必须先回到 web 放行的披露
    /// 里重新论证。源码契约钉,同 manager/mod.rs 的 source pin 先例。
    #[test]
    fn probe_endpoint_models_stays_keyring_blind() {
        let source = include_str!("settings.rs");
        let start = source
            .find("fn probe_endpoint_models(")
            .expect("probe_endpoint_models must exist");
        let body = &source[start..];
        // 命令体以下一个顶层项的文档注释为界(连接测试核心的 /// 块):
        // probe_model_connection 合法调用 resolve_probe_key(它就是「已保存
        // key 回退」本身),切片必须在它之前结束。
        let end = body
            .find("\n///")
            .expect("probe_endpoint_models must be followed by the next item's doc comment");
        let body = &body[..end];
        assert!(
            body.contains("empty_base_url"),
            "the slice must cover the real command body (sanity marker)"
        );
        for forbidden in [
            "resolve_probe_key",
            "resolve_saved_model_key",
            "SystemCredentialStore",
            "UserPrefs::load",
        ] {
            assert!(
                !body.contains(forbidden),
                "probe_endpoint_models must stay keyring-blind: its body must not reference \
                 {forbidden} (the web allowlist disclosure rests on caller-supplied keys only; \
                 adding a saved-key fallback requires re-arguing the web_access contract)"
            );
        }
    }

    // Covers the ordinary settings persistence core, not Tauri IPC dispatch itself.
    #[test]
    fn invalid_disk_policy_survives_ordinary_settings_save_and_reload() {
        crate::platform::test_support::with_temp_home("settings-policy-fallback-save", || {
            let seed = UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                prefs.theme = Theme::LiquidDark;
                prefs.color_scheme = ColorScheme::Dark;
                prefs.language = Language::Ja;
                prefs.chat.streaming_animation = false;
                prefs.advanced.saved_models[0].name = "Policy preservation sentinel".into();
                Ok(())
            })
            .expect("seed using production transaction");
            let path = crate::platform::paths::settings_path();
            let mut doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            doc["model_rate_limit_retry"] = serde_json::json!({
                "max_attempts":7,"recovery_budget_secs":0,"initial_delay_secs":2,"max_delay_secs":9});
            std::fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
            let loaded = UserPrefs::load();
            assert_eq!(loaded.theme, Theme::LiquidDark);
            assert_eq!(loaded.language, Language::Ja);
            assert!(!loaded.chat.streaming_animation);
            assert_eq!(loaded.advanced.saved_models, seed.advanced.saved_models);
            assert_eq!(
                loaded.advanced.active_model_id,
                seed.advanced.active_model_id
            );
            persist_general_settings(GeneralSettingsPatch {
                sidebar: Some(SidebarPrefs {
                    date_grouping: false,
                }),
                ..Default::default()
            })
            .expect("ordinary unrelated settings save");
            let reloaded = UserPrefs::load();
            assert_eq!(reloaded.theme, Theme::LiquidDark);
            assert_eq!(reloaded.language, Language::Ja);
            assert!(!reloaded.chat.streaming_animation);
            assert!(!reloaded.sidebar.date_grouping);
            assert_eq!(reloaded.advanced.saved_models, seed.advanced.saved_models);
            assert_eq!(
                reloaded.advanced.active_model_id,
                seed.advanced.active_model_id
            );
            let disk: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                disk["model_rate_limit_retry"],
                serde_json::json!({"max_attempts":20,
                "recovery_budget_secs":600,"initial_delay_secs":5,"max_delay_secs":60})
            );
            assert_eq!(
                serde_json::to_value(&reloaded.model_rate_limit_retry).unwrap(),
                disk["model_rate_limit_retry"]
            );
        });
    }

    #[test]
    fn rpc_policy_field_remains_rejected() {
        // Confirm a valid policy is still rejected at both settings RPC boundaries.
        let valid_policy = serde_json::json!({"max_attempts": 7});
        assert!(
            serde_json::from_value::<deepseek_tui::config::RateLimitRetryPolicy>(
                valid_policy.clone()
            )
            .is_ok()
        );
        for policy in [valid_policy, serde_json::json!({"max_attempts": 0})] {
            let input = serde_json::json!({"model_rate_limit_retry": policy});
            assert!(serde_json::from_value::<GeneralSettingsPatch>(input.clone()).is_err());
            assert!(serde_json::from_value::<WebSettingsPatch>(input).is_err());
        }
        assert!(
            serde_json::from_value::<GeneralSettingsPatch>(serde_json::json!({"language":"ja"}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<WebSettingsPatch>(serde_json::json!({"memory_enabled":false}))
                .is_ok()
        );
    }

    #[test]
    fn model_sibling_alias_pointer_never_reads_overwrites_or_deletes_sibling_secret() {
        use crate::platform::credential_store::RecordingCredentialStore;

        crate::platform::test_support::with_temp_home("model-cross-record-pointer", || {
            let a_canonical = CredentialReference::for_model("m-a");
            let b_canonical = CredentialReference::for_model("m-b");
            let a_custom = CredentialReference {
                service: a_canonical.service.clone(),
                account: "legacy:model-a-custom-slot".to_string(),
                version: 1,
            };
            let b_unclaimed = CredentialReference {
                service: a_canonical.service.clone(),
                account: "legacy:model-b-unclaimed-slot".to_string(),
                version: 1,
            };

            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                let base = prefs.advanced.saved_models[0].clone();
                let row = |id: &str| {
                    let mut row = base.clone();
                    row.id = id.to_string();
                    row.name = id.to_string();
                    row.model = id.to_string();
                    row.base_url = format!("https://{id}.example.com/v1");
                    row.api_key = String::new();
                    row.auth_mode = None;
                    row.credential_ref = Some(CredentialReference::for_model(id));
                    row
                };
                prefs.advanced.saved_models = vec![row("m-a"), row("m-b"), row("m-c")];
                prefs.advanced.active_model_id = Some("m-c".to_string());
                Ok(())
            })
            .expect("seed base model prefs");

            let store = RecordingCredentialStore::new();
            for (reference, value) in [
                (&a_canonical, "sk-A-canonical"),
                (&a_custom, "sk-A-custom"),
                (&b_canonical, "sk-B-original"),
            ] {
                store.seed(
                    &format!("{}:{}", reference.service, reference.account),
                    value,
                );
            }

            let settings_path = crate::platform::paths::settings_path();
            let base_disk_text =
                std::fs::read_to_string(&settings_path).expect("read seeded settings.json");

            let b_aliased_options = [
                Some(a_canonical.clone()),
                Some(a_custom.clone()),
                Some(CredentialReference {
                    account: String::new(),
                    ..a_canonical.clone()
                }),
            ];
            for b_pointer in b_aliased_options {
                let mut value: serde_json::Value =
                    serde_json::from_str(&base_disk_text).expect("parse base settings JSON");
                let models = value["advanced"]["saved_models"]
                    .as_array_mut()
                    .expect("saved_models array");
                for row in models.iter_mut() {
                    let id = row["id"].as_str().unwrap_or_default().to_string();
                    if id == "m-a" {
                        row["credential_ref"] = serde_json::json!(&a_custom);
                    } else if id == "m-b" {
                        row["credential_ref"] = serde_json::json!(&b_pointer);
                    }
                }
                std::fs::write(
                    &settings_path,
                    serde_json::to_vec_pretty(&value).expect("encode settings JSON"),
                )
                .expect("write hand-edited settings.json");
                store
                    .set(&b_canonical, "sk-B-original")
                    .expect("reseed B's own slot for this round");

                // Load normalization (in-memory validation probe used by probes/CLI).
                let loaded = UserPrefs::load_for_validation().expect("settings load");
                let b_loaded = loaded.model_by_id("m-b").expect("B present");
                assert_eq!(
                    b_loaded.validated_credential_reference(),
                    Some(b_canonical.clone()),
                    "B's validated pointer must fall back to B's canonical ref"
                );
                // Read/probe lane must read B's secret, never A's.
                assert_eq!(
                    resolve_saved_model_key_with(&store, Some("m-b"))
                        .expect("probe key resolution"),
                    Some("sk-B-original".to_string()),
                    "B's read must not return A's secret"
                );

                // Replace lane on B must write B's canonical slot only.
                let mut b_edit = b_loaded.clone();
                b_edit.api_key = "sk-B-replaced".to_string();
                b_edit.credential_action = Some(CredentialEditAction::Replace);
                b_edit.auth_mode = None;
                save_model_inner(b_edit, Some(true), &store).expect("B Replace commits");
                assert_eq!(
                    store.get_authoritative(&b_canonical).unwrap().as_deref(),
                    Some("sk-B-replaced")
                );
                assert_eq!(
                    store.get_authoritative(&a_canonical).unwrap().as_deref(),
                    Some("sk-A-canonical")
                );
                assert_eq!(
                    store.get_authoritative(&a_custom).unwrap().as_deref(),
                    Some("sk-A-custom")
                );

                // Delete lane on B must delete B's slot only (re-seed B first).
                std::fs::write(
                    &settings_path,
                    serde_json::to_vec_pretty(&value).expect("encode settings JSON"),
                )
                .expect("restore B hand-edited settings");
                delete_model_inner("m-b", &store).expect("B Delete commits");
                assert_eq!(
                    store.get_authoritative(&a_canonical).unwrap().as_deref(),
                    Some("sk-A-canonical"),
                    "deleting B must never delete A's canonical secret"
                );
                assert_eq!(
                    store.get_authoritative(&a_custom).unwrap().as_deref(),
                    Some("sk-A-custom"),
                    "deleting B must never delete A's tracked custom secret"
                );
                let a_delete = format!("delete:{}:{}", a_canonical.service, a_canonical.account);
                let a_custom_delete = format!("delete:{}:{}", a_custom.service, a_custom.account);
                let a_custom_set = format!("set:{}:{}", a_custom.service, a_custom.account);
                assert!(
                    store.ops().iter().all(|op| op != &a_delete
                        && op != &a_custom_delete
                        && !op.starts_with(&a_custom_set)),
                    "no Replace/Delete op may target A's slots: {:?}",
                    store.ops()
                );
            }

            // Positive control: unclaimed noncanonical pointer still resolves on load and read.
            let mut unclaimed_value: serde_json::Value =
                serde_json::from_str(&base_disk_text).expect("parse base JSON");
            for row in unclaimed_value["advanced"]["saved_models"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
            {
                if row["id"].as_str() == Some("m-b") {
                    row["credential_ref"] = serde_json::json!(&b_unclaimed);
                }
            }
            store.seed(
                &format!("{}:{}", b_unclaimed.service, b_unclaimed.account),
                "sk-B-unclaimed-custom",
            );
            std::fs::write(
                &settings_path,
                serde_json::to_vec_pretty(&unclaimed_value).unwrap(),
            )
            .unwrap();
            let loaded = UserPrefs::load_for_validation().expect("settings load");
            assert_eq!(
                loaded
                    .model_by_id("m-b")
                    .and_then(|m| m.validated_credential_reference()),
                Some(b_unclaimed.clone())
            );
            assert_eq!(
                resolve_saved_model_key_with(&store, Some("m-b")).unwrap(),
                Some("sk-B-unclaimed-custom".to_string())
            );
        });
    }

    #[test]
    fn search_sibling_alias_pointer_never_overwrites_or_deletes_tavily_secret() {
        use crate::platform::credential_store::RecordingCredentialStore;

        crate::platform::test_support::with_temp_home("search-cross-record-pointer", || {
            let tavily = SearchProvider::Tavily;
            let bocha = SearchProvider::Bocha;
            let tavily_canonical = tavily.credential_reference();
            let bocha_canonical = bocha.credential_reference();
            let tavily_custom = CredentialReference {
                service: tavily_canonical.service.clone(),
                account: "legacy:search-tavily-custom".to_string(),
                version: 1,
            };
            let bocha_custom = CredentialReference {
                service: tavily_canonical.service.clone(),
                account: "legacy:search-bocha-custom".to_string(),
                version: 1,
            };

            UserPrefs::update_transaction(|prefs| {
                prefs.search.credentials = [
                    (
                        tavily,
                        SearchCredential {
                            credential_ref: Some(tavily_canonical.clone()),
                            credential_state: CredentialState::Configured,
                            has_secret: true,
                            ..Default::default()
                        },
                    ),
                    (
                        bocha,
                        SearchCredential {
                            credential_ref: Some(bocha_canonical.clone()),
                            credential_state: CredentialState::Configured,
                            has_secret: true,
                            ..Default::default()
                        },
                    ),
                ]
                .into_iter()
                .collect();
                Ok(())
            })
            .expect("seed search prefs");

            let store = RecordingCredentialStore::new();
            for (reference, value) in [
                (&tavily_canonical, "sk-tavily-canonical-secret"),
                (&tavily_custom, "sk-tavily-custom-secret"),
                (&bocha_canonical, "sk-bocha-old-secret"),
            ] {
                store.seed(
                    &format!("{}:{}", reference.service, reference.account),
                    value,
                );
            }

            let settings_path = crate::platform::paths::settings_path();
            let base_disk_text =
                std::fs::read_to_string(&settings_path).expect("read seeded settings.json");

            for bocha_pointer in [
                tavily_canonical.clone(),
                tavily_custom.clone(),
                CredentialReference {
                    account: String::new(),
                    ..tavily_canonical.clone()
                },
            ] {
                let mut value: serde_json::Value =
                    serde_json::from_str(&base_disk_text).expect("parse base settings");
                let credentials = value["search"]["credentials"]
                    .as_object_mut()
                    .expect("search.credentials object");
                let mut tavily_entry = credentials
                    .get("tavily")
                    .expect("tavily entry seeded")
                    .clone();
                tavily_entry["credential_ref"] = serde_json::json!(&tavily_custom);
                let mut bocha_entry = credentials
                    .get("bocha")
                    .expect("bocha entry seeded")
                    .clone();
                bocha_entry["credential_ref"] = serde_json::json!(&bocha_pointer);
                credentials.insert("tavily".into(), tavily_entry);
                credentials.insert("bocha".into(), bocha_entry);
                std::fs::write(&settings_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

                let loaded = UserPrefs::load_for_validation().expect("settings load");
                let bocha_loaded = &loaded.search.credentials[&bocha];
                assert_eq!(
                    bocha_loaded.stored_reference(bocha),
                    Some(bocha_canonical.clone()),
                    "Bocha's stored pointer must fall back to search:bocha"
                );
                assert_eq!(bocha_loaded.replace_reference(bocha), bocha_canonical);

                // Replace Bocha via the real GUI save lane.
                let mut incoming = loaded.search.clone();
                if let Some(credential) = incoming.credentials.get_mut(&bocha) {
                    credential.api_key = "sk-bocha-new-secret".to_string();
                    credential.credential_action = Some(CredentialEditAction::Replace);
                }
                persist_search_settings_inner(incoming, &store)
                    .expect("Bocha Replace save commits");
                assert_eq!(
                    store
                        .get_authoritative(&bocha_canonical)
                        .unwrap()
                        .as_deref(),
                    Some("sk-bocha-new-secret")
                );
                assert_eq!(
                    store
                        .get_authoritative(&tavily_canonical)
                        .unwrap()
                        .as_deref(),
                    Some("sk-tavily-canonical-secret"),
                    "Bocha Replace must not overwrite Tavily's canonical slot"
                );
                assert_eq!(
                    store.get_authoritative(&tavily_custom).unwrap().as_deref(),
                    Some("sk-tavily-custom-secret"),
                    "Bocha Replace must not overwrite Tavily's tracked custom slot"
                );

                // Delete Bocha via the real GUI save lane (restore aliased Bocha disk first).
                std::fs::write(&settings_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
                let mut delete_incoming = UserPrefs::load_for_validation()
                    .expect("settings load")
                    .search;
                if let Some(credential) = delete_incoming.credentials.get_mut(&bocha) {
                    credential.api_key = String::new();
                    credential.credential_action = Some(CredentialEditAction::Delete);
                }
                persist_search_settings_inner(delete_incoming, &store)
                    .expect("Bocha Delete save commits");
                assert_eq!(
                    store.get_authoritative(&bocha_canonical).unwrap(),
                    None,
                    "Bocha's own canonical slot is deleted by Bocha's Delete"
                );
                assert_eq!(
                    store
                        .get_authoritative(&tavily_canonical)
                        .unwrap()
                        .as_deref(),
                    Some("sk-tavily-canonical-secret")
                );
                assert_eq!(
                    store.get_authoritative(&tavily_custom).unwrap().as_deref(),
                    Some("sk-tavily-custom-secret")
                );
                let tavily_delete = format!(
                    "delete:{}:{}",
                    tavily_canonical.service, tavily_canonical.account
                );
                let tavily_custom_delete =
                    format!("delete:{}:{}", tavily_custom.service, tavily_custom.account);
                let tavily_set_prefix = format!(
                    "set:{}:{}",
                    tavily_canonical.service, tavily_canonical.account
                );
                assert!(store.ops().iter().all(|op| {
                    op != &tavily_delete
                        && op != &tavily_custom_delete
                        && !op.starts_with(&tavily_set_prefix)
                }));
            }

            // Positive control: unclaimed Bocha legacy noncanonical slot still resolves.
            let mut positive: serde_json::Value = serde_json::from_str(&base_disk_text).unwrap();
            let credentials = positive["search"]["credentials"].as_object_mut().unwrap();
            let mut bocha_entry = credentials.get("bocha").unwrap().clone();
            bocha_entry["credential_ref"] = serde_json::json!(&bocha_custom);
            credentials.insert("bocha".into(), bocha_entry);
            std::fs::write(
                &settings_path,
                serde_json::to_vec_pretty(&positive).unwrap(),
            )
            .unwrap();
            let loaded = UserPrefs::load_for_validation().expect("settings load");
            assert_eq!(
                loaded.search.credentials[&bocha].replace_reference(bocha),
                bocha_custom
            );
        });
    }
}
