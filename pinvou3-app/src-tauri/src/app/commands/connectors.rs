/// 连接器 / 包可见性 / 项目级 skills 开关共用的热刷收尾：重写在线会话组合目录
/// + 热刷工具白名单 + 热刷 execpolicy 规则集，并向远控端广播
/// `remote_control:tools_changed`（其它窗口/实例借此刷新开关状态）。
/// `pub(super)`: the builtin-plugin feature switch (commands::builtin) reuses
/// the same wrap-up.
pub(super) async fn refresh_tools_and_broadcast(
    app: &AppHandle,
    pool: &EnginePool,
) -> Result<(), String> {
    pool.refresh_live_sessions_skills().await;
    pool.refresh_disallowed_tools().await;
    // The ruleset delivery failure rides the command result (round-32 review
    // Jensen 5863866339 P2): a cancelled send means that engine resumes on
    // its OLD hard-deny rules, so the caller must surface it instead of
    // reporting success. The cross-window notice still fires below either
    // way — the toggles DID persist, other windows/instances must refresh
    // their switch state.
    let ruleset_result = pool
        .refresh_permission_rulesets()
        .await
        .map_err(|error| format!("refresh_permission_rulesets: {error:#}"));
    let payload = serde_json::json!({});
    let _ = app.emit("remote_control:tools_changed", payload.clone());
    crate::features::remote_control::forward_app_event(
        app,
        "remote_control:tools_changed",
        payload,
    );
    ruleset_result
}

/// pinvou3 工具开关(按会话类型 scope 持久):设置当前被关掉的连接器
/// (connector_ids = 市场工具 id)。落盘 → 推算成模型可见工具全名广播给所有在跑
/// 引擎 → 隐藏这些工具。空 = 全开。
/// 持久:用户关一次,该 scope 所有新对话/新窗口都继承,直到手动开回。
/// `scope` = "plain"(普通会话,缺省)或 "code"(原生代码会话);两个 scope 独立。
/// `toggled_ids` = 本次点击真正操作的 id(composer 一次切换传一个)。声明式
/// 意图:列表里没有、但被点名的 id 是一次显式「打开」,在同一把锁的事务里提交
/// 其认可的 standing connect grant 令牌,陈旧连接的失败补偿不再撤销用户的
/// 新裁决(composer 快照过期时落盘与点击一致、无行差可推断,意图必须随写
/// 携带)。缺省 None = 旧语义,不提交任何令牌。
#[tauri::command]
pub async fn set_disabled_connectors(
    connector_ids: Vec<String>,
    toggled_ids: Option<Vec<String>>,
    scope: Option<String>,
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<(), String> {
    let scope = parse_connector_scope(scope.as_deref())?;
    let toggled_ids = toggled_ids.unwrap_or_default();
    crate::features::marketplace::apply_disabled_connectors_for(scope, connector_ids, &toggled_ids)
        .await?;
    // 连接器禁用影响其 companion skills 的可见性（组合目录排除集变化）：
    // 重写在线会话组合目录 + 热刷工具白名单 + 热刷 CLI 硬拦截规则集（execpolicy）。
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(())
}

/// pinvou3 工具开关:读某 scope 被禁用的连接器 id 列表(前端启动时加载,初始化开关状态)。
/// `scope` = "plain"(缺省)或 "code"。
#[tauri::command]
pub async fn get_disabled_connectors(scope: Option<String>) -> Result<Vec<String>, String> {
    let scope = parse_connector_scope(scope.as_deref())?;
    // The read path tries the cross-process flock (#515) and degrades instead
    // of blocking, but it still takes the in-process scope mutex and does file
    // I/O; keep it off the executor thread (aligned with the write commands).
    tokio::task::spawn_blocking(move || {
        crate::features::marketplace::load_disabled_bundles_for(scope)
    })
    .await
    .map_err(|e| format!("get_disabled_connectors join: {e}"))
}

/// 商店「管理可见性」：写某 scope 被「不可见」的包 id 列表。控制 composer 列表显隐 +
/// 底座可用集（union 开关关+不可见）。与开关（set_disabled_connectors）正交。
#[tauri::command]
pub async fn set_bundle_visibility(
    bundle_ids: Vec<String>,
    scope: Option<String>,
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<(), String> {
    let scope = parse_connector_scope(scope.as_deref())?;
    // Builtin plugins cannot be hidden (docs/builtin-toolset-contract.md
    // §3.1 defense in depth): the write fails loudly instead of silently
    // filtering the id out.
    crate::features::marketplace::builtin::reject_builtin_ids(&bundle_ids)?;
    // The visibility write shares the fail-loud contract restored by round-19
    // MAJOR 1: a save failure propagates via `??` (the frontend rolls the
    // toggle back and alerts) instead of degrading to a log line.
    tokio::task::spawn_blocking(move || {
        crate::features::marketplace::save_hidden_bundles_for(scope, &bundle_ids)
    })
    .await
    .map_err(|e| format!("set_bundle_visibility join: {e}"))??;
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(())
}

/// 商店「管理可见性」：读某 scope 被「不可见」的包 id 列表（可见性预过滤，非开关）。
/// 缺省空 = 全可见。`scope` = "plain"(缺省)或 "code"。
#[tauri::command]
pub async fn get_bundle_visibility(scope: Option<String>) -> Result<Vec<String>, String> {
    let scope = parse_connector_scope(scope.as_deref())?;
    tokio::task::spawn_blocking(move || {
        crate::features::marketplace::load_hidden_bundles_for(scope)
    })
    .await
    .map_err(|e| format!("get_bundle_visibility join: {e}"))
}

/// Outcome of `enable_marketplace_packages` (round-11 m11): an explicit
/// shape replaces the previous `Ok(blocked)` overload where a non-empty Ok
/// doubled as "refused, nothing enabled, hot-refresh skipped" — an implicit
/// contract that held only because both JS callers checked the payload.
#[derive(serde::Serialize)]
pub struct EnablePackagesOutcome {
    /// The batch was applied and persisted with full per-id coverage (round-27
    /// m10: the hot refresh is gated on the domain `state_changed`, not this
    /// flag — a mixed batch or a hidden-only un-hide persists state while this
    /// reads false).
    pub enabled: bool,
    /// Non-empty = refused: these ids sit in the scope's **explicit** user
    /// switch state (install-default offs lift freely, round-11 B2); nothing
    /// was enabled and no hot-refresh ran. The caller must surface the ids.
    pub blocked: Vec<String>,
    /// Non-empty (round-13 m3) = requested ids that matched no entry in the
    /// DenyAll expansion — likely a concurrent install that had not committed
    /// when the expansion snapshotted, or an unknown id. Everything else in
    /// the batch may still have applied; the caller must not present the
    /// opt-in of these ids as done.
    ///
    /// State-space caveat (round-20 minor 2): only the uninitialized
    /// (expansion) arm can detect these. In an **initialized** scope an
    /// unknown id is treated as already-on and is NOT reported — both lists
    /// come back empty and `enabled` reads true while the id matched nothing.
    /// Fail-closed in effect (an uninstalled pack is off by default anyway);
    /// do not cite an empty `not_applied` as coverage evidence there.
    pub not_applied: Vec<String>,
}

// Round-16 minor 9: the IPC shape carries `enabled`; the domain shape
// (`features::marketplace::scope::EnablePackagesOutcome`) does not. The
// mapping lives in this single conversion so the two structs cannot drift:
// `enabled` is honest about coverage — a refused batch or any id that matched
// nothing (not_applied) means the batch did not fully apply, so it is not
// reported as a plain success; the caller surfaces blocked/not_applied. The
// initialized-arm caveat on `not_applied` applies here unchanged: an empty
// `not_applied` from an initialized scope is "no signal", not "coverage
// proven". The hot-refresh gate below uses the domain `state_changed` (round-26
// minor 1), not `enabled` — they are different predicates: a mixed batch and a
// hidden-only un-hide both change persisted state while `enabled` reads false.
impl From<crate::features::marketplace::scope::EnablePackagesOutcome> for EnablePackagesOutcome {
    fn from(value: crate::features::marketplace::scope::EnablePackagesOutcome) -> Self {
        let blocked = value.blocked;
        let not_applied = value.not_applied;
        Self {
            enabled: blocked.is_empty() && not_applied.is_empty(),
            blocked,
            not_applied,
        }
    }
}

/// Batch package enabling for user actions such as scene opt-in (review #455
/// R7-M3): the backend performs "read the currently effective disabled set →
/// remove package_ids → persist" inside a single
/// cross-process critical section (`file_lock::with_file_lock` on the scope
/// file); the frontend no longer does a whole-table
/// read-modify-write (a cross-IPC compound operation would overwrite a
/// concurrent composer toggle with a stale snapshot, and fail-open would
/// resurrect a package the user explicitly turned off). After persisting, it
/// hot-refreshes on the same path as `set_disabled_connectors`: rewrite
/// online session composite skills directories + the tool allowlist +
/// execpolicy rulesets — visible to sessions from the **next** conversation
/// turn (round-26 minor 1, aligning this wording with the engine-pool
/// hot-refresh doc; the refresh is not applied retroactively to an in-flight
/// turn).
#[tauri::command]
pub async fn enable_marketplace_packages(
    package_ids: Vec<String>,
    scope: Option<String>,
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<EnablePackagesOutcome, String> {
    let scope = parse_connector_scope(scope.as_deref())?;
    // The inner `?` is the persist failure (round-12 review): the command must
    // fail rather than report `enabled: true` for state that never reached
    // disk — the frontend renders its failure notice from the rejected invoke.
    let domain_outcome = tokio::task::spawn_blocking(move || {
        crate::features::marketplace::scope::enable_packages_in_scope(scope, &package_ids)
    })
    .await
    .map_err(|e| format!("enable_marketplace_packages join: {e}"))??;
    let state_changed = domain_outcome.state_changed;
    let outcome: EnablePackagesOutcome = domain_outcome.into();
    // Round-26 minor 1 (review #455): the refresh gate is "did the persisted
    // state actually change", not the IPC `enabled` coverage flag. A mixed
    // batch (some ids applied+persisted, some `not_applied`) and a
    // hidden-only un-hide (the hidden-set leg persists a visibility change
    // with every id `not_applied`) both leave live sessions with stale
    // allowlists if the refresh is skipped. `enabled` stays false for those
    // — it honestly reports partial coverage — but the refresh must run.
    // Round-24 minor 11's underlying point stands for the truly-inert case:
    // a refused batch and a not_applied-only batch change nothing, so the
    // full hot refresh stays skipped there (state_changed is false).
    if state_changed {
        // Identical finalization to the other switch writers (round-16 minor
        // 9: previously re-inlined the same seven statements). Skipped only
        // when the batch was refused (round-10 Major 2) and no state changed.
        refresh_tools_and_broadcast(&app, pool.inner()).await?;
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// 技能开关（按会话类型 scope 独立持久，skill 双 scope 治理）
// ---------------------------------------------------------------------------

/// 项目级 skills 开关（默认关，§2.4）。开启后绑项目的 code 会话组合目录额外
/// 包含项目 `.agents/skills` 等目录——项目内文本是 prompt-injection 面，前端
/// 在开启路径展示注入风险警告。
#[tauri::command]
pub async fn set_project_skills_enabled(
    enabled: bool,
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<(), String> {
    // The write path takes the cross-process file lock (#515) and can block
    // on flock until the peer process releases it; keep it off the executor
    // (aligned with set_disabled_connectors / set_bundle_visibility).
    tokio::task::spawn_blocking(move || {
        crate::features::marketplace::scope::set_project_skills_enabled(enabled)
    })
    .await
    .map_err(|e| format!("set_project_skills_enabled join: {e}"))??;
    // The toggle affects code-session composed catalogs: rewrite the online
    // session composed catalogs, hot-refresh the load_skill hidden check and the
    // execpolicy rule set (project-level skills rejoin the deny/allow sets), and
    // broadcast the tool change (other windows/instances refresh their toggle
    // state from it). A write failure was propagated by the `?` above, so this
    // never broadcasts success for state that did not persist.
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(())
}

/// 项目级 skills 开关状态（默认关）。
#[tauri::command]
pub async fn get_project_skills_enabled() -> Result<bool, String> {
    tokio::task::spawn_blocking(crate::features::marketplace::scope::project_skills_enabled)
        .await
        .map_err(|e| format!("get_project_skills_enabled join: {e}"))
}

/// 解析前端传入的 scope:缺省/空 = plain;已注册模式名(`SessionMode` 的
/// kebab-case,当前 "plain"/"code")显式对应;其余未识别的非空字符串返回错误
/// (前端笔误直接报错,不静默回退 plain)。前端协议字符串不变。
fn parse_connector_scope(
    scope: Option<&str>,
) -> Result<crate::features::marketplace::ConnectorScope, String> {
    use crate::core::session_mode::SessionMode;
    match scope {
        Some(s) if !s.trim().is_empty() => SessionMode::from_scope_str(s)
            .ok_or_else(|| format!("未知的连接器 scope '{s}'，仅支持 \"plain\"(缺省)或 \"code\"")),
        _ => Ok(SessionMode::Plain),
    }
}

use crate::features::connectors::{
    connector_cli as connector_cli_domain, dingtalk as dingtalk_domain, feishu as feishu_domain,
    ima as ima_domain, tmeet as tmeet_domain, wecom as wecom_domain,
};
use connector_cli_domain::*;
use serde_json::Value;

/// 连接/断开后的技能门控刷新 + execpolicy 规则集热刷（二轮评审 M-6：connect 路径
/// 规则集不热刷会让在跑引擎对刚连接连接器的技能脚本/CLI 拦截过期）。
#[tauri::command]
pub async fn refresh_connector_auth_gates(
    app: AppHandle,
    pool: tauri::State<'_, crate::features::assistant::engine_pool::EnginePool>,
) -> Result<ConnectorAuthGateRefresh, String> {
    // Round-9 review P2: the backfill materializes skill dirs, so a session
    // composed BEFORE the connector connected must get the rewrite too — the
    // send path's ensure only rebuilds an ABSENT dir. Full wrap-up (live
    // sessions + disallowed + rulesets + cross-window broadcast), same as the
    // manual enable's write path below.
    //
    // The wrap-up must run on the ERROR path too: the aggregate always runs
    // every connector's gate to completion and reports only the first error,
    // so a failed gate does not undo a sibling's already-persisted grant +
    // materialization — an early `?` here would leave a running conversation
    // with its pre-refresh catalog/rules while that connector is live and
    // enabled. The aggregate verdict is still returned verbatim: this
    // projects persisted state, it does not soften the failure.
    let result = connector_cli_domain::refresh_connector_auth_gates().await;
    // Round-5 review minor: a ruleset/tools refresh failure used to `?` over
    // the already-computed gates verdict — the persisted-state projection the
    // comment above promises verbatim was silently replaced by the refresh
    // error. Both signals now survive: the gates verdict stays the command's
    // answer, and the refresh failure is attached (or carried alone when the
    // verdict itself succeeded).
    match refresh_tools_and_broadcast(&app, pool.inner()).await {
        Ok(()) => Ok(result?),
        Err(refresh_error) => match result {
            // The verdict is unusable here — the refresh failure surfaces instead.
            Ok(_) => Err(refresh_error),
            Err(gates_error) => Err(format!(
                "{gates_error}；此外技能/规则集热刷也失败: {refresh_error}"
            )),
        },
    }
}

async_command_passthrough!(feishu_domain, feishu_ensure_cli() -> Result<Value, String>);
async_command_passthrough!(
    feishu_domain,
    feishu_connect_begin(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(
    feishu_domain,
    feishu_cancel(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(feishu_domain, feishu_logout() -> Result<Value, String>);
/// Post-connect/disconnect skill-gating funnel: the domain layer writes or
/// deletes skill files per `show`, and with show=true syncs every scope's
/// disabled set → hot-reloads the execpolicy rulesets (review round five M-6:
/// a pure forwarder that skips the ruleset refresh leaves running engines'
/// CLI hard-deny stale = fail-open). Mirrors the hot-reload pattern of
/// `ima_connect`.
#[tauri::command]
pub async fn feishu_apply_skills(
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<Value, String> {
    // Round-9 review P2: connect enables skills, so an already-composed
    // session must receive them — the send path's ensure only rebuilds an
    // ABSENT dir, and the composer notify refreshes the menu only. Full
    // wrap-up (live sessions + disallowed + rulesets + broadcast), the same
    // delivery step the manual enable runs. The wrap-up must run on the
    // ERROR path too (round-11 review P2): the commit-stage failure class
    // (and the lost/pending-replacement reliance declines) returns Err AFTER
    // materialized files and standing grant/ledger state persist — the
    // connector remains enabled — so an early `?` would leave existing
    // sessions with their pre-connect catalogs/rules. This projects the
    // persisted state; the error verdict is returned verbatim below.
    let result = feishu_domain::feishu_apply_skills().await;
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(result?)
}
async_command_passthrough!(feishu_domain, feishu_skills_state() -> Result<Value, String>);

async_command_passthrough!(wecom_domain, wecom_ensure_cli() -> Result<Value, String>);
async_command_passthrough!(
    wecom_domain,
    wecom_connect_begin(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(
    wecom_domain,
    wecom_cancel(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(wecom_domain, wecom_logout() -> Result<Value, String>);
/// 同 `feishu_apply_skills`（五轮评审 M-6）：技能落盘/禁用集同步后热刷
/// execpolicy 规则集。
#[tauri::command]
pub async fn wecom_apply_skills(
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<Value, String> {
    let result = wecom_domain::wecom_apply_skills().await;
    // Round-9 review P2: connect enables skills, so an already-composed
    // session must receive them — the send path's ensure only rebuilds an
    // ABSENT dir, and the composer notify refreshes the menu only. Full
    // wrap-up (live sessions + disallowed + rulesets + broadcast), the same
    // delivery step the manual enable runs. The wrap-up must run on the
    // ERROR path too (round-11 review P2): the commit-stage failure class
    // (and the lost/pending-replacement reliance declines) returns Err AFTER
    // materialized files and standing grant/ledger state persist — the
    // connector remains enabled — so an early `?` would leave existing
    // sessions with their pre-connect catalogs/rules. This projects the
    // persisted state; the error verdict is returned verbatim below.
        let result = wecom_domain::wecom_apply_skills().await;
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(result?)
}
async_command_passthrough!(wecom_domain, wecom_skills_state() -> Result<Value, String>);

async_command_passthrough!(dingtalk_domain, dingtalk_ensure_cli() -> Result<Value, String>);
async_command_passthrough!(
    dingtalk_domain,
    dingtalk_connect_begin(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(
    dingtalk_domain,
    dingtalk_cancel(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(dingtalk_domain, dingtalk_logout() -> Result<Value, String>);
/// 同 `feishu_apply_skills`（五轮评审 M-6）：技能落盘/禁用集同步后热刷
/// execpolicy 规则集。
#[tauri::command]
pub async fn dingtalk_apply_skills(
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<Value, String> {
    let result = dingtalk_domain::dingtalk_apply_skills().await;
    // Round-9 review P2: connect enables skills, so an already-composed
    // session must receive them — the send path's ensure only rebuilds an
    // ABSENT dir, and the composer notify refreshes the menu only. Full
    // wrap-up (live sessions + disallowed + rulesets + broadcast), the same
    // delivery step the manual enable runs. The wrap-up must run on the
    // ERROR path too (round-11 review P2): the commit-stage failure class
    // (and the lost/pending-replacement reliance declines) returns Err AFTER
    // materialized files and standing grant/ledger state persist — the
    // connector remains enabled — so an early `?` would leave existing
    // sessions with their pre-connect catalogs/rules. This projects the
    // persisted state; the error verdict is returned verbatim below.
        let result = dingtalk_domain::dingtalk_apply_skills().await;
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(result?)
}
async_command_passthrough!(dingtalk_domain, dingtalk_skills_state() -> Result<Value, String>);

async_command_passthrough!(tmeet_domain, tmeet_ensure_cli() -> Result<Value, String>);
async_command_passthrough!(
    tmeet_domain,
    tmeet_connect_begin(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(
    tmeet_domain,
    tmeet_cancel(app: AppHandle) -> Result<Value, String>
);
async_command_passthrough!(tmeet_domain, tmeet_logout() -> Result<Value, String>);
/// 同 `feishu_apply_skills`（五轮评审 M-6）：技能落盘/禁用集同步后热刷
/// execpolicy 规则集。
#[tauri::command]
pub async fn tmeet_apply_skills(
    app: AppHandle,
    pool: State<'_, EnginePool>,
) -> Result<Value, String> {
    let result = tmeet_domain::tmeet_apply_skills().await;
    // Round-9 review P2: connect enables skills, so an already-composed
    // session must receive them — the send path's ensure only rebuilds an
    // ABSENT dir, and the composer notify refreshes the menu only. Full
    // wrap-up (live sessions + disallowed + rulesets + broadcast), the same
    // delivery step the manual enable runs. The wrap-up must run on the
    // ERROR path too (round-11 review P2): the commit-stage failure class
    // (and the lost/pending-replacement reliance declines) returns Err AFTER
    // materialized files and standing grant/ledger state persist — the
    // connector remains enabled — so an early `?` would leave existing
    // sessions with their pre-connect catalogs/rules. This projects the
    // persisted state; the error verdict is returned verbatim below.
        let result = tmeet_domain::tmeet_apply_skills().await;
    refresh_tools_and_broadcast(&app, pool.inner()).await?;
    Ok(result?)
}
async_command_passthrough!(tmeet_domain, tmeet_skills_state() -> Result<Value, String>);

/// A successful ima connect installs the companion skill `ima-skills` (the
/// domain layer lands it on disk) → rewrites the online-session composition
/// dirs (the skill dual-scope governance event-driven moment) + hot-refreshes
/// the execpolicy rulesets (skill-script deny rules change with the dirs;
/// M-6a). Failures split in two: a domain-layer
/// credential/pre-install failure means the skill never landed and no
/// rewrite was due; a **consent-gate refusal** (deny-first
/// semantics) means the gate ran before any credential write or content
/// landed — the command returns `Err` with **nothing landed** (no
/// credential, no skill dir, no record), so skipping this function's
/// rewrite is harmless.
// The disallowed hot-refresh is required since the native-tool ownership gate:
// the freshly installed package flips `ima_openapi` from denied to admitted
// for DenyAll scopes' explicit-enable path, and online engines must see it.
#[tauri::command]
pub async fn ima_connect(
    client_id: String,
    api_key: String,
    pool: State<'_, EnginePool>,
) -> Result<Value, String> {
    let result = ima_domain::ima_connect(client_id, api_key).await?;
    pool.refresh_live_sessions_skills().await;
    pool.refresh_disallowed_tools().await;
    pool.refresh_permission_rulesets()
        .await
        .map_err(|error| format!("refresh_permission_rulesets: {error:#}"))?;
    Ok(result)
}

/// ima 退出会卸载配套技能 ima-skills（domain 层落盘）→ 重写在线会话组合目录 +
/// 热刷 execpolicy 规则集（同上，M-6a）。
// Uninstall must also revoke the native tool in live engines: after logout the
// package no longer backs `ima_openapi`, so the ownership gate denies it and
// the refresh pushes the reshaped deny list before the next turn.
#[tauri::command]
pub async fn ima_logout(pool: State<'_, EnginePool>) -> Result<Value, String> {
    let result = ima_domain::ima_logout().await?;
    pool.refresh_live_sessions_skills().await;
    pool.refresh_disallowed_tools().await;
    pool.refresh_permission_rulesets()
        .await
        .map_err(|error| format!("refresh_permission_rulesets: {error:#}"))?;
    Ok(result)
}
use super::prelude::*;

#[cfg(test)]
mod tests {
    use super::parse_connector_scope;
    use crate::features::marketplace::ConnectorScope;

    #[test]
    fn parse_connector_scope_defaults_to_plain() {
        assert_eq!(parse_connector_scope(None).unwrap(), ConnectorScope::Plain);
        assert_eq!(
            parse_connector_scope(Some("")).unwrap(),
            ConnectorScope::Plain
        );
        assert_eq!(
            parse_connector_scope(Some("plain")).unwrap(),
            ConnectorScope::Plain
        );
    }

    #[test]
    fn parse_connector_scope_accepts_code() {
        assert_eq!(
            parse_connector_scope(Some("code")).unwrap(),
            ConnectorScope::Code
        );
    }

    #[test]
    fn parse_connector_scope_rejects_unknown_values() {
        let err = parse_connector_scope(Some("cdoe")).unwrap_err();
        assert!(err.contains("cdoe"), "错误应回显原始输入: {err}");
        assert!(parse_connector_scope(Some("CODE")).is_err());
        assert!(parse_connector_scope(Some("global")).is_err());
    }
}
