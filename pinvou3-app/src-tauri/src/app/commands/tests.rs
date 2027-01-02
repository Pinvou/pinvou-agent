// Command-layer tests borrow platform::paths::tests::ENV_LOCK (a std Mutex) to serialize global env; cargo test runs on multiple threads, but env-writing tests are serialized by the mutex, and within a current_thread runtime holding the lock across await has no reentrant path, so it cannot deadlock.
// architecture-guard: allow-target-cfg -- artifact 调用链回归需用 Windows 独占句柄模拟 ReplaceFileW 1177 布局

use super::prelude::*;
use super::{
    artifacts::*, attachments::*, interaction::*, knowledge::*, marketplace::*, personas::*,
    sessions::*, voice::*,
};
use crate::platform::filesystem::tests::{remove_dir_link, try_link_dir, try_link_file};
use crate::platform::path_policy::validate_user_path;
use std::path::Path;

#[test]
fn generic_file_staging_preserves_the_gui_image_wrapper_contract() {
    let source_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let source = source_dir.path().join("source.png");
    std::fs::write(&source, b"image bytes").unwrap();
    let generic = stage_file_in_workspace(
        source.to_str().unwrap(),
        "generic.png",
        workspace.path(),
        "attachments",
    )
    .unwrap();
    let image = stage_file_in_workspace(
        source.to_str().unwrap(),
        "wrapper.png",
        workspace.path(),
        "attachments",
    )
    .unwrap();
    assert_eq!(generic, "attachments/generic.png");
    assert_eq!(image, "attachments/wrapper.png");
    assert_eq!(
        std::fs::read(workspace.path().join(generic)).unwrap(),
        b"image bytes"
    );
    assert_eq!(
        std::fs::read(workspace.path().join(image)).unwrap(),
        b"image bytes"
    );
}

#[test]
fn failed_generic_file_copy_removes_the_reserved_partial() {
    let source_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let source = source_dir.path().join("source.txt");
    std::fs::write(&source, b"private bytes").unwrap();

    let staged = stage_file_in_workspace_with_copier(
        source.to_str().unwrap(),
        "partial.txt",
        workspace.path(),
        "attachments",
        |_source, destination| {
            use std::io::Write;

            destination.write_all(b"partial")?;
            Err(std::io::Error::other("injected copy failure"))
        },
    );

    assert_eq!(staged, None);
    assert!(!workspace.path().join("attachments/partial.txt").exists());
}

#[test]
fn marketplace_auth_status_matrix() {
    use deepseek_tui::mcp::oauth::McpAuthStatus;

    // (installed, oauth_required, mcp_configured, auth_status) → (status, token_present)
    let cases: [(bool, bool, bool, Option<McpAuthStatus>, &str, bool); 7] = [
        // OAuth tools: a completed OAuth login means connected with a token;
        // any other login state stays auth-pending
        (
            true,
            true,
            true,
            Some(McpAuthStatus::OAuth),
            "connected",
            true,
        ),
        (
            true,
            true,
            true,
            Some(McpAuthStatus::NotLoggedIn),
            "config_installed_auth_pending",
            false,
        ),
        (
            true,
            true,
            true,
            Some(McpAuthStatus::Unsupported),
            "config_installed_auth_pending",
            false,
        ),
        (
            true,
            true,
            true,
            Some(McpAuthStatus::BearerToken),
            "config_installed_auth_pending",
            false,
        ),
        // OAuth tool without MCP configuration: auth still pending
        (
            true,
            true,
            false,
            Some(McpAuthStatus::OAuth),
            "auth_pending",
            false,
        ),
        // Non-OAuth tools: installed means connected; not installed means not_installed
        (true, false, false, None, "connected", false),
        (false, false, false, None, "not_installed", false),
    ];
    for (installed, oauth_required, mcp_configured, auth_status, want_status, want_token) in cases {
        let (status, _, token_present) =
            marketplace_auth_status_fields(installed, oauth_required, mcp_configured, auth_status);
        assert_eq!(
            status, want_status,
            "inputs: installed={installed} oauth={oauth_required} mcp={mcp_configured} auth={auth_status:?}"
        );
        assert_eq!(token_present, want_token, "token_present for {want_status}");
    }
}

#[test]
fn marketplace_oauth_messages_are_connector_neutral() {
    let (_, connected_message, connected_token) = marketplace_auth_status_fields(
        true,
        true,
        true,
        Some(deepseek_tui::mcp::oauth::McpAuthStatus::OAuth),
    );
    assert!(connected_token);
    assert!(!connected_message.contains("元典"));

    let (_, pending_message, pending_token) =
        marketplace_auth_status_fields(true, true, true, None);
    assert!(!pending_token);
    assert!(!pending_message.contains("元典"));

    let error_result = marketplace_oauth_error_result(
        "canva_mcp".to_string(),
        anyhow::anyhow!("oauth provider rejected authorization"),
    );
    assert_eq!(error_result.status, "provider_error");
    assert!(!error_result.message.contains("元典"));
}

fn write_json(path: &Path, value: serde_json::Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
}

/// Writes the yuandian-mcp fixture pack. `validate_on_install` enables the
/// install's validation leg (it then fails fast on the unparsable URL); the
/// OAuth tests pass `false` — an explicit `false` and the absent key are the
/// same parsed state (`types.rs` plain bool field).
fn write_test_marketplace_files(
    server_name: &str,
    mcp_server: serde_json::Value,
    validate_on_install: bool,
) {
    let manifest = serde_json::json!({
        "id": "yuandian-mcp",
        "name": "华宇元典法律数据",
        "description": "test",
        "version": "1.0.0",
        "icon": "BookOpen",
        "category": "kb",
        "validate_on_install": validate_on_install,
        "mcp_tools": [],
        "command": "",
        "args": [],
        "servers": [{
            "name": server_name,
            "url": mcp_server.get("url").and_then(|v| v.as_str()).unwrap_or("not-a-url"),
            "scopes": ["legal"],
            "oauth": { "client_id": "test-client" }
        }]
    });
    write_json(
        &crate::features::marketplace::mcp_catalog::package_mcp_dir("yuandian-mcp")
            .join("manifest.json"),
        manifest,
    );
    write_json(
        &crate::platform::paths::pinvou3_home()
            .join("marketplace")
            .join("installed.json"),
        serde_json::json!(["yuandian-mcp"]),
    );
    write_json(
        &crate::platform::paths::mcp_config_path(),
        serde_json::json!({ "servers": { server_name: mcp_server } }),
    );
}

fn test_oauth_store_key(server_name: &str, url: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    let mut payload = Vec::with_capacity(server_name.len() + url.len() + 1);
    payload.extend_from_slice(server_name.as_bytes());
    payload.push(0);
    payload.extend_from_slice(url.as_bytes());
    let digest = Sha256::digest(&payload);
    format!("mcp_oauth_{}", URL_SAFE_NO_PAD.encode(digest))
}

fn set_test_oauth_token(server_name: &str, url: &str, value: &str) -> String {
    let key = test_oauth_store_key(server_name, url);
    codewhale_secrets::Secrets::auto_detect()
        .set(&key, value)
        .unwrap();
    key
}

fn delete_test_oauth_token_key(key: &str) {
    let _ = codewhale_secrets::Secrets::auto_detect().delete(key);
}

fn test_oauth_token_exists(key: &str) -> bool {
    codewhale_secrets::Secrets::auto_detect()
        .get(key)
        .unwrap()
        .is_some()
}

#[test]
fn marketplace_auth_status_does_not_treat_missing_or_corrupt_token_as_connected() {
    crate::platform::test_support::with_temp_home("oauth-status", || {
        let server_name = "yuandian-mcp-status-test";
        let url = "not-a-url";
        write_test_marketplace_files(
            server_name,
            serde_json::json!({
                "url": url,
                "scopes": ["legal"],
                "oauth": { "client_id": "test-client" }
            }),
            false,
        );

        // The env lock is held by with_temp_home for the whole block_on, so
        // the await still runs under the serialized env (see the file-top note).
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let missing = get_marketplace_tool_auth_status("yuandian-mcp".to_string())
                    .await
                    .unwrap();
                let key = set_test_oauth_token(server_name, url, "not-json");
                let corrupt = get_marketplace_tool_auth_status("yuandian-mcp".to_string())
                    .await
                    .unwrap();
                delete_test_oauth_token_key(&key);
                for (phase, snapshot) in [("missing", &missing), ("corrupt", &corrupt)] {
                    assert!(
                        snapshot.installed && snapshot.oauth_required && snapshot.mcp_configured,
                        "{phase}: fixture precondition"
                    );
                    assert!(
                        !snapshot.oauth_token_present,
                        "{phase} token must not read as connected"
                    );
                    assert_eq!(snapshot.status, "config_installed_auth_pending", "{phase}");
                }
            });
    });
}

#[tokio::test]
async fn forkguard_marketplace_oauth_replacement_waits_for_previous_flow() {
    let coordinator = MarketplaceOAuthLoginCoordinator::default();
    let first = coordinator.register("yuandian-mcp", "request-1").await;
    let second = coordinator.register("yuandian-mcp", "request-2").await;

    assert!(
        first.cancellation_token.is_cancelled(),
        "registering a replacement must cancel the older OAuth flow"
    );
    assert!(
        coordinator.is_current("yuandian-mcp", "request-2").await,
        "the replacement must own the tool slot"
    );

    coordinator
        .finish("yuandian-mcp", "request-1", first.completion_sender)
        .await;
    wait_for_oauth_completion(
        second
            .previous_completion
            .expect("replacement should wait for the previous flow"),
    )
    .await;

    assert!(!second.cancellation_token.is_cancelled());
    coordinator
        .finish("yuandian-mcp", "request-2", second.completion_sender)
        .await;
    assert!(!coordinator.is_current("yuandian-mcp", "request-2").await);
}

#[tokio::test]
async fn forkguard_marketplace_oauth_cancel_waits_until_flow_finishes() {
    let coordinator = std::sync::Arc::new(MarketplaceOAuthLoginCoordinator::default());
    let registration = coordinator.register("yuandian-mcp", "request-1").await;
    let cancellation_token = registration.cancellation_token.clone();
    let cancel_coordinator = std::sync::Arc::clone(&coordinator);
    let cancel_task =
        tokio::spawn(async move { cancel_coordinator.cancel("yuandian-mcp", "request-1").await });
    tokio::task::yield_now().await;

    assert!(cancellation_token.is_cancelled());
    assert!(
        !cancel_task.is_finished(),
        "cancel must not return before the OAuth future has stopped"
    );

    coordinator
        .finish("yuandian-mcp", "request-1", registration.completion_sender)
        .await;
    assert!(cancel_task.await.unwrap());
    let newer = coordinator.register("yuandian-mcp", "request-2").await;
    assert!(
        !coordinator.cancel("yuandian-mcp", "stale-request").await,
        "a stale request id must not cancel a newer flow"
    );
    assert!(!newer.cancellation_token.is_cancelled());
    coordinator
        .finish("yuandian-mcp", "request-2", newer.completion_sender)
        .await;
}

#[tokio::test]
async fn forkguard_marketplace_oauth_remembers_cancel_before_register() {
    let coordinator = MarketplaceOAuthLoginCoordinator::default();
    assert!(
        coordinator
            .cancel("yuandian-mcp", "request-before-register")
            .await
    );

    let registration = coordinator
        .register("yuandian-mcp", "request-before-register")
        .await;
    assert!(
        registration.cancellation_token.is_cancelled(),
        "a fast UI cancel must stop an OAuth command even if it registers later"
    );
    coordinator
        .finish(
            "yuandian-mcp",
            "request-before-register",
            registration.completion_sender,
        )
        .await;
}

#[test]
fn uninstall_marketplace_tool_deletes_oauth_token_before_mcp_config() {
    crate::platform::test_support::with_temp_home("oauth-uninstall", || {
        let server_name = "yuandian-mcp-uninstall-test";
        let url = "not-a-url";
        write_test_marketplace_files(
            server_name,
            serde_json::json!({
                "url": url,
                "scopes": ["legal"],
                "oauth": { "client_id": "test-client" }
            }),
            false,
        );
        let key = set_test_oauth_token(server_name, url, "not-json");
        assert!(test_oauth_token_exists(&key));

        uninstall_marketplace_tool_sync("yuandian-mcp").unwrap();

        assert!(!test_oauth_token_exists(&key));
        assert!(
            !crate::features::marketplace::MarketplaceManager::new()
                .installed_ids()
                .contains(&"yuandian-mcp".to_string())
        );
        let mcp_content =
            std::fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap();
        let mcp: serde_json::Value = serde_json::from_str(&mcp_content).unwrap();
        assert!(mcp["servers"].get(server_name).is_none());
    });
}

#[test]
fn uninstall_marketplace_tool_aborts_if_oauth_token_delete_fails() {
    crate::platform::test_support::with_temp_home("oauth-uninstall-error", || {
        let server_name = "yuandian-mcp-uninstall-error-test";
        // The omitted "url" key is load-bearing: the fixture manifest then
        // falls back to "not-a-url" while mcp.json carries no url at all.
        write_test_marketplace_files(
            server_name,
            serde_json::json!({
                "scopes": ["legal"],
                "oauth": { "client_id": "test-client" }
            }),
            false,
        );

        let err = uninstall_marketplace_tool_sync("yuandian-mcp").unwrap_err();
        assert!(err.contains("删除 MCP OAuth token 失败"));
        assert!(
            crate::features::marketplace::MarketplaceManager::new()
                .installed_ids()
                .contains(&"yuandian-mcp".to_string())
        );
        let mcp_content =
            std::fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap();
        let mcp: serde_json::Value = serde_json::from_str(&mcp_content).unwrap();
        assert!(mcp["servers"].get(server_name).is_some());
    });
}

/// Vacuous uninstall guard, both channels (the skill channel got the same
/// guard as the tool channel): deny-first registers the
/// consent entry before the install record lands, so a mid-install id has
/// an entry but no record. An id with no install record and nothing on disk
/// uninstalls nothing, so both sync cores must leave every deny entry alone
/// — stripping there would remove the deny-first consent entry a concurrent
/// same-id install just registered (its install record lands after the
/// gate) and re-enable the tool/skill as it lands.
#[test]
fn vacuous_uninstall_keeps_fresh_consent_entries() {
    use crate::features::marketplace::ConnectorScope;
    use crate::features::marketplace::scope::{
        load_disabled_bundles_for, save_disabled_bundles_for,
    };

    // Shared RAII temp-home helper: a failing assertion unwinds past a
    // straight-line env restore, which would leave PINVOU3_HOME pointed at a
    // deleted temp dir and cascade unrelated failures.
    crate::platform::test_support::with_temp_home("vacuous-uninstall-consent", || {
        let both_ids = &[
            "gate-race-probe".to_string(),
            "gate-race-skill-probe".to_string(),
        ];
        save_disabled_bundles_for(ConnectorScope::Code, both_ids).unwrap();
        save_disabled_bundles_for(ConnectorScope::Plain, both_ids).unwrap();

        uninstall_marketplace_tool_sync("gate-race-probe").unwrap();
        uninstall_marketplace_skill_sync("gate-race-skill-probe").unwrap();

        for scope in [ConnectorScope::Code, ConnectorScope::Plain] {
            assert!(
                load_disabled_bundles_for(scope).contains(&"gate-race-probe".to_string()),
                "a vacuous uninstall (nothing installed) must not strip the deny-first entry a concurrent install just registered ({scope:?})"
            );
            assert!(
                load_disabled_bundles_for(scope).contains(&"gate-race-skill-probe".to_string()),
                "a vacuous skill uninstall (nothing installed) must not strip the deny-first entry a concurrent install just registered ({scope:?})"
            );
        }
    });
}

/// The by-hand skill-uninstall lane must refuse a
/// name that belongs to a live claimant pack (companion claim or physical
/// nesting) — deleting it would remove the claimant's materialized dir and
/// strip the claimant's own consent rows, re-enabling its still-installed
/// MCP server in initialized scopes. Standalone names resolve to themselves
/// and uninstall as before (positive control).
#[test]
fn uninstall_refuses_a_claimed_companion_name() {
    use crate::features::marketplace::ConnectorScope;
    use crate::features::marketplace::scope::save_disabled_bundles_for;
    use crate::platform::paths;

    crate::platform::test_support::with_temp_home("claimant-uninstall-refusal", || {
        let nested = paths::bundles_root()
            .join("claimant-pkg")
            .join("skills")
            .join("weather");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("SKILL.md"), "---\nname: weather\n---\n# w").unwrap();
        // An initialized scope row for the CLAIMANT, so the assert below
        // proves the refusal happened before any strip ran.
        save_disabled_bundles_for(ConnectorScope::Code, &["claimant-pkg".to_string()]).unwrap();

        let error = uninstall_marketplace_skill_sync("weather").unwrap_err();
        assert!(
            error.contains("claimant-pkg"),
            "the refusal must name the live claimant pack: {error}"
        );
        assert!(
            nested.join("SKILL.md").is_file(),
            "the claimant's materialized dir must survive the refused uninstall"
        );
        assert!(
            crate::features::marketplace::scope::load_disabled_bundles_for(ConnectorScope::Code)
                .contains(&"claimant-pkg".to_string()),
            "the claimant's consent row must be untouched"
        );

        // Positive control: with the physical claim gone the name resolves
        // to itself and the by-hand lane proceeds (vacuous uninstall, no
        // record → the entry-keeping Ok).
        std::fs::remove_dir_all(nested).unwrap();
        uninstall_marketplace_skill_sync("weather").unwrap();
    });
}

#[test]
fn standalone_tencent_docs_preset_deny_entry_excludes_the_materialized_dir() {
    use crate::features::assistant::skill_materialization as sm;
    use crate::features::marketplace::ConnectorScope;
    use crate::features::marketplace::scope::{
        save_disabled_bundles_for, sync_deny_all_scopes_after_install,
    };

    // End-to-end pin: the vendored preset's
    // marketplace id (tencent-docs-skill) differs from its on-disk directory
    // (tencent-docs). Deny-first gate first (nothing installed yet, so the
    // registration is fresh), then the standalone install lands the directory.
    crate::platform::test_support::with_temp_home("tencent-docs-alias-admission", || {
        // An initialized (empty) Code deny set, so admission reads the explicit
        // entry list instead of the uninitialized scope's full-deny default
        // (which would mask a broken owner claim).
        save_disabled_bundles_for(ConnectorScope::Code, &[]).unwrap();
        sync_deny_all_scopes_after_install("tencent-docs-skill").unwrap();
        crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new()
            .install("tencent-docs-skill")
            .unwrap();

        assert!(
            sm::disabled_skill_names_for(ConnectorScope::Code).contains("tencent-docs"),
            "the deny entry stored under the marketplace id must exclude the preset's materialized directory"
        );
    });
}

#[test]
fn standalone_preset_install_never_folds_package_ids_on_save_or_remove() {
    use crate::features::marketplace::ConnectorScope;
    use crate::features::marketplace::scope::{
        load_disabled_bundles_for, remove_bundle_from_disabled_scopes, save_disabled_bundles_for,
    };

    // Negative half: the
    // preset-id alias lives ONLY on the admission side. Save/remove
    // normalization must not fold the MCP package id "tencent-docs" onto the
    // preset id "tencent-docs-skill" once the preset is materialized — a
    // forward fold would rewrite one package's consent entry into the other's
    // vocabulary and let a tool uninstall clear the wrong entry.
    crate::platform::test_support::with_temp_home("tencent-docs-alias-no-forward-fold", || {
        crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new()
            .install("tencent-docs-skill")
            .unwrap();

        save_disabled_bundles_for(ConnectorScope::Code, &["tencent-docs".to_string()]).unwrap();
        assert_eq!(
            load_disabled_bundles_for(ConnectorScope::Code),
            vec!["tencent-docs".to_string()],
            "the MCP package id must be stored verbatim, never folded to the preset id"
        );

        remove_bundle_from_disabled_scopes("tencent-docs").unwrap();
        assert!(
            load_disabled_bundles_for(ConnectorScope::Code).is_empty(),
            "removing the MCP package id must clear exactly that entry"
        );
    });
}

/// All callers probe the same throwaway session; hardcode it so call sites
/// read as a plain "path inside the session artifact dir" factory.
fn session_artifact_path(name: &str) -> std::path::PathBuf {
    let dir = crate::platform::paths::session_artifacts_dir("s1");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// File names directly under `dir` containing any of `needles` — the
/// leftover-scan the atomic-write tests assert against.
fn temp_file_leftovers(dir: &Path, needles: &[&str]) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            needles.iter().any(|needle| name.contains(needle))
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn direct_skill_install_uninstall_scope_state_roundtrip() {
    use crate::features::assistant::skill_materialization as sm;
    use crate::features::marketplace::ConnectorScope;
    use crate::features::marketplace::scope::{
        load_disabled_bundles_for, save_disabled_bundles_for,
    };

    crate::platform::test_support::with_temp_home("skill-reinstall", || {
        // 用户关闭 visualizer（包开关统一落 disabled_bundles.json）→
        // 组合目录计算排除该技能。
        save_disabled_bundles_for(ConnectorScope::Plain, &["visualizer".to_string()]).unwrap();
        install_marketplace_skill_sync("visualizer").unwrap();
        assert!(
            !sm::enabled_skills_for(ConnectorScope::Plain, None)
                .iter()
                .any(|(n, _)| n == "visualizer"),
            "安装后仍受用户关闭状态约束（plain scope 禁用集）"
        );
        // code scope 未初始化时新装技能默认全禁，初始化后自动加入 code 禁用集。
        assert!(
            load_disabled_bundles_for(ConnectorScope::Code)
                .iter()
                .any(|id| id == "visualizer")
        );

        uninstall_marketplace_skill_sync("visualizer").unwrap();
        // Uninstall clears the pack's residue from both scope disabled sets (same semantics as connectors).
        assert!(
            !load_disabled_bundles_for(ConnectorScope::Plain)
                .iter()
                .any(|id| id == "visualizer"),
            "卸载应从禁用集清除残留 id"
        );
        install_marketplace_skill_sync("visualizer").unwrap();
        // With every mode DenyAll (tool switches default-off), a reinstall counts
        // as a fresh install: initialized scopes keep it off by default until the
        // user explicitly enables it (matching the connectors' fresh-install
        // default-off semantics).
        assert!(
            crate::features::marketplace::load_disabled_bundles_for(ConnectorScope::Plain)
                .iter()
                .any(|id| id == "visualizer"),
            "after reinstall the plain scope is disabled by default (DenyAll convergence semantics)"
        );
    });
}

/// companion 联动契约：MCP manifest 的 companion_skills 声明真实存在（预置技能可装），
/// 命令层「装 MCP → 遍历装 companion 技能」的联动路径在临时 home 下可闭环。
/// 覆盖 gongwen→government-writing（异名配对）与 pptx→pptx（同名配对）。
#[test]
fn mcp_install_links_companion_skills() {
    crate::platform::test_support::with_temp_home("companion-link", || {
        let mgr = crate::features::marketplace::MarketplaceManager::new();
        let skill_mgr =
            crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new();
        for (mcp_id, skill_id) in [("gongwen", "government-writing"), ("pptx", "pptx")] {
            let companions = mgr.companion_skills(mcp_id);
            assert!(
                companions.contains(&skill_id.to_string()),
                "{mcp_id} 应声明 companion 技能 {skill_id}"
            );
            // 复刻命令层联动路径：装 MCP 后遍历装 companion 技能（技能增强，失败只记日志）
            for sid in &companions {
                skill_mgr.install(sid).unwrap();
            }
            assert!(
                skill_mgr
                    .list_skills()
                    .iter()
                    .any(|s| s.id == skill_id && s.installed),
                "{skill_id} 应随 {mcp_id} 安装落盘"
            );
            skill_mgr.uninstall(skill_id).unwrap();
        }
    });
}

/// 卸载回归：MCP 已装时 companion 技能落盘在 `bundles/<pkg>/skills/`（条件认领，
/// `skill_owner_package` 以包本体安装态判定归属）。本测试锁定的是**物理扫描
/// 删除路径**（技能卸载按实际物理位置找包目录副本并删除），而非直接证明调用
/// 顺序——顺序依赖的正确性由该扫描路径在认领仍有效时能找到副本来体现
/// （gongwen 先卸 → government-writing 删不掉的回归）。
#[test]
fn mcp_uninstall_removes_companion_skills_from_package_dir() {
    crate::platform::test_support::with_temp_home("companion-unlink", || {
        let mgr = crate::features::marketplace::MarketplaceManager::new();
        let skill_mgr =
            crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new();
        // 复刻命令层安装路径的**安装态**而不跑真实 install 管线（`mgr.install`
        // 会真实执行 pip install python-docx，邻测 mcp_install_links_companion_skills
        // 因此也不调它）：条件认领（bundle_installed）只查 BundleStore 记录。
        crate::features::marketplace::store::plant_installed_record(
            "gongwen",
            crate::features::marketplace::store::BundleSource::Preset,
        );
        for sid in mgr.companion_skills("gongwen") {
            skill_mgr.install(&sid).unwrap();
        }
        let skill_dir = crate::platform::paths::bundles_root()
            .join("gongwen")
            .join("skills")
            .join("government-writing");
        assert!(skill_dir.is_dir(), "companion 技能应随包装入包目录");
        for scope in [
            crate::features::marketplace::ConnectorScope::Plain,
            crate::features::marketplace::ConnectorScope::Code,
        ] {
            crate::features::marketplace::save_disabled_bundles_for(
                scope,
                &["government-writing".to_string()],
            )
            .unwrap();
            crate::features::marketplace::save_hidden_bundles_for(
                scope,
                &["government-writing".to_string()],
            )
            .unwrap();
            assert_eq!(
                crate::features::marketplace::load_disabled_bundles_for(scope),
                vec!["gongwen".to_string()]
            );
            assert_eq!(
                crate::features::marketplace::load_hidden_bundles_for(scope),
                vec!["gongwen".to_string()]
            );
        }

        uninstall_marketplace_tool_sync("gongwen").unwrap();

        assert!(
            !skill_dir.exists(),
            "卸 MCP 后 companion 技能目录不得残留（顺序依赖回归）"
        );
        assert!(
            !skill_mgr
                .list_skills()
                .iter()
                .any(|s| s.id == "government-writing" && s.installed),
            "卸 MCP 后 companion 技能不得仍为已装态"
        );
        for scope in [
            crate::features::marketplace::ConnectorScope::Plain,
            crate::features::marketplace::ConnectorScope::Code,
        ] {
            assert!(
                crate::features::marketplace::load_disabled_bundles_for(scope).is_empty(),
                "卸载成功后 companion/package 禁用 scope 必须清理"
            );
            assert!(
                crate::features::marketplace::load_hidden_bundles_for(scope).is_empty(),
                "卸载成功后 companion/package 隐藏 scope 必须清理"
            );
        }
    });
}

/// Claim-flip guard (safety-relevant): if the companion skill cannot be
/// deleted, the MCP uninstall must abort and leave the MCP record in place.
/// Read-time scope normalization maps skill id -> package id one-way; removing
/// the MCP record after a failed companion delete would flip the claim back to
/// the skill name, orphaning the stored package-level disabled/hidden entries
/// and re-materializing a user-disabled skill into sessions. The scope entries
/// must also stay untouched while the skill is still installed.
#[test]
fn mcp_uninstall_aborts_when_companion_uninstall_fails() {
    crate::platform::test_support::with_temp_home("companion-abort", || {
        // gongwen installed (store record drives the conditional claim).
        crate::features::marketplace::store::plant_installed_record(
            "gongwen",
            crate::features::marketplace::store::BundleSource::Preset,
        );
        // Failure injection without platform-specific permission tricks: the
        // companion exists only as an *unmarked* legacy flat dir, which skill
        // uninstall refuses to delete ("非市场安装" protection).
        let legacy = crate::platform::paths::bundle_skills_dir().join("government-writing");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("SKILL.md"),
            "---\nname: government-writing\n---\n",
        )
        .unwrap();
        // The package-level disable entry (normalized to the package id while the
        // claim holds) must survive the abort.
        crate::features::marketplace::save_disabled_bundles(&["government-writing".to_string()]);

        let err = uninstall_marketplace_tool_sync("gongwen").unwrap_err();
        assert!(
            err.contains("government-writing"),
            "中止错误应点名失败的配套技能，实际: {err}"
        );
        assert!(
            crate::features::marketplace::store::BundleStore::new()
                .get("gongwen")
                .unwrap()
                .is_some(),
            "companion 卸载失败时 MCP 记录必须保留（认领不得翻转）"
        );
        assert!(legacy.join("SKILL.md").is_file(), "保护对象目录不得被动");
        assert_eq!(
            crate::features::marketplace::load_disabled_bundles(),
            vec!["gongwen".to_string()],
            "companion 卸载失败时禁用集条目不得清除（仍在装的技能不得被重新启用）"
        );
    });
}

#[test]
fn file_url_from_path_encodes_local_artifact_paths() {
    let tmp = std::env::temp_dir().join(format!("pinvou3 file-url test {}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let path = tmp.join("中文 page.html");
    std::fs::write(&path, "<!doctype html>").unwrap();

    let canon = std::fs::canonicalize(&path).unwrap();
    let url = crate::platform::os::file_url_from_path(&canon).unwrap();
    let text = url.as_str();

    assert!(text.starts_with("file://"), "unexpected file URL: {text}");
    assert!(
        !text.contains('\\'),
        "file URL must not contain backslashes: {text}"
    );
    assert!(
        text.contains("%20"),
        "spaces should be percent-encoded: {text}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn write_artifact_text_allows_markdown_extensions() {
    // `.markdown` is a parameterized companion to the `.md` allowed path; both
    // extensions go through the same loop.
    for (tag, ext) in [
        ("pinvou3-md-write-test", "md"),
        ("pinvou3-markdown-write-test", "markdown"),
    ] {
        crate::platform::test_support::with_temp_home(tag, || {
            let md = session_artifact_path(&format!("note.{ext}"));
            std::fs::write(&md, "# Old\n").unwrap();

            write_artifact_text_impl(md.to_str().unwrap(), "# New\n\nBody").unwrap();

            assert_eq!(std::fs::read_to_string(&md).unwrap(), "# New\n\nBody");
        });
    }
}

#[test]
fn write_artifact_text_blocks_non_markdown() {
    crate::platform::test_support::with_temp_home("pinvou3-non-md-write-test", || {
        let txt = session_artifact_path("note.txt");
        std::fs::write(&txt, "old").unwrap();

        let err = write_artifact_text_impl(txt.to_str().unwrap(), "new").unwrap_err();

        assert!(err.contains("only markdown artifacts"));
        assert_eq!(std::fs::read_to_string(&txt).unwrap(), "old");
    });
}

#[test]
fn write_artifact_text_blocks_markdown_outside_session_storage() {
    crate::platform::test_support::with_temp_home("pinvou3-md-outside-session-test", || {
        let outside =
            std::env::temp_dir().join(format!("pinvou3-md-outside-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        let md = outside.join("note.md");
        std::fs::write(&md, "old").unwrap();

        let err = write_artifact_text_impl(md.to_str().unwrap(), "new").unwrap_err();

        assert!(err.contains("outside session storage"));
        assert_eq!(std::fs::read_to_string(&md).unwrap(), "old");
        let _ = std::fs::remove_dir_all(&outside);
    });
}

#[test]
fn write_artifact_text_blocks_sensitive_path() {
    let tmp = std::env::temp_dir().join(format!(
        "pinvou3-sensitive-md-write-test-{}",
        std::process::id()
    ));
    let sensitive_dir = tmp.join(".ssh");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&sensitive_dir).unwrap();
    let md = sensitive_dir.join("note.md");
    std::fs::write(&md, "old").unwrap();

    let err = write_artifact_text_impl(md.to_str().unwrap(), "new").unwrap_err();

    assert!(err.contains("sensitive component"));
    assert_eq!(std::fs::read_to_string(&md).unwrap(), "old");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn write_artifact_text_requires_existing_file() {
    let tmp = std::env::temp_dir().join(format!(
        "pinvou3-missing-md-write-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let md = tmp.join("missing.md");

    let err = write_artifact_text_impl(md.to_str().unwrap(), "new").unwrap_err();

    assert!(err.contains("not a file"));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn write_artifact_text_blocks_directory_target() {
    crate::platform::test_support::with_temp_home("pinvou3-md-dir-write-test", || {
        let md_dir = session_artifact_path("note.md");
        std::fs::create_dir_all(&md_dir).unwrap();

        let err = write_artifact_text_impl(md_dir.to_str().unwrap(), "new").unwrap_err();

        assert!(err.contains("not a file"));
        assert!(md_dir.is_dir());
    });
}

#[test]
fn write_artifact_text_blocks_oversized_content() {
    crate::platform::test_support::with_temp_home("pinvou3-md-large-write-test", || {
        let md = session_artifact_path("note.md");
        std::fs::write(&md, "old").unwrap();
        let content = "x".repeat(MAX_EDITABLE_MARKDOWN_BYTES + 1);

        let err = write_artifact_text_impl(md.to_str().unwrap(), &content).unwrap_err();

        assert!(err.contains("too large"));
        assert_eq!(std::fs::read_to_string(&md).unwrap(), "old");
    });
}

#[test]
fn write_artifact_text_preserves_utf8_content() {
    crate::platform::test_support::with_temp_home("pinvou3-md-utf8-write-test", || {
        let md = session_artifact_path("note.md");
        std::fs::write(&md, "old").unwrap();
        let content = "# 标题\n\n| 名称 | 状态 |\n| --- | --- |\n| Alpha | 进行中 |\n\n```text\n保留中文\n```";

        write_artifact_text_impl(md.to_str().unwrap(), content).unwrap();

        assert_eq!(std::fs::read_to_string(&md).unwrap(), content);
    });
}

#[test]
fn write_artifact_text_cleans_backup_file_after_success() {
    crate::platform::test_support::with_temp_home("pinvou3-md-backup-clean-test", || {
        let md = session_artifact_path("note.md");
        std::fs::write(&md, "old").unwrap();

        write_artifact_text_impl(md.to_str().unwrap(), "new").unwrap();

        let leftovers = temp_file_leftovers(md.parent().unwrap(), &[".bak-"]);
        assert!(
            leftovers.is_empty(),
            "backup files left behind: {leftovers:?}"
        );
        assert_eq!(std::fs::read_to_string(&md).unwrap(), "new");
    });
}

#[test]
fn write_artifact_text_cleans_temp_file_on_error() {
    let tmp = std::env::temp_dir().join(format!(
        "pinvou3-temp-clean-write-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let md = tmp.join("note.md");
    std::fs::create_dir_all(&md).unwrap();

    super::artifacts::atomic_write_utf8_unlocked_with(
        &md,
        "new",
        crate::platform::filesystem::replace_file_atomically,
    )
    .unwrap_err();

    let leftovers = temp_file_leftovers(&tmp, &[".tmp-"]);
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn artifact_public_read_prefers_newer_cross_pid_backup_group() {
    let root =
        std::env::temp_dir().join(format!("pinvou3-artifact-cross-pid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("note.md");
    let older_temp = root.join(".note.md.tmp-9001-100");
    let newer_temp = root.join(".note.md.tmp-12-300");
    let newer_backup = root.join(".note.md.bak-12-300");
    std::fs::write(&older_temp, "uncommitted older temp").unwrap();
    std::fs::write(&newer_temp, "uncommitted newer replacement").unwrap();
    std::fs::write(&newer_backup, "authoritative backup").unwrap();

    let restored = read_artifact_text_impl(target.to_str().unwrap()).unwrap();

    assert_eq!(restored, "authoritative backup");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), restored);
    assert!(!older_temp.exists());
    assert!(!newer_temp.exists());
    assert!(!newer_backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn artifact_public_read_uses_metadata_when_tokens_are_not_parseable() {
    let root = std::env::temp_dir().join(format!(
        "pinvou3-artifact-token-fallback-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("note.md");
    let older_backup = root.join(".note.md.bak-invalid-old");
    let newer_backup = root.join(".note.md.bak-invalid-new");
    std::fs::write(&older_backup, "older authority").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&newer_backup, "newer authority").unwrap();

    assert_eq!(
        read_artifact_text_impl(target.to_str().unwrap()).unwrap(),
        "newer authority"
    );
    assert!(!older_backup.exists());
    assert!(!newer_backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn artifact_read_recovers_an_occupied_1177_layout_after_release() {
    use std::cell::RefCell;
    use std::os::windows::fs::OpenOptionsExt as _;

    crate::platform::test_support::with_temp_home("pinvou3-artifact-1177-recovery", || {
        let md = session_artifact_path("note.md");
        std::fs::write(&md, "old").unwrap();
        let occupied = RefCell::new(None);

        let error = atomic_write_utf8_unlocked_with(&md, "new", |replacement, target, backup| {
            crate::platform::filesystem::replace_file_atomically_with(
                replacement,
                target,
                backup,
                |target, _, backup| {
                    std::fs::rename(target, backup)?;
                    *occupied.borrow_mut() = Some(
                        std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0)
                            .open(backup)?,
                    );
                    Err(std::io::Error::from_raw_os_error(1177))
                },
            )
        })
        .unwrap_err();

        assert!(error.to_string().contains("RecoveryRequired"));
        assert!(!md.exists());
        let leftovers_while_occupied =
            temp_file_leftovers(md.parent().unwrap(), &[".tmp-", ".bak-"]);
        assert_eq!(leftovers_while_occupied.len(), 2);

        drop(occupied.borrow_mut().take());
        assert_eq!(
            read_artifact_text_impl(md.to_str().unwrap()).unwrap(),
            "old"
        );
        let leftovers_after_recovery =
            temp_file_leftovers(md.parent().unwrap(), &[".tmp-", ".bak-"]);
        assert!(leftovers_after_recovery.is_empty());
    });
}

#[cfg(windows)]
#[test]
fn artifact_writes_never_expose_partial_utf8_to_concurrent_readers() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    crate::platform::test_support::with_temp_home("pinvou3-artifact-concurrent-read", || {
        let md = session_artifact_path("note.md");
        let old = "a".repeat(32 * 1024);
        let new = "b".repeat(32 * 1024);
        std::fs::write(&md, &old).unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let reader_running = Arc::clone(&running);
        let reader_path = md.clone();
        let old_for_reader = old.clone();
        let new_for_reader = new.clone();
        let reader = std::thread::spawn(move || {
            // Bound the loop so a writer panic cannot leave the reader spinning
            // forever and hang the test runner.
            let mut spins = 0;
            while reader_running.load(Ordering::Acquire) && spins < 1_000_000 {
                spins += 1;
                if let Ok(value) = std::fs::read_to_string(&reader_path) {
                    assert!(value == old_for_reader || value == new_for_reader);
                }
            }
        });

        for index in 0..16 {
            let content = if index % 2 == 0 { &new } else { &old };
            write_artifact_text_impl(md.to_str().unwrap(), content).unwrap();
        }
        running.store(false, Ordering::Release);
        reader.join().unwrap();
    });
}

/// accept_plan 切 Yolo 后注入的执行指令必须裹住方案全文 + 带"立即执行"信号——
/// 否则切了模式但 AI 收到一句空指令,不知道要执行什么(切了白切)。
#[test]
fn accept_plan_instruction_embeds_full_plan() {
    let plan = "1. 建目录\n2. 写 index.html\n3. 起本地服务器";
    let msg = accept_plan_instruction(plan);
    assert!(msg.contains(plan), "注入指令丢了方案全文");
    assert!(msg.contains("立即开始执行"), "缺少明确执行信号");
}

/// 挂集时 Self-RAG 引导:含知识集名 + 必调 kb_search + 按需 kb_open_source + 禁止二进制
/// canonical read/bash 展开 + 无依据说不知道;空名兜底。
#[test]
fn agentic_guide_mentions_collection_and_kb_search() {
    let g = build_kb_agentic_guide(&["硬件资料".to_string(), "团队规范".to_string()]);
    assert!(g.contains("《硬件资料》"));
    assert!(g.contains("kb_search"));
    assert!(g.contains("kb_open_source"));
    // kb_search/kb_open_source are deferred by default; the guide must teach
    // the tool_search activation step or it names a first-turn-absent tool.
    assert!(g.contains("`tool_search` 激活"));
    assert!(g.contains("不要对 XLSX/"));
    assert!(g.contains("绝不凭记忆编造"));
    assert!(g.contains("《团队规范》"));
    assert!(build_kb_agentic_guide(&[]).contains("《知识集》"));
}

#[test]
fn parses_local_asr_output_shapes() {
    // (stdout, stderr, expected transcript) — plain text, timestamped lines,
    // numeric-only speech, JSON objects/arrays, SRT indexes and log noise.
    for (stdout, stderr, want) in [
        ("hello from voice\n", "", Some("hello from voice")),
        (
            "[0-.5] Hello\n[.5-1] .\n[1-1.5] World\n",
            "",
            Some("Hello. World"),
        ),
        ("123\n", "", Some("123")),
        ("123\n100%\n", "100/100%\n12:34:56\n", Some("123")),
        ("100%\n", "", None),
        ("１２３\n", "", Some("１２３")),
        (r#"{"text":"123"}"#, "", Some("123")),
        ("", "100/100%\n100\n12:34:56\n", None),
        (
            "{\"timestamp\":0,\"text\":\"hello\"}\n{\"timestamp\":1,\"text\":\"world\"}\n",
            "",
            Some("hello world"),
        ),
        ("1\n00:00:03,000 --> 00:00:04,000\n", "", None),
        (
            "[INFO] loading\n['hello from voice']\n",
            "",
            Some("hello from voice"),
        ),
    ] {
        assert_eq!(
            parse_local_asr_text(stdout, stderr),
            want.map(str::to_string),
            "stdout={stdout:?} stderr={stderr:?}"
        );
    }

    assert_eq!(
        parse_local_asr_text("hello world\n", "4\n"),
        Some("hello world".to_string()),
        "a lone numeric stderr line must not shadow a plain stdout result"
    );
    assert_eq!(
        parse_local_asr_text("", "4\n"),
        Some("4".to_string()),
        "numeric-only speech on a clean stderr stream remains valid"
    );
    assert!(
        parse_local_asr_text("...\n", "[INFO] loading\n").is_none(),
        "punctuation and log output must not become a transcript"
    );
}

// Moved here from voice.rs: `has_explicit_asr_cli_fallback` now reuses the
// platform probe's variable list (`features::voice::has_asr_cli_override`),
// so this helper has no production caller left; the test below keeps pinning
// its "any non-empty value counts as configured" semantics.
fn has_nonempty_asr_cli_config(values: &[Option<&str>]) -> bool {
    values
        .iter()
        .flatten()
        .any(|value| !value.trim().is_empty())
}

#[test]
fn explicit_asr_cli_fallback_accepts_all_supported_env_names() {
    assert!(!has_nonempty_asr_cli_config(&[None, None, None]));
    assert!(!has_nonempty_asr_cli_config(&[Some(""), Some(" \t"), None]));
    for (slot, cli) in ["/tmp/pinvou-asr", "/tmp/deepspeech2", "/tmp/paddlespeech"]
        .into_iter()
        .enumerate()
    {
        let mut env: [Option<&str>; 3] = [None, None, None];
        env[slot] = Some(cli);
        assert!(
            has_nonempty_asr_cli_config(&env),
            "a nonempty cli in env slot {slot} must count as configured"
        );
    }
}

#[test]
fn local_asr_env_points_wrapper_to_resolved_model_path() {
    let root = std::env::temp_dir().join(format!("pinvou3 local asr env {}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let model = root.join("sensevoice-small-q8.gguf");
    std::fs::write(&model, b"model").unwrap();

    let mut command = std::process::Command::new("pinvou-asr");
    apply_local_asr_model_env(&mut command, Some(model.clone()));
    let configured = command
        .get_envs()
        .find(|(key, _)| *key == std::ffi::OsStr::new("PINVOU3_SENSEVOICE_MODEL"))
        .and_then(|(_, value)| value);

    assert_eq!(configured, Some(model.as_os_str()));
    let _ = std::fs::remove_dir_all(&root);
}

/// present_artifact 漂工具名失败时,成品卡兜底用 write_file 的相对 path
/// (如 `snake-game.html`),点 Open 必须先按 session workspace 解析成绝对路径,
/// 否则 `validate_user_path` 直接拒「path must be absolute」。
#[test]
fn resolve_artifact_path_relative_joins_active_workspace() {
    // Round-12 review: this used a fixed `/tmp/pinvou3-resolve-test`, which
    // collides across parallel test binaries and leaked the env value after
    // the test. Unique dir + restore-on-drop like the other env tests.
    crate::platform::test_support::with_temp_home("resolve-artifact", || {
        let store = SessionStore::boot().expect("boot");

        // 无 active session 且无显式 session → 相对路径原样返回(行为同旧版)
        assert_eq!(
            resolve_artifact_path("snake-game.html", None, &store).expect("no active workspace"),
            "snake-game.html"
        );

        // 有 active session、无显式 session → 回退 active 的 workspace
        store.set_active(Some("sess-1".into()));
        let want = crate::platform::paths::session_workspace_dir("sess-1")
            .join("snake-game.html")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            resolve_artifact_path("snake-game.html", None, &store).expect("active workspace"),
            want
        );

        // 显式 session **优先**于 active:卡片自带 session 才能跨会话切换稳定解析
        // (active 停在切走时去的会话也不影响)。这是本次跨 session「打不开」的修复点。
        let want_explicit = crate::platform::paths::session_workspace_dir("sess-owner")
            .join("snake-game.html")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            resolve_artifact_path("snake-game.html", Some("sess-owner"), &store)
                .expect("explicit workspace"),
            want_explicit
        );

        // 绝对路径原样返回,无视 session(present_artifact 成功 / 产物面板给的已是绝对)
        let absolute = std::env::current_dir().unwrap().join("artifact-test.html");
        let absolute = absolute.to_string_lossy().to_string();
        assert_eq!(
            resolve_artifact_path(&absolute, Some("sess-owner"), &store)
                .expect("absolute artifact"),
            absolute
        );
    });
}

#[test]
fn scheduled_attachment_staging_and_artifact_resolution_use_task_workspace() {
    use crate::features::sessions::{ScheduledRunMode, ScheduledRunProfile};

    crate::platform::test_support::with_temp_home("scheduled-workspace", || {
        let root = crate::platform::paths::pinvou3_home();
        let scheduled_root = root.join("scheduled");
        let source = root.join("source.png");
        std::fs::write(&source, b"\x89PNG\r\n\x1a\nfake-bytes").expect("image source");
        let store =
            SessionStore::boot_with_scheduled_root(scheduled_root.clone()).expect("session store");
        let scheduled = store
            .create_scheduled_run(ScheduledRunProfile {
                task_id: "workspace-task".to_string(),
                model: "scheduled-model".to_string(),
                model_id: None,
                workspace: root.join("ignored-task-workspace"),
                mode: ScheduledRunMode::Agent,
                allow_shell: false,
                trust_mode: false,
                auto_approve: false,
            })
            .expect("scheduled session");
        // transcript 覆盖类命令仍拒绝 scheduled 会话(引擎独占持久化)。
        let manage_error =
            ensure_chat_session(&store, &scheduled.metadata.id, "save_session_artifacts")
                .expect_err("scheduled runs must reject UI transcript overwrites");
        assert!(manage_error.contains("scheduled-run sessions are managed from Scheduled"));
        let locked = store
            .ledger_root(&scheduled.metadata.id)
            .expect("locked scheduled workspace");
        // 每次运行对话独立，同一 automation 共享自己的工作间；输入路径不会生效。
        assert_eq!(
            locked,
            scheduled_root.join("workspace-task").join("workspace")
        );
        std::fs::create_dir_all(&locked).expect("session workspace");
        let staged_dir = format!(
            ".pinvou3/scheduled-attachments/{}/attachments",
            scheduled.metadata.id
        );
        let prompt = build_message_with_attachments_in_dir(
            "inspect".to_string(),
            vec![crate::features::files::file_ingest::ingest(&source)],
            &locked,
            &staged_dir,
            false,
        );

        let staged_relative = format!("{staged_dir}/source.png");
        let large_text_relative = format!("{staged_dir}/big.txt");
        let large_text_prompt = build_message_with_attachments_in_dir(
            "inspect all".to_string(),
            vec![mk_attachment("text", "big.log", 9_000, 50_000)],
            &locked,
            &staged_dir,
            false,
        );
        let report = locked.join("report.md");
        std::fs::write(&report, "scheduled result").expect("scheduled workspace artifact");

        assert!(locked.join(&staged_relative).exists());
        assert!(prompt.contains(&staged_relative));
        assert!(locked.join(&large_text_relative).exists());
        assert!(large_text_prompt.contains(&large_text_relative));
        assert!(
            list_workspace_files_for_session(&scheduled.metadata.id, &store)
                .expect("scan scheduled workspace")
                .contains(&report.to_string_lossy().into_owned()),
            "workspace reconciliation must scan the configured execution workspace"
        );
        assert_eq!(
            resolve_artifact_path("report.md", Some(&scheduled.metadata.id), &store)
                .expect("scheduled artifact workspace"),
            locked.join("report.md").to_string_lossy().into_owned()
        );

        drop(store);
    });
}

/// 定时运行会话按 SessionKind 分发后，重命名/置顶/归档复用 Session 元数据
/// (rename_session / set_session_pinned / set_session_archived 的真实后端路径)，
/// 而删除仍然只能走 automation 联动，不允许把 sched-* 当普通会话直删。
#[test]
fn scheduled_session_metadata_dispatch_supports_rename_pin_archive() {
    use crate::features::sessions::{ScheduledRunMode, ScheduledRunProfile};

    crate::platform::test_support::with_temp_home("scheduled-metadata", || {
        let root = crate::platform::paths::pinvou3_home();
        let store =
            SessionStore::boot_with_scheduled_root(root.join("scheduled")).expect("session store");
        let scheduled = store
            .create_scheduled_run(ScheduledRunProfile {
                task_id: "metadata-task".to_string(),
                model: "scheduled-model".to_string(),
                model_id: None,
                workspace: root.join("ignored"),
                mode: ScheduledRunMode::Yolo,
                allow_shell: false,
                trust_mode: true,
                auto_approve: true,
            })
            .expect("scheduled session");
        let id = scheduled.metadata.id.clone();
        assert!(matches!(
            store.session_kind(&id),
            Ok(SessionKind::ScheduledRun)
        ));

        // rename_session 路径：set_title 对 scheduled 会话生效并落盘。
        store
            .set_title(&id, "重命名后的定时运行".to_string())
            .expect("rename");
        assert_eq!(
            store.load(&id).expect("reload").metadata.title,
            "重命名后的定时运行"
        );

        // set_session_pinned 路径：共用置顶表。
        store.set_pinned(&id, true).expect("pin");
        assert!(store.is_pinned(&id));
        assert!(store.pinned_at(&id).is_some());

        // set_session_archived 路径：共用收起表,且归档列表能列出 sched-* 会话。
        store.set_hidden(&id, true).expect("archive");
        assert!(store.is_hidden(&id));
        assert!(
            store
                .list_scheduled()
                .expect("list scheduled")
                .iter()
                .any(|metadata| metadata.id == id)
        );
        // 收起会强制取消置顶(与普通会话一致)。
        assert!(!store.is_pinned(&id));
        store.set_hidden(&id, false).expect("restore");
        assert!(!store.is_hidden(&id));

        // 删除不允许绕过 automation 联动直删。
        let delete_error = store
            .delete(&id)
            .expect_err("scheduled sessions must not be deleted as ordinary chats");
        assert!(
            delete_error
                .to_string()
                .contains("deleted through their automation")
        );

        drop(store);
    });
}

#[test]
fn ordinary_ledger_root_behavior_is_unchanged() {
    crate::platform::test_support::with_temp_home("ordinary-ledger", || {
        let root = crate::platform::paths::pinvou3_home();
        let store = SessionStore::boot().expect("session store");
        let chat = store
            .create_new(
                "chat-model".to_string(),
                None,
                root.join("legacy-metadata-workspace"),
            )
            .expect("ordinary chat");
        let expected = crate::platform::paths::session_workspace_dir(&chat.metadata.id);

        assert_eq!(
            store
                .ledger_root(&chat.metadata.id)
                .expect("ordinary ledger root"),
            expected
        );
        assert_eq!(
            resolve_artifact_path("report.md", Some(&chat.metadata.id), &store)
                .expect("ordinary artifact workspace"),
            expected.join("report.md").to_string_lossy().into_owned()
        );

        drop(store);
    });
}

/// merge_resolutions 锁住实测 bug:勾选写进 sidecar 的 resolution 不能被后续不含
/// resolution 的全量 save(典型=核账 record 的原始快照)覆盖,否则核账无法跳过「接受现状」。
#[test]
fn merge_preserves_old_resolution_when_new_missing() {
    let old = serde_json::json!([
        {"pos":10,"review":{"issues":[{"text":"a","resolution":"modify"},{"text":"b","resolution":"accept"}],"recommendations":[]}}
    ]);
    // 核账 record 的 new:同一条 review 的 issues 不带 resolution(原始快照态)+ 追加 pos=44
    let new = serde_json::json!([
        {"pos":10,"review":{"issues":[{"text":"a"},{"text":"b"}],"recommendations":[]}},
        {"pos":44,"review":{"issues":[],"recommendations":[]}}
    ]);
    let merged = merge_resolutions(old, new);
    assert_eq!(merged[0]["review"]["issues"][0]["resolution"], "modify");
    assert_eq!(merged[0]["review"]["issues"][1]["resolution"], "accept");
}

#[test]
fn merge_respects_new_resolution_for_changed_verdict() {
    // Boss 改裁决:new 自带新值,不被 old 覆盖
    let old = serde_json::json!([{"pos":10,"review":{"issues":[{"text":"a","resolution":"modify"}],"recommendations":[]}}]);
    let new = serde_json::json!([{"pos":10,"review":{"issues":[{"text":"a","resolution":"accept"}],"recommendations":[]}}]);
    let merged = merge_resolutions(old, new);
    assert_eq!(merged[0]["review"]["issues"][0]["resolution"], "accept");
}

#[test]
fn merge_covers_recommendations_field() {
    let old = serde_json::json!([{"pos":1,"review":{"issues":[],"recommendations":[{"topic":"t","resolution":"modify"}]}}]);
    let new =
        serde_json::json!([{"pos":1,"review":{"issues":[],"recommendations":[{"topic":"t"}]}}]);
    let merged = merge_resolutions(old, new);
    assert_eq!(
        merged[0]["review"]["recommendations"][0]["resolution"],
        "modify"
    );
}

/// `open_external_url` 只允许已审计外部入口和严格本机 loopback HTTP(S)。
/// 任意其他 host / 危险 scheme 都立即 reject，这是前端 webview 的最后一道防线。
#[tokio::test]
async fn open_external_url_rejects_off_allowlist_targets() {
    let rejected = [
        "http://metaso.cn/",                                       // 非 https
        "https://evil.example.com/",                               // host 不在白名单
        "https://metaso.cn.evil.com/",                             // 子域钓鱼
        "https://console.bce.baidu.com.evil.com/",                 // 百度子域钓鱼
        "https://app.tavily.com.evil.com/",                        // tavily 子域钓鱼
        "https://www.canva.cn.evil.com/api/action",                // Canva 子域钓鱼
        "https://export-download.canva.cn.evil.com/x.png",         // Canva 资源域钓鱼
        "https://meeting.tencent.com.evil.com/qrcode-login.html",  // 腾讯会议授权域钓鱼
        "http://work.weixin.qq.com/ai/qc/gen",                     // WeCom auth page over non-https
        "http://developer.work.weixin.qq.com/document/path/91770", // WeCom docs over non-https
        "http://login.dingtalk.com/device", // DingTalk auth page over non-https
        "https://bce.baidu.com/",           // 非 console 子域,不放行
        "javascript:alert(1)",              // js scheme
        "file:///etc/passwd",               // file scheme
        "https://google.com/",              // 任何第三方域
        "http://localhost.evil.com:8080/",  // localhost 前缀钓鱼
        "http://user@localhost:8080/",      // 不允许 URL 凭据
        "http://192.168.1.10:8080/",        // 局域网地址不是 loopback
        "",                                 // 空串
        "metaso.cn/",                       // 缺 scheme
    ];
    for url in rejected {
        let err = open_external_url(url.to_string()).await.err();
        assert!(err.is_some(), "must reject URL: {url:?}");
        assert!(
            err.as_deref().unwrap().contains("allowlist"),
            "reject reason should name allowlist for {url:?}, got {err:?}"
        );
    }
}

#[test]
fn user_clicked_external_urls_allow_http_https_only() {
    for allowed in [
        "https://example.com/path?q=1#section",
        "http://127.0.0.1:8080/preview",
        "https://例子.测试/",
    ] {
        assert!(
            user_external_url(allowed).is_some(),
            "user-clicked HTTP(S) URL should be accepted: {allowed}"
        );
    }
    for rejected in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hello",
        "https://user@example.com/",
        "https://user:secret@example.com/",
        "https:///missing-host",
        "https:\\\\example.com",
        "https://\\example.com",
        "",
    ] {
        assert!(
            user_external_url(rejected).is_none(),
            "unsafe user-clicked URL must be rejected: {rejected}"
        );
    }
}

/// 扩 EXTERNAL_URL_ALLOWLIST 必须加测试:目标域名放行,仿冒/非 https 拒绝。
#[test]
fn external_allowlist_allows_known_targets_rejects_lookalikes() {
    let allowed = [
        "https://obsidian.md/download",
        "https://metaso.cn/",
        "https://console.amap.com/dev/key/app",
        "https://ima.qq.com/agent-interface",
        "https://open.zhihuiya.com/dashboard/api-keys",
        "https://www.canva.cn/api/action?token=abc",
        "https://export-download.canva.cn/example/preview.png",
        "https://meeting.tencent.com/qrcode-login.html?code=abc",
        "https://docs.qq.com/scenario/open-claw.html?nlc=1",
        // WeCom scan-to-authorize page (wecom-cli auth init landing page)
        "https://work.weixin.qq.com/ai/qc/gen?source=wecom_cli_external&scode=abc",
        "https://work.weixin.qq.com/ai/qc/c?s=abc&for_native=true",
        // WeCom developer docs site (the wecom-bot config dialog "view docs" button)
        "https://developer.work.weixin.qq.com/document/path/91770",
        // DingTalk device authorization login page (printed by `dws auth login --device`, carries user_code)
        "https://login.dingtalk.com/device?user_code=ABCDEF",
        "http://localhost:8080/",
        "https://127.0.0.1:8443/preview",
        "http://[::1]:3000/",
    ];
    for url in allowed {
        assert!(url_in_external_allowlist(url), "must allow {url}");
    }
    let rejected = [
        "https://open.chineselaw.com/oauth/authorize",
        "https://passport.legalmind.cn/ssologin?appId=apiplatform",
        "https://obsidian.md.evil.com/",
        "https://console.amap.com.evil.com/dev/key/app",
        "https://ima.qq.com.evil.com/",
        "https://open.zhihuiya.com.evil.com/dashboard/api-keys",
        "https://www.canva.cn.evil.com/api/action?token=abc",
        "https://export-download.canva.cn.evil.com/example/preview.png",
        "https://meeting.tencent.com.evil.com/qrcode-login.html",
        "https://work.weixin.qq.com.evil.com/ai/qc/gen",
        "https://developer.work.weixin.qq.com.evil.com/document/path/91770",
        "https://login.dingtalk.com.evil.com/device",
        "https://dingtalk.com.evil.com/device",
        "https://docs.qq.com.evil.com/scenario/open-claw.html?nlc=1",
        "https://docs.qq.com.evil.com/openapi/mcp",
        "http://docs.qq.com/",
        "http://obsidian.md/",
        "http://meeting.tencent.com/",
        "http://open.zhihuiya.com/",
        "http://www.canva.cn/api/action?token=abc",
        "https://evil.example.com/",
        "http://localhost.evil.com:8080/",
        "http://192.168.1.10:8080/",
        "file://localhost/tmp/demo.html",
    ];
    for url in rejected {
        assert!(!url_in_external_allowlist(url), "must reject {url}");
    }
}

/// detect_obsidian 选库规则:open:true 优先,否则 ts 最大;空/无 vaults → None;容忍 BOM。
#[test]
fn pick_vault_path_prefers_open_then_latest() {
    let j = r#"{"vaults":{"a":{"path":"/A","ts":100},"b":{"path":"/B","ts":1,"open":true}}}"#;
    assert_eq!(pick_vault_path(j).as_deref(), Some("/B"));
    let j = r#"{"vaults":{"a":{"path":"/A","ts":100},"b":{"path":"/B","ts":9}}}"#;
    assert_eq!(pick_vault_path(j).as_deref(), Some("/A"));
    assert_eq!(pick_vault_path(r#"{"vaults":{}}"#), None);
    let j = "\u{feff}{\"vaults\":{\"a\":{\"path\":\"/A\",\"ts\":1,\"open\":true}}}";
    assert_eq!(pick_vault_path(j).as_deref(), Some("/A"));
}

/// L2-1: A 方案放宽 — /tmp 下任意文件可校验通过（不强 $HOME 限制）。
#[test]
fn validate_user_path_allows_tmp() {
    let tmp = std::env::temp_dir().join("pinvou3-validate-test");
    std::fs::create_dir_all(&tmp).unwrap();
    let p = tmp.join("foo.txt");
    std::fs::write(&p, "").unwrap();
    let result = validate_user_path(p.to_str().unwrap());
    std::fs::remove_dir_all(&tmp).ok();
    assert!(result.is_ok(), "/tmp 下普通文件应该通过, got {result:?}");
}

/// L2-3: 系统级敏感前缀拦截 — /etc/shadow 等被列在 BLOCKED_PREFIXES。
#[test]
fn validate_user_path_blocks_etc_shadow() {
    if !cfg!(unix) {
        return;
    }
    let result = validate_user_path("/etc/shadow");
    assert!(result.is_err(), "/etc/shadow 必须拒绝, got {result:?}");
    assert!(result.unwrap_err().contains("system-sensitive"));
}

/// 图片附件 → build_message_with_attachments 的视觉通路:验证图被拷进 workspace
/// 的 attachments/ 且 prompt 引导 LLM 调 image_analyze(不再走 OCR)。
/// 用临时 png + 临时 workspace,不依赖外部文件,正常跑(非 ignore)。
#[test]
fn image_attachment_stages_and_guides_image_analyze() {
    let tmp = mk_test_ws("vis");
    let ws = tmp.join("workspace");
    std::fs::create_dir_all(&ws).expect("建 workspace");
    let src = tmp.join("shot.png");
    std::fs::write(&src, b"\x89PNG\r\n\x1a\nfake-bytes").expect("写假 png");

    let r = crate::features::files::file_ingest::ingest(&src);
    assert_eq!(r.kind, "image", "应识别为 image");
    assert!(
        r.markdown.is_none(),
        "图片不再预解析出 markdown(OCR 已移除)"
    );

    let prompt = build_message_with_attachments("这张图里画了什么？".to_string(), vec![r], &ws);
    assert!(
        prompt.contains("image_analyze"),
        "prompt 应引导调 image_analyze"
    );
    assert!(
        prompt.contains("attachments/shot.png"),
        "prompt 应给出 workspace 相对路径"
    );
    assert!(
        ws.join("attachments/shot.png").exists(),
        "图片应被拷进 workspace 的 attachments/"
    );
    assert!(!prompt.contains("没有视觉能力"), "不应再出现无视觉提示");

    let _ = std::fs::remove_dir_all(&tmp);
}

// ── Native 图片输入(设计 §9.2,阶段 D)─────────────────────────────────

fn mk_image_attachment(
    basename: &str,
    path: &Path,
    byte_size: u64,
) -> crate::features::files::file_ingest::IngestResult {
    crate::features::files::file_ingest::IngestResult {
        kind: "image".into(),
        basename: basename.into(),
        path: path.to_string_lossy().to_string(),
        markdown: None,
        token_estimate: 0,
        byte_size,
        warning: None,
    }
}

/// Native(v0.9.5 官方标记方案):文字 + 多图 + 文本附件 → 消息文本含图片
/// `[Attached image: <path>]` 标记行(按用户选择顺序);不注入"看不到图"
/// 硬规则、不引导 image_analyze;文本附件 markdown 内联行为与 Fallback
/// 路径一致;标记路径只来自暂存结果(不接受前端直给路径)。
#[test]
fn native_image_message_builds_marker_lines_in_order() {
    let tmp = mk_test_ws("native");
    let ws = tmp.join("workspace");
    std::fs::create_dir_all(&ws).expect("建 workspace");
    let src_a = tmp.join("a.png");
    let src_b = tmp.join("b.jpg");
    std::fs::write(&src_a, b"\x89PNG\r\n\x1a\nfake-a").expect("写假 png");
    std::fs::write(&src_b, b"\xff\xd8\xfffake-b").expect("写假 jpg");
    let text_attachment = mk_attachment("text", "notes.txt", 2, 10);

    let segment = prepare_native_user_message_in_dir(
        "这几张图和笔记说明了什么？".to_string(),
        vec![
            mk_image_attachment("a.png", &src_a, 15),
            text_attachment,
            mk_image_attachment("b.jpg", &src_b, 11),
        ],
        &ws,
        "attachments",
    )
    .expect("Native 构造应成功");

    assert!(segment.contains("这几张图和笔记说明了什么？"));
    assert!(
        !segment.contains("看不到这张图") && !segment.contains("image_analyze"),
        "Native 不得注入 image_analyze 硬规则提示,得到:\n{segment}"
    );
    assert!(
        !segment.contains(src_a.to_string_lossy().as_ref()),
        "图片的 workspace 外绝对路径不得进模型消息(设计 §10.1)"
    );
    assert!(
        segment.contains("### a.png (image, 15 bytes)")
            && segment.contains("### b.jpg (image, 11 bytes)"),
        "附件清单应保留图片条目"
    );
    assert!(
        segment.contains("row-1,value-1"),
        "文本附件 markdown 应照旧内联"
    );
    // 官方标记行按用户选择顺序出现,路径为暂存后的 workspace 路径。
    let marker_a = format!(
        "[Attached image: {}]",
        ws.join("attachments/a.png").display()
    );
    let marker_b = format!(
        "[Attached image: {}]",
        ws.join("attachments/b.jpg").display()
    );
    let marker_a_pos = segment.find(&marker_a).expect("a.png 标记行必须存在");
    let marker_b_pos = segment.find(&marker_b).expect("b.jpg 标记行必须存在");
    assert!(
        marker_a_pos < marker_b_pos,
        "标记行按用户选择顺序(先 a 后 b):\n{segment}"
    );
    // 暂存产物真实落盘,路径来自暂存结果。
    assert!(ws.join("attachments/a.png").exists());
    assert!(ws.join("attachments/b.jpg").exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Native: 纯图片消息(空文字 + 图片)允许发送,不伪造用户文字(设计 §9.4)。
#[test]
fn native_image_message_allows_pure_image() {
    let tmp = mk_test_ws("native-pure");
    let ws = tmp.join("workspace");
    std::fs::create_dir_all(&ws).expect("建 workspace");
    let src = tmp.join("only.png");
    std::fs::write(&src, b"\x89PNG\r\n\x1a\nfake").expect("写假 png");

    let segment = prepare_native_user_message_in_dir(
        String::new(),
        vec![mk_image_attachment("only.png", &src, 13)],
        &ws,
        "attachments",
    )
    .expect("纯图片消息应允许");

    // 只有附件清单与标记行,没有伪造的用户文字。
    assert!(segment.contains("用户附上了以下文件"));
    assert!(
        segment.contains(&format!(
            "[Attached image: {}]",
            ws.join("attachments/only.png").display()
        )),
        "图片标记行必须存在:\n{segment}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Native: 任一图片暂存失败 → 整条消息 Err,不静默降级为纯文本(设计 §10.2)。
#[test]
fn native_image_message_stage_failure_is_error_not_silent_text() {
    let tmp = mk_test_ws("native-fail");
    let ws = tmp.join("workspace");
    std::fs::create_dir_all(&ws).expect("建 workspace");
    let missing = tmp.join("missing.png"); // 故意不创建

    let result = prepare_native_user_message_in_dir(
        "看图".to_string(),
        vec![mk_image_attachment("missing.png", &missing, 0)],
        &ws,
        "attachments",
    );
    let error = result.expect_err("暂存失败必须报错");
    assert!(
        error.contains("missing.png") && error.contains("暂存"),
        "错误应指明哪张图暂存失败: {error}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Native 构造函数对纯文本/非图片附件的回归:与文本拼接路径结果一致。
#[test]
fn native_prepare_text_only_and_non_image_regression() {
    let ws = mk_test_ws("native-regression");

    let text_only =
        prepare_native_user_message_in_dir("你好".to_string(), Vec::new(), &ws, "attachments")
            .expect("纯文本");
    assert_eq!(text_only, "你好");

    let with_text = prepare_native_user_message_in_dir(
        "查全文".to_string(),
        vec![mk_attachment("text", "a.txt", 3, 10)],
        &ws,
        "attachments",
    )
    .expect("文本附件");
    let legacy = build_message_with_attachments(
        "查全文".to_string(),
        vec![mk_attachment("text", "a.txt", 3, 10)],
        &ws,
    );
    assert_eq!(
        with_text, legacy,
        "非图片附件路径必须与现有文本拼接结果一致"
    );

    let _ = std::fs::remove_dir_all(&ws);
}

/// Unsupported 路径的稳定错误码(设计 §9.2):前端按码匹配,码后必须带
/// 用户可操作指引。钉住格式防手滑改码。
#[test]
fn image_input_unsupported_error_keeps_stable_code() {
    assert!(super::chat::IMAGE_INPUT_UNSUPPORTED_ERROR.starts_with("image_input_unsupported"));
    assert!(super::chat::IMAGE_INPUT_UNSUPPORTED_ERROR.contains("不支持图片"));
    assert!(super::chat::IMAGE_INPUT_UNSUPPORTED_ERROR.contains("视觉模型"));
}

/// Unknown 与确认不支持共用稳定错误码前缀,但 Unknown 文案必须给出显式确认出口
/// (设计 §6.3:Unknown 不冒充支持,允许用户手工开启)。
#[test]
fn image_input_unknown_error_offers_explicit_confirm_path() {
    assert!(super::chat::IMAGE_INPUT_UNKNOWN_ERROR.starts_with("image_input_unsupported"));
    assert!(super::chat::IMAGE_INPUT_UNKNOWN_ERROR.contains("能力未知"));
    assert!(super::chat::IMAGE_INPUT_UNKNOWN_ERROR.contains("支持图片"));
}

/// `get_image_input_capability` 返回体的 wire 形状:前端按字段名与字符串值匹配
/// (选图即时警告),钉住防手滑改字段。
#[test]
fn image_input_capability_info_serializes_stable_fields() {
    let info = super::settings::ImageInputCapabilityInfo {
        capability: "unknown".to_string(),
        image_mode: "vision_tool_fallback".to_string(),
        is_local_endpoint: false,
        vision_is_local_endpoint: Some(false),
    };
    let value = serde_json::to_value(&info).expect("serialize ImageInputCapabilityInfo");
    assert_eq!(
        value,
        serde_json::json!({
            "capability": "unknown",
            "image_mode": "vision_tool_fallback",
            "is_local_endpoint": false,
            "vision_is_local_endpoint": false,
        })
    );
    // 未配置视觉模型时字段仍稳定出现(为 null),前端按 fail-open 处理。
    let no_vision = super::settings::ImageInputCapabilityInfo {
        capability: "unsupported".to_string(),
        image_mode: "unsupported".to_string(),
        is_local_endpoint: true,
        vision_is_local_endpoint: None,
    };
    let value = serde_json::to_value(&no_vision).expect("serialize without vision model");
    assert_eq!(value["vision_is_local_endpoint"], serde_json::Value::Null);
}

/// 造一个指定 kind / token 估算的 IngestResult,markdown 是 `rows` 行可定位文本。
fn mk_attachment(
    kind: &str,
    basename: &str,
    rows: usize,
    tokens: u32,
) -> crate::features::files::file_ingest::IngestResult {
    let md: String = (1..=rows).map(|i| format!("row-{i},value-{i}\n")).collect();
    crate::features::files::file_ingest::IngestResult {
        kind: kind.into(),
        basename: basename.into(),
        path: format!("/tmp/fake/{basename}"),
        markdown: Some(md),
        token_estimate: tokens,
        byte_size: 1,
        warning: None,
    }
}

fn mk_test_ws(tag: &str) -> std::path::PathBuf {
    let ws = std::env::temp_dir().join(format!("pinvou3-attach-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(&ws).expect("建 workspace");
    ws
}

#[test]
fn project_bound_code_session_references_staged_attachments_by_absolute_path() {
    // 原生代码会话绑项目目录后：附件仍落盘到账本根（会话私有目录），但消息里的
    // 引用必须是绝对路径——引擎 cwd 是项目目录，相对路径会解析落空。
    let ledger = mk_test_ws("absolute-ledger");
    let prompt = build_message_with_attachments_in_dir(
        "inspect all".to_string(),
        vec![mk_attachment("xlsx", "big.xlsx", 9_000, 50_000)],
        &ledger,
        "attachments",
        true,
    );
    let staged = ledger.join("attachments/big.csv");
    assert!(
        staged.exists(),
        "附件必须落盘到账本根: {}",
        staged.display()
    );
    let absolute = staged.to_string_lossy().into_owned();
    assert!(prompt.contains(&absolute), "消息必须引用绝对路径");
    assert!(!prompt.contains("路径: `attachments/big.csv`"));

    // 普通会话（两根一致）维持相对路径引用，行为不变。
    let relative_ledger = mk_test_ws("relative-ledger");
    let relative_prompt = build_message_with_attachments_in_dir(
        "inspect all".to_string(),
        vec![mk_attachment("xlsx", "big.xlsx", 9_000, 50_000)],
        &relative_ledger,
        "attachments",
        false,
    );
    assert!(relative_prompt.contains("`attachments/big.csv`"));
    let _ = std::fs::remove_dir_all(&ledger);
    let _ = std::fs::remove_dir_all(&relative_ledger);
}

#[test]
fn remote_artifact_authorization_stays_on_private_ledger_root() {
    // 红线回归：即使原生代码会话把执行根绑到用户项目目录，远程下载授权根也必须
    // 是会话私有目录——resolve_session_artifact_path 的 workspace_root 来自
    // SessionStore::ledger_root（账本语义），项目内文件不可下载。
    crate::platform::test_support::with_temp_home("pinvou3-remote-authz-test", || {
        let store = SessionStore::boot().expect("session store");
        let chat = store
            .create_new("remote-authz-test".to_string(), None, std::env::temp_dir())
            .expect("chat session");
        let sid = chat.metadata.id.clone();
        let ledger = store.ledger_root(&sid).expect("ledger workspace");
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        std::fs::write(ledger.join("ok.txt"), "ok").expect("ledger file");

        let project = mk_test_ws("remote-authz-project");
        let outside = project.join("secret.txt");
        std::fs::write(&outside, "secret").expect("project file");

        crate::features::remote_control::file_access::resolve_session_artifact_path(
            &store, &sid, "ok.txt",
        )
        .expect("账本根内的文件必须可下载");
        assert!(
            crate::features::remote_control::file_access::resolve_session_artifact_path(
                &store,
                &sid,
                outside.to_str().expect("utf8 path"),
            )
            .is_err(),
            "项目目录（执行根）内的文件不得经远程通道下载"
        );

        let _ = store.delete(&sid);
        let _ = std::fs::remove_dir_all(&project);
    });
}

#[test]
fn staged_attachment_basename_rejects_path_traversal_and_drive_prefixes() {
    for invalid in ["", ".", "..", "../x", "..\\x", "/x", "C:\\x"] {
        assert!(
            validate_staged_attachment_basename(invalid).is_err(),
            "staged basename must reject {invalid:?}"
        );
    }

    for valid in ["x", "report.txt", "报告 2026.xlsx"] {
        assert!(
            validate_staged_attachment_basename(valid).is_ok(),
            "ordinary basename must remain valid: {valid:?}"
        );
    }
}

#[test]
fn staged_targets_never_follow_preexisting_dangling_symlinks() {
    let root = mk_test_ws("target-symlink");
    let workspace = root.join("workspace");
    let outside = root.join("outside");
    let attachments = workspace.join("attachments");
    std::fs::create_dir_all(&attachments).expect("attachments");
    std::fs::create_dir_all(&outside).expect("outside");
    let source = root.join("source.png");
    std::fs::write(&source, b"safe image bytes").expect("source image");
    let escaped_image = outside.join("escaped.png");
    let image_link = attachments.join("source.png");
    if !try_link_file(&escaped_image, &image_link) {
        eprintln!("symlink creation unavailable; skipping platform-specific assertion");
        let _ = std::fs::remove_dir_all(root);
        return;
    }

    let escaped_text = outside.join("escaped.txt");
    let text_link = attachments.join("report.txt");
    if !try_link_file(&escaped_text, &text_link) {
        let _ = std::fs::remove_file(&image_link);
        let _ = std::fs::remove_dir_all(root);
        return;
    }

    let staged_image = stage_file_in_workspace(
        source.to_string_lossy().as_ref(),
        "source.png",
        &workspace,
        "attachments",
    )
    .expect("safe image fallback name");
    let staged_text =
        stage_text_in_workspace("safe text", "report.md", "txt", &workspace, "attachments")
            .expect("safe text fallback name");

    assert_eq!(staged_image, "attachments/source-1.png");
    assert_eq!(staged_text, "attachments/report-1.txt");
    assert!(!escaped_image.exists(), "image staging escaped workspace");
    assert!(!escaped_text.exists(), "text staging escaped workspace");
    assert_eq!(
        std::fs::read(workspace.join(&staged_image)).expect("staged image"),
        b"safe image bytes"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join(&staged_text)).expect("staged text"),
        "safe text"
    );

    let _ = std::fs::remove_file(image_link);
    let _ = std::fs::remove_file(text_link);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn staged_parent_chain_rejects_symlink_escape_without_touching_external_tree() {
    let root = mk_test_ws("parent-symlink");
    let workspace = root.join("workspace");
    let outside = root.join("outside");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::create_dir_all(&outside).expect("outside");
    let sentinel = outside.join("sentinel.txt");
    std::fs::write(&sentinel, "unchanged").expect("sentinel");
    let linked_parent = workspace.join("linked");
    if !try_link_dir(&outside, &linked_parent) {
        eprintln!("directory symlink creation unavailable; skipping platform-specific assertion");
        let _ = std::fs::remove_dir_all(root);
        return;
    }

    assert!(
        stage_text_in_workspace(
            "must stay inside",
            "report.md",
            "txt",
            &workspace,
            "linked/attachments",
        )
        .is_none(),
        "an escaping parent link must reject the stage"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel remains"),
        "unchanged"
    );
    assert!(
        !outside.join("attachments").exists(),
        "validation must happen before creating children through the link"
    );

    remove_dir_link(&linked_parent);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn concurrent_staging_reserves_distinct_targets_atomically() {
    let workspace = mk_test_ws("concurrent-create-new");
    let workers = 32;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers));
    let mut joins = Vec::new();
    for index in 0..workers {
        let barrier = barrier.clone();
        let workspace = workspace.clone();
        joins.push(std::thread::spawn(move || {
            let content = format!("worker-{index}-{}", "x".repeat(256 * 1024));
            barrier.wait();
            stage_text_in_workspace(&content, "report.md", "txt", &workspace, "attachments")
                .expect("concurrent stage")
        }));
    }
    let paths = joins
        .into_iter()
        .map(|join| join.join().expect("worker joins"))
        .collect::<Vec<_>>();
    let unique = paths.iter().collect::<std::collections::HashSet<_>>();
    assert_eq!(
        unique.len(),
        workers,
        "every writer needs an exclusive path"
    );
    assert!(
        paths.iter().all(|path| workspace.join(path).exists()),
        "every reserved target must contain its writer's output"
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[test]
fn session_owned_attachment_reuses_workspace_relative_path() {
    let workspace = mk_test_ws("reuse-session-attachment");
    let attachment = workspace
        .join("attachments")
        .join("desktop_attach_test")
        .join("image.png");
    std::fs::create_dir_all(attachment.parent().unwrap()).expect("attachment directory");
    std::fs::write(&attachment, b"image bytes").expect("attachment");

    assert_eq!(
        existing_workspace_relative_file(attachment.to_string_lossy().as_ref(), &workspace),
        Some("attachments/desktop_attach_test/image.png".to_string())
    );
    assert_eq!(
        std::fs::read_dir(attachment.parent().unwrap())
            .expect("attachment entries")
            .count(),
        1,
        "reusing a session-owned image must not create a second copy"
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[test]
fn atomic_staging_keeps_legal_image_and_text_behavior() {
    let workspace = mk_test_ws("legal-atomic-staging");
    let source = workspace.join("source.png");
    std::fs::write(&source, b"image bytes").expect("source");

    let image = stage_file_in_workspace(
        source.to_string_lossy().as_ref(),
        "safe.png",
        &workspace,
        "attachments",
    )
    .expect("image stage");
    let text = stage_text_in_workspace("text bytes", "safe.md", "txt", &workspace, "attachments")
        .expect("text stage");

    assert_eq!(
        std::fs::read(workspace.join(image)).unwrap(),
        b"image bytes"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join(text)).unwrap(),
        "text bytes"
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[test]
fn remote_attachment_source_survives_upload_temp_cleanup() {
    let root = mk_test_ws("remote-source");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let image_source = root.join("remote.png");
    std::fs::write(&image_source, b"\x89PNG\r\n\x1a\nremote-image").unwrap();
    let mut image = crate::features::files::file_ingest::ingest(&image_source);
    let staged_image =
        stage_remote_attachment_source(image_source.to_str().unwrap(), &image.basename, &workspace)
            .expect("stage remote image");
    image.path = staged_image.to_string_lossy().to_string();
    std::fs::remove_file(&image_source).unwrap();
    let image_prompt = build_message_with_attachments("看图".into(), vec![image], &workspace);
    assert!(image_prompt.contains("image_analyze"));
    assert!(staged_image.exists());
    assert!(image_prompt.contains(".pinvou3/remote-attachments/remote.png"));

    let text_source = root.join("remote.txt");
    std::fs::write(&text_source, "远控大文本\n".repeat(20_000)).unwrap();
    let mut text = crate::features::files::file_ingest::ingest(&text_source);
    assert!(text.token_estimate > ATTACH_INLINE_MAX_TOKENS);
    let staged_text =
        stage_remote_attachment_source(text_source.to_str().unwrap(), &text.basename, &workspace)
            .expect("stage remote text");
    text.path = staged_text.to_string_lossy().to_string();
    std::fs::remove_file(&text_source).unwrap();
    let text_prompt = build_message_with_attachments("查全文".into(), vec![text], &workspace);
    assert!(staged_text.exists());
    assert!(text_prompt.contains(&staged_text.to_string_lossy().to_string()));
    assert!(!text_prompt.contains("此文件过大无法内嵌,且转换产物落盘失败"));

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn post_reservation_failure_never_unlinks_the_current_path() {
    let workspace = mk_test_ws("post-reserve-failure");
    let reserved = std::sync::Arc::new(std::sync::Mutex::new(None));
    let observed = reserved.clone();
    let result = stage_text_in_workspace_inner(
        "report.md",
        "txt",
        &workspace,
        "attachments",
        move |_destination, path| {
            *observed.lock().expect("capture path") = Some(path.to_path_buf());
            Err(std::io::Error::other("injected post-reservation failure"))
        },
    );
    assert!(result.is_none());
    let reserved_path = reserved
        .lock()
        .expect("reserved path")
        .clone()
        .expect("writer observed reserved path");
    assert!(
        reserved_path.exists(),
        "failure must leave the exclusively-created orphan instead of unlinking by path"
    );

    // Second scenario on a fresh workspace: the writer swaps the reserved
    // path out for a replacement before failing. The injection and the
    // content assert are unconditional — gating them on the injection having
    // run would silently skip the pin if the rename ever failed.
    let replacement_workspace = mk_test_ws("post-reserve-replacement");
    let result = stage_text_in_workspace_inner(
        "report.md",
        "txt",
        &replacement_workspace,
        "attachments",
        move |_destination, path| {
            let orphan = path.with_extension("reserved-orphan");
            std::fs::rename(path, &orphan).expect("install the replacement");
            std::fs::write(path, "replacement").expect("install the replacement");
            Err(std::io::Error::other("injected after path replacement"))
        },
    );
    assert!(result.is_none());
    assert_eq!(
        std::fs::read_to_string(replacement_workspace.join("attachments/report.txt"))
            .expect("replacement remains"),
        "replacement"
    );

    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(replacement_workspace);
}

/// 小附件维持全量内联:内容在代码块里,且明确告知无需再次 read。
#[test]
fn small_attachment_stays_inline() {
    let ws = mk_test_ws("inline");
    let prompt = build_message_with_attachments(
        "看下这个".into(),
        vec![mk_attachment("xlsx", "small.xlsx", 10, 100)],
        &ws,
    );
    assert!(prompt.contains("row-10,value-10"), "小附件应全量内联");
    assert!(
        prompt.contains("不需要再调 `read` 或 `file_search`"),
        "内联段应声明无需再次 read"
    );
    assert!(!ws.join("attachments").exists(), "小附件不应落盘");
    let _ = std::fs::remove_dir_all(&ws);
}

/// markdown+warning 并存（诊断注记/部分抽取）的小附件：不得宣称「完整内容、
/// 无需再读」，抽取警告必须保留（round-25 review P2——短诊断会被贴上完整
/// 内容标签、警告被 else 分支吞掉）。
#[test]
fn diagnostic_only_attachment_keeps_warning_and_allows_reread() {
    let ws = mk_test_ws("diag-warn");
    let mut a = mk_attachment("xlsx", "broken.xlsx", 2, 50);
    a.warning = Some("全部工作表的值读取失败: row number overflow".into());
    let prompt = build_message_with_attachments("看下这个".into(), vec![a], &ws);

    assert!(
        prompt.contains("⚠️ 全部工作表的值读取失败"),
        "抽取警告必须出现在渲染结果里"
    );
    assert!(
        prompt.contains("不是该文件的完整内容"),
        "诊断内容不得被贴上完整内容标签"
    );
    assert!(prompt.contains("重新读取"), "必须允许引擎再读取原文件");
    assert!(
        !prompt.contains("不需要再调 `read` 或 `file_search`"),
        "不得宣称无需再读"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 大表格 → 落盘 CSV + 预览 + 工具引导,完整内容不进 prompt。
#[test]
fn large_spreadsheet_goes_path_mode() {
    let ws = mk_test_ws("xlsx");
    let a = mk_attachment("xlsx", "data.xlsx", 5000, 100_000);
    let full_md = a.markdown.clone().unwrap();
    let prompt = build_message_with_attachments("分析一下".into(), vec![a], &ws);

    assert!(
        !prompt.contains("row-5000,value-5000"),
        "完整内容不应进 prompt"
    );
    assert!(prompt.contains("row-1,value-1"), "应有开头预览");
    assert!(
        prompt.contains("attachments/data.csv"),
        "应给出落盘 CSV 相对路径"
    );
    assert!(
        prompt.contains("read(path=..., offset=..., limit=...)")
            && prompt.contains("bash(command=...)"),
        "应引导工具消化"
    );
    assert!(prompt.contains("没有**嵌入"), "应声明未嵌入完整内容");
    let staged = std::fs::read_to_string(ws.join("attachments/data.csv")).expect("CSV 应落盘");
    assert_eq!(staged, full_md, "落盘内容应与转换产物一致");
    // 体量验证:prompt 远小于全量(预览+引导 vs 5000 行)
    assert!(prompt.len() < full_md.len() / 10, "prompt 应远小于全量内容");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 大纯文本(txt/csv 原文件):直接引用原始路径,不落盘副本。
#[test]
fn large_text_uses_original_path() {
    let ws = mk_test_ws("text");
    let a = mk_attachment("text", "big.log", 9000, 50_000);
    let prompt = build_message_with_attachments("查错误".into(), vec![a], &ws);

    assert!(prompt.contains("/tmp/fake/big.log"), "应引用原始路径");
    assert!(!ws.join("attachments").exists(), "text 类不应落盘副本");
    assert!(
        !prompt.contains("row-9000,value-9000"),
        "完整内容不应进 prompt"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 多附件累计超预算:单个都不超 INLINE_MAX,但第三个把累计顶过 TOTAL_BUDGET → 转路径模式。
#[test]
fn cumulative_budget_overflows_to_path_mode() {
    let ws = mk_test_ws("budget");
    let prompt = build_message_with_attachments(
        "汇总".into(),
        vec![
            mk_attachment("docx", "a.docx", 50, 7_000),
            mk_attachment("docx", "b.docx", 60, 7_000),
            mk_attachment("docx", "c.docx", 70, 7_000),
        ],
        &ws,
    );
    assert!(prompt.contains("row-50,value-50"), "a 应内联");
    assert!(
        prompt.contains("row-60,value-60"),
        "b 应内联(累计 14K ≤ 16K)"
    );
    assert!(
        !prompt.contains("row-70,value-70"),
        "c 应转路径模式(累计 21K > 16K)"
    );
    assert!(ws.join("attachments/c.md").exists(), "c 的产物应落盘为 md");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 为多种附件类型生成「问题 + 附件内容」的最终 prompt，写到 /tmp 供外部脚本
/// 发真实 vLLM 验证模型能否据附件作答。依赖 /tmp/e2e_files，故 `#[ignore]`。
#[test]
#[ignore = "生成多类型 prompt 供 vLLM 验证"]
fn e2e_build_llm_cases() {
    let dir = std::path::Path::new("/tmp/e2e_files");
    if !dir.exists() {
        eprintln!("跳过: 无 /tmp/e2e_files");
        return;
    }
    let cases = [
        (
            "sample.png",
            "这张图里的项目编号是多少？只回答编号。",
            "/tmp/llm_png.txt",
        ),
        (
            "scan.pdf",
            "这份文件的文号是多少？只回答文号。",
            "/tmp/llm_scan.txt",
        ),
        (
            "sample.xlsx",
            "表格里李四的金额是多少？只回答数字。",
            "/tmp/llm_xlsx.txt",
        ),
        (
            "sample.pptx",
            "演示文稿第一章讲什么？提到的编号是？",
            "/tmp/llm_pptx.txt",
        ),
        (
            "mail.eml",
            "这封邮件的主题是什么？正文里的编号是多少？",
            "/tmp/llm_eml.txt",
        ),
        (
            "bundle.zip",
            "这个压缩包里图片上的项目编号是多少？",
            "/tmp/llm_zip.txt",
        ),
    ];
    for (f, q, out) in cases {
        let p = dir.join(f);
        if !p.exists() {
            continue;
        }
        let r = crate::features::files::file_ingest::ingest(&p);
        let ws = std::env::temp_dir().join("pinvou3-e2e-ws");
        let _ = std::fs::create_dir_all(&ws);
        let prompt = build_message_with_attachments(q.to_string(), vec![r], &ws);
        std::fs::write(out, prompt).expect("写 prompt");
    }
}

// ---------------------------------------------------------------------------
// Round-23 MAJOR 1c (review #455): regression pins for the consent-sync /
// validation ordering in the tool install. The behavior shipped inside merge
// `de04d54a9` with zero test pins; `install_marketplace_tool_post_install`
// (the verbatim extraction of the command's post-install legs) makes the
// ordering drivable without a Tauri harness. The fixture pack requires remote
// validation against an unparsable URL, so `validate_remote_connection` fails
// fast offline.
// ---------------------------------------------------------------------------

fn disabled_file_ids() -> (Vec<String>, Vec<String>, Vec<String>) {
    let file = crate::features::marketplace::scope::load_disabled_bundles_file();
    (
        file.scopes.values().flatten().cloned().collect(),
        file.hidden_scopes.values().flatten().cloned().collect(),
        file.default_off_scopes
            .values()
            .flatten()
            .cloned()
            .collect(),
    )
}

fn disabled_file_ledger() -> Vec<String> {
    crate::features::marketplace::scope::load_disabled_bundles_file().install_default_synced
}

/// Pin 1: a validation failure's rollback uninstall must leave NO rows,
/// markers, or ledger entries for the pack anywhere in
/// `disabled_bundles.json` — the consent sync ran before validation and
/// wrote rows; the rollback's teardown (the exact form,
/// `remove_bundle_from_disabled_scopes_exact`, required because the pack
/// directory is already gone when it runs) removes them again, so the
/// pack ends up neither installed nor consent-stranded. Fails if the
/// teardown is dropped from the rollback path (round-32 minor 2: the pin
/// now reads all four sets the teardown clears, ledger included).
#[test]
fn install_validation_failure_rollback_leaves_no_consent_rows() {
    crate::platform::test_support::with_temp_home("install-validation-rollback", || {
        write_test_marketplace_files(
            "yuandian-rollback-test",
            serde_json::json!({
                "url": "not-a-url",
                "scopes": ["legal"],
                "oauth": { "client_id": "test-client" }
            }),
            true,
        );
        // The bundles.json mirror record a real install commits alongside the
        // installed.json entry: the rollback uninstall's in-lock consent strip
        // (`strip_uninstalled_scope_state`) is gated on removing THIS record, so
        // without it the rollback would be vacuous at the mirror level and the
        // seeded consent rows below would strand — the pin would hold only via
        // the removed post-return strip instead of the in-lock teardown it
        // exists to pin.
        crate::features::marketplace::store::plant_installed_record(
            "yuandian-mcp",
            crate::features::marketplace::store::BundleSource::Preset,
        );

        // Seed consent rows exactly where the pre-validation sync writes them:
        // `save_disabled_bundles_for` initializes both scopes with the pack
        // stored-off (the same store, rows and teardown the sync/rollback pair
        // exercises).
        crate::features::marketplace::scope::save_disabled_bundles_for(
            crate::features::marketplace::ConnectorScope::Plain,
            &["yuandian-mcp".to_string()],
        )
        .unwrap();
        crate::features::marketplace::scope::save_disabled_bundles_for(
            crate::features::marketplace::ConnectorScope::Code,
            &["yuandian-mcp".to_string()],
        )
        .unwrap();
        let (dis, _hid, _def) = disabled_file_ids();
        assert!(
            dis.contains(&"yuandian-mcp".to_string()),
            "fixture precondition: the pack is stored-off before the rollback"
        );

        let err = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(install_marketplace_tool_post_install(
                "yuandian-mcp".to_string(),
                || -> Result<(), String> {
                    panic!("preset rollback must not run upload preflight")
                },
            ))
            .unwrap_err();
        assert!(
            !err.contains("installed, but persisting their default-off consent state failed"),
            "the failure is the validation leg, not the consent-sync leg: {err}"
        );

        // The rollback uninstall consumed the install...
        assert!(
            !crate::features::marketplace::MarketplaceManager::new()
                .installed_ids()
                .contains(&"yuandian-mcp".to_string()),
            "the failed validation must roll the pack back out of installed.json"
        );
        // ...and its teardown must leave no consent rows or markers behind.
        let (dis, hid, def) = disabled_file_ids();
        assert!(
            !dis.contains(&"yuandian-mcp".to_string()),
            "rollback teardown must remove the disabled rows the sync wrote: {dis:?}"
        );
        assert!(
            !hid.contains(&"yuandian-mcp".to_string()),
            "rollback teardown must remove hidden rows too: {hid:?}"
        );
        assert!(
            !def.contains(&"yuandian-mcp".to_string()),
            "rollback teardown must remove install-default markers too: {def:?}"
        );
        // The ledger is the fourth set the exact
        // teardown clears — a stranded `plain:yuandian-mcp` entry would keep the
        // startup refresh from ever re-syncing default-off for a same-id
        // reinstall.
        let ledger = disabled_file_ledger();
        assert!(
            ledger.iter().all(|entry| !entry.ends_with(":yuandian-mcp")),
            "rollback teardown must clear the pack's ledger entries too: {ledger:?}"
        );
    });
}

#[test]
fn install_validation_failure_does_not_recycle_a_busy_upload() {
    crate::platform::test_support::with_temp_home("install-validation-upload-rollback", || {
        let tool_id = "yuandian-mcp";
        let server_name = "yuandian-upload-rollback-test";
        write_test_marketplace_files(server_name, serde_json::json!({ "url": "not-a-url" }), true);
        crate::features::marketplace::store::plant_installed_record(
            tool_id,
            crate::features::marketplace::store::BundleSource::Upload("review fixture".into()),
        );
        let package = crate::platform::paths::bundles_root().join(tool_id);
        let manifest = package.join("mcp").join("manifest.json");
        let original_manifest = std::fs::read(&manifest).unwrap();
        let config = crate::platform::paths::mcp_config_path();
        let original_config = std::fs::read(&config).unwrap();
        let attempted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempted_by_worker = attempted.clone();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let expected_error = runtime
            .block_on(
                crate::features::marketplace::MarketplaceManager::new()
                    .validate_remote_connection(tool_id),
            )
            .unwrap_err();
        let err = runtime
            .block_on(install_marketplace_tool_post_install(
                tool_id.into(),
                move || {
                    attempted_by_worker.store(true, std::sync::atomic::Ordering::Relaxed);
                    Err::<(), _>("upload is busy".into())
                },
            ))
            .unwrap_err();

        assert_eq!(err, expected_error, "return the original validation error");
        assert!(attempted.load(std::sync::atomic::Ordering::Relaxed));
        assert!(
            crate::features::marketplace::MarketplaceManager::new()
                .installed_ids()
                .contains(&tool_id.to_string())
        );
        assert_eq!(std::fs::read(&manifest).unwrap(), original_manifest);
        assert_eq!(std::fs::read(&config).unwrap(), original_config);
    });
}

/// Pin 2: a consent-sync persist failure fails the install with the honest
/// no-rollback copy (round-22 MAJOR 1) while `installed.json` and mcp.json
/// still hold the pack — no silent half-consented rollback on this arm.
/// Order-sensitive: under the pre-round-21 ordering (validation first) the
/// bad URL would produce the validation error instead, so this pin also
/// guards the sync-before-validation reorder itself.
#[test]
fn install_consent_sync_persist_failure_is_honest_and_keeps_pack() {
    crate::platform::test_support::with_temp_home("install-sync-persist-fail", || {
        write_test_marketplace_files(
            "yuandian-syncfail-test",
            serde_json::json!({
                "url": "not-a-url",
                "scopes": ["legal"],
                "oauth": { "client_id": "test-client" }
            }),
            true,
        );
        // Pre-warm the store so the first-boot freeze persist (inside the sync's
        // read path) consumes nothing — the failpoint must be consumed by the
        // sync's own write. The freeze's own failure mode is already memoized
        // in-process, which is exactly what the pre-warm settles.
        let _ = crate::features::marketplace::scope::load_disabled_bundles_file();
        let _failpoint =
            crate::features::marketplace::scope::fail_next_disabled_bundles_write_for_test();

        let err = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(install_marketplace_tool_post_install(
                "yuandian-mcp".to_string(),
                || Ok(()),
            ))
            .unwrap_err();
        assert!(
            err.contains("installed, but persisting their default-off consent state failed"),
            "the consent-sync persist failure must surface the honest sibling copy: {err}"
        );

        // No rollback runs on this arm: the pack stays installed and registered.
        assert!(
            crate::features::marketplace::MarketplaceManager::new()
                .installed_ids()
                .contains(&"yuandian-mcp".to_string()),
            "the pack must stay in installed.json — the honest copy says so"
        );
        let mcp: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap(),
        )
        .unwrap();
        assert!(
            mcp["servers"].get("yuandian-syncfail-test").is_some(),
            "the mcp.json server must survive the consent-sync failure"
        );
        // And the failed write persisted nothing — ledger included.
        let (dis, hid, def) = disabled_file_ids();
        assert!(
            dis.is_empty() && hid.is_empty() && def.is_empty(),
            "a failed consent persist must not strand rows: {dis:?} {hid:?} {def:?}"
        );
        assert!(
            disabled_file_ledger().is_empty(),
            "a failed consent persist must not strand ledger entries either"
        );
    });
}

/// Pin 3 (round-2 review P2 routing): the post-install legs thread the
/// remote validation's discovered inventory through to the command return —
/// a pack that declares no validation reports the empty inventory (the same
/// Ok shape `validate_remote_connection` returns on this path), so the UI
/// install report has a real producer even without the validation leg.
#[test]
fn install_post_install_returns_inventory_shape() {
    crate::platform::test_support::with_temp_home("install-post-inventory", || {
        write_test_marketplace_files("yuandian-noinv-test", serde_json::json!({}), false);
        let inventory = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(install_marketplace_tool_post_install(
                "yuandian-mcp".to_string(),
                || Ok(()),
            ))
            .unwrap();
        assert!(
            inventory.is_empty(),
            "a pack without remote validation reports the empty inventory: {inventory:?}"
        );
    });
}

// ---- model deletion ordering (delete_model saves prefs before the keyring) ----

fn model_deletion_test_model(id: &str, with_credential: bool) -> SavedModel {
    let mut json = serde_json::json!({
        "id": id,
        "name": format!("Model {id}"),
        "preset": "deepseek",
        "model": "deepseek-v4-pro",
        "base_url": "https://api.deepseek.com"
    });
    if with_credential {
        json["credential_ref"] = serde_json::json!({
            "service": "pinvou3-model-api-key",
            "account": format!("model:{id}"),
            "version": 1
        });
        json["credential_state"] = serde_json::json!("configured");
        json["has_secret"] = serde_json::json!(true);
    }
    serde_json::from_value(json).expect("deserialize fixture model")
}

fn seed_model_deletion_prefs(models: &[SavedModel]) {
    UserPrefs::update_transaction(|prefs| {
        prefs.advanced.saved_models.clear();
        for model in models {
            prefs.advanced.saved_models.push(model.clone());
        }
        Ok(())
    })
    .expect("seed model deletion prefs");
}

#[test]
fn delete_model_persists_prefs_before_touching_the_keyring() {
    crate::platform::test_support::with_temp_home("delete-model-order", || {
        seed_model_deletion_prefs(&[
            model_deletion_test_model("m-keep", false),
            model_deletion_test_model("m-drop", true),
        ]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_delete();

        // With the keyring delete failing, Ok + a persisted removal is only
        // reachable when the prefs save commits BEFORE the delete attempt: the
        // reverted ordering (delete first) would have failed the command and
        // left the model in place.
        super::settings::delete_model_inner("m-drop", &store).expect("delete must succeed");

        let prefs = UserPrefs::load();
        assert!(
            prefs.model_by_id("m-drop").is_none(),
            "the model must be removed from the persisted prefs"
        );
        assert!(prefs.model_by_id("m-keep").is_some());
        let ops = store.ops();
        assert_eq!(ops.len(), 1, "exactly one keyring call: {ops:?}");
        assert!(
            ops[0].starts_with("delete:"),
            "the keyring delete must be attempted for the removed model: {ops:?}"
        );
    });
}

#[test]
fn delete_model_keyring_success_removes_the_secret() {
    crate::platform::test_support::with_temp_home("delete-model-ok", || {
        seed_model_deletion_prefs(&[
            model_deletion_test_model("m-keep", false),
            model_deletion_test_model("m-drop", true),
        ]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        super::settings::delete_model_inner("m-drop", &store).expect("delete must succeed");

        assert_eq!(
            store.ops(),
            vec!["delete:pinvou3-model-api-key:model:m-drop".to_string()],
            "the deferred keyring delete must target the removed model's credential"
        );
        assert!(UserPrefs::load().model_by_id("m-drop").is_none());
    });
}

#[test]
fn delete_model_rejects_the_last_model_without_touching_the_keyring() {
    crate::platform::test_support::with_temp_home("delete-model-last", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-only", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::delete_model_inner("m-only", &store)
            .expect_err("the last model must not be deletable");

        assert!(error.contains("delete_model"));
        assert!(
            store.ops().is_empty(),
            "a rejected deletion must not reach the keyring: {:?}",
            store.ops()
        );
        assert!(UserPrefs::load().model_by_id("m-only").is_some());
    });
}

#[test]
fn save_model_delete_action_defers_the_keyring_delete() {
    crate::platform::test_support::with_temp_home("save-model-defer", || {
        let mut model = model_deletion_test_model("m-edit", true);
        model.credential_action = Some(CredentialEditAction::Delete);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let (model, deferred, _) = super::settings::apply_model_credential(model, None, &store)
            .expect("the delete action must not fail");

        assert!(
            deferred.is_some(),
            "the delete action must return a deferred credential delete"
        );
        assert_eq!(
            model.credential_state,
            CredentialState::Missing,
            "the saved record must carry the missing state"
        );
        assert!(
            store.ops().is_empty(),
            "no keyring call may run before the prefs save committed: {:?}",
            store.ops()
        );
    });
}

#[test]
fn save_model_inner_commits_prefs_before_the_deferred_delete() {
    crate::platform::test_support::with_temp_home("save-model-order", || {
        seed_model_deletion_prefs(&[
            model_deletion_test_model("m-keep", false),
            model_deletion_test_model("m-edit", true),
        ]);
        let mut model = model_deletion_test_model("m-edit", true);
        model.credential_action = Some(CredentialEditAction::Delete);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_delete();

        // With the keyring delete failing, Ok + a committed Missing edit is only
        // reachable when the prefs save landed BEFORE the delete attempt: a
        // delete-inside-the-transaction ordering would have failed the command
        // and left the stale credential reference in place.
        let _persisted =
            super::settings::save_model_inner(model, None, &store).expect("the save must succeed");

        let prefs = UserPrefs::load();
        let saved = prefs
            .model_by_id("m-edit")
            .expect("the edited model must stay in prefs");
        assert_eq!(
            saved.credential_state,
            CredentialState::Missing,
            "the delete edit must persist the missing state"
        );
        assert!(
            saved.credential_ref.is_none(),
            "the cleared reference must not survive in prefs"
        );
        assert_eq!(
            store.ops(),
            vec!["delete:pinvou3-model-api-key:model:m-edit".to_string()],
            "exactly one deferred keyring delete, attempted after the commit"
        );
    });
}

// ---- Round-38 982 P2: a rename-only save must not change the stored
// reasoning effort of a vendored local record ----

#[test]
fn save_model_rename_keeps_the_stored_effort_of_a_vendored_local_record() {
    use crate::platform::prefs::SavedModel;
    // Round-38 982 P2: a `local_vllm` llama3 record stamped vendor kimi can
    // carry a stored reasoning_effort (low) that is out-of-tier for the
    // vendor-redirected moonshot route. A rename-only save must not change
    // it: the record normalizer never rewrites the effort on this shape
    // (only the K3.1 route contract clears effort, and llama3 is not a K3.1
    // spelling), so whatever the frontend sends is what persists.
    crate::platform::test_support::with_temp_home("save-model-rename-effort", || {
        let stored: SavedModel = serde_json::from_value(serde_json::json!({
            "id": "m-local",
            "name": "llama3 server",
            "preset": "local_vllm",
            "model": "llama3",
            "base_url": "http://127.0.0.1:8000/v1",
            "vendor": "kimi",
            "reasoning_effort": "low"
        }))
        .expect("deserialize the stored vendored local record");
        seed_model_deletion_prefs(&[stored]);

        // The rename-only save the fixed form sends: only `name` differs,
        // the stored effort rides through unchanged.
        let renamed: SavedModel = serde_json::from_value(serde_json::json!({
            "id": "m-local",
            "name": "my llama box",
            "preset": "local_vllm",
            "model": "llama3",
            "base_url": "http://127.0.0.1:8000/v1",
            "vendor": "kimi",
            "reasoning_effort": "low",
            "credential_action": "keep_existing"
        }))
        .expect("deserialize the rename-only save payload");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        super::settings::save_model_inner(renamed, Some(true), &store)
            .expect("the rename-only save must succeed");

        let prefs = UserPrefs::load();
        let saved = prefs
            .model_by_id("m-local")
            .expect("the renamed record must stay in prefs");
        assert_eq!(saved.name, "my llama box", "the rename itself must persist");
        assert_eq!(
            saved.reasoning_effort.as_deref(),
            Some("low"),
            "the rename-only save must not rewrite the stored effort the runtime forwards verbatim"
        );
        assert_eq!(saved.vendor.as_deref(), Some("kimi"));
        assert_eq!(saved.model, "llama3");
    });
}

// ---- occupied-identity Add (review P2: a fresh Add must never be rewritten
// into an edit of a record the user did not select) ----

#[test]
fn keyless_add_to_an_occupied_identity_is_refused() {
    crate::platform::test_support::with_temp_home("save-add-keyless-refused", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-a", true)]);
        // The fixture's fixed identity (deepseek-v4-pro @ api.deepseek.com)
        // collides with m-a's; the fresh id is not in prefs, so this is the
        // resolve fallback arm.
        let model = model_deletion_test_model("m-fresh", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        // Review (follow-up): the keyless lane used to persist NOTHING and
        // still report success, silently discarding the whole form payload.
        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a keyless add onto an occupied identity must be refused");

        assert!(
            // Round-7 review: the embedded id itself, not just the prefix.
            error.contains("already exists (id m-a)"),
            "the refusal must name the occupied identity: {error}"
        );
        assert!(
            // Round-8 review P3: the refusal sites return bare messages and
            // the single outer wrap adds the `save_model:` prefix + redaction
            // exactly once — restoring any inner wrap would double the
            // prefix ("save_model: save_model: …") and this pin is the one
            // that catches it.
            error.starts_with("save_model: ") && !error.contains("save_model: save_model"),
            "the refusal must carry exactly one save_model prefix: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(prefs.advanced.saved_models.len(), 1, "no second record");
        let kept = prefs
            .model_by_id("m-a")
            .expect("the retained record survives");
        assert_eq!(kept.name, "Model m-a", "the retained record is untouched");
        assert!(
            kept.credential_ref.is_some(),
            "the retained credential reference survives"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "no keyring write may run for the refused add: {:?}",
            store.ops()
        );
    });
}

// ---- refusal token end to end (review follow-up) ----

/// Round-6 review S2: every e2e token pin must reject a degraded post-token
/// shape. `starts_with` alone passes on a doubled inner `save_model: ` prefix
/// or a duplicated token after the first one (the historical doubling bug sat
/// after the token), so each arm also asserts the single-wrap shape.
fn assert_single_refusal_wrap(error: &str) {
    assert_refusal_token_wraps(error, 1);
}

/// Round-33 review P2 (round two): the dual recovery failure legitimately
/// carries TWO leading tokens (the file-recovery classification plus the
/// failed credential rollback), so the shape assertion is parameterized over
/// the token count; every pin still rejects a degraded post-token shape
/// (doubled `save_model: ` prefixes, an uncloseable leading token, or a
/// residual command prefix behind the tokens).
fn assert_refusal_token_wraps(error: &str, expected_tokens: usize) {
    assert!(
        !error.contains("save_model: save_model"),
        "exactly one save_model prefix may ride a command error: {error}"
    );
    assert_eq!(
        error.matches("[refusal:").count(),
        expected_tokens,
        "exactly {expected_tokens} refusal token(s) may ride this command error: {error}"
    );
    let after_command = error
        .trim_start()
        .strip_prefix("save_model:")
        .map(str::trim_start)
        .unwrap_or_else(|| error.trim_start());
    let mut body = after_command;
    while let Some(tail) = body.strip_prefix("[refusal:") {
        let close = tail
            .find(']')
            .expect("a leading refusal token must close its bracket");
        body = tail[close + 1..].trim_start();
    }
    assert!(
        !body.starts_with("save_model:"),
        "the body after one command prefix and the refusal tokens must not start with a save_model: prefix: {error}"
    );
}

#[test]
fn refused_save_carries_the_refusal_token_end_to_end() {
    crate::platform::test_support::with_temp_home("save-add-refusal-token", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-a", true)]);
        let model = model_deletion_test_model("m-fresh", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a keyless add onto an occupied identity must be refused");

        // The classification -> token -> sanitize chain, exercised through the
        // REAL save path: deleting the closure's refusal.set, the command
        // layer's with_refusal_tag call, or the classification itself turns
        // this prefix red — the Rust unit pin on with_refusal_tag alone
        // cannot catch that. The frontend maps this exact spelling to the
        // localized modelSaveRefusals copy.
        assert!(
            error.starts_with("save_model: [refusal:duplicate_identity] "),
            "the refusal token must prefix the sanitized command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("already exists"),
            "the English body stays byte-identical after the token: {error}"
        );
    });
}

#[test]
fn quarantined_read_refusal_carries_the_token_end_to_end() {
    crate::platform::test_support::with_temp_home("save-quarantined-refusal-token", || {
        let path = crate::platform::paths::settings_path();
        let dir = path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{ definitely not json").unwrap();
        let model = model_deletion_test_model("m-fresh", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a quarantined read must abort the save");

        // The `.or(error.refusal)` join is the one line between the gate's
        // TransactionError and the command token; dropping that half degrades
        // every blocked save on an unparseable file to raw English and no
        // other test sees it — only a real save_model_inner over a real
        // corrupt file can pin it (review r2).
        assert!(
            error.starts_with("save_model: [refusal:settings_read_quarantined] "),
            "the quarantined gate code must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("a quarantine copy of the unparseable file is preserved"),
            "the English body stays byte-identical after the token: {error}"
        );
    });
}

#[test]
fn quarantined_retry_composes_add_success_and_edit_refusal() {
    crate::platform::test_support::with_temp_home("save-quarantine-retry-compose", || {
        // The COMPOSED contract the enum doc and the tri-lingual copy
        // advertise (round-1014 review P1): corrupt file → the save is
        // refused with settings_read_quarantined → the rebuilt defaults no
        // longer hold the pre-quarantine record, so a NEW model saves
        // normally on retry while retrying the edit is refused again with
        // record_removed_during_edit. The halves are pinned separately
        // elsewhere; nothing else executes them as one flow.
        seed_model_deletion_prefs(&[model_deletion_test_model("m-old", true)]);
        let path = crate::platform::paths::settings_path();
        std::fs::write(&path, "{ definitely not json").expect("corrupt the settings file");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let first = super::settings::save_model_inner(
            model_deletion_test_model("m-old", false),
            Some(true),
            &store,
        )
        .expect_err("the quarantined read must refuse the first save");
        assert!(
            first.starts_with("save_model: [refusal:settings_read_quarantined] "),
            "the quarantined gate code must ride the first save's error: {first}"
        );

        // Retry as a NEW model: the quarantine rebuilt the table from
        // defaults, so the fresh id saves normally into the rebuilt file.
        let persisted = super::settings::save_model_inner(
            model_deletion_test_model("m-new", false),
            None,
            &store,
        )
        .expect("the add-intent retry must save normally after the quarantine");
        assert_eq!(persisted, "m-new");

        // Retrying the EDIT of the pre-quarantine record is refused again:
        // the rebuilt table no longer holds it — exactly what the copy
        // promises.
        let second = super::settings::save_model_inner(
            model_deletion_test_model("m-old", false),
            Some(true),
            &store,
        )
        .expect_err("the edit-intent retry must be refused after the quarantine");
        assert!(
            second.starts_with("save_model: [refusal:record_removed_during_edit] "),
            "the edit-intent retry must carry the removal code: {second}"
        );
        assert_single_refusal_wrap(&second);
        assert!(
            UserPrefs::load().model_by_id("m-new").is_some(),
            "the retried add survives in the rebuilt file"
        );
    });
}

#[test]
fn degraded_read_refusal_carries_the_token_end_to_end() {
    crate::platform::test_support::with_temp_home("save-degraded-refusal-token", || {
        let path = crate::platform::paths::settings_path();
        let dir = path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        // Valid JSON this build cannot decode: degraded WITHOUT quarantine,
        // the same fixture contract the prefs-layer gate pins use.
        std::fs::write(&path, r#"{"theme":"liquid-aurora"}"#).unwrap();
        let model = model_deletion_test_model("m-fresh", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a degraded read must abort the save");

        assert!(
            error.starts_with("save_model: [refusal:settings_read_degraded] "),
            "the degraded gate code must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("settings read degraded"),
            "the English body stays byte-identical after the token: {error}"
        );
        assert!(
            path.exists(),
            "the unquarantined arm must leave the file in place"
        );
    });
}

#[test]
fn keyed_add_to_an_occupied_identity_conflicts_before_credentials() {
    crate::platform::test_support::with_temp_home("save-add-keyed-conflict", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-a", true)]);
        let mut model = model_deletion_test_model("m-fresh", false);
        model.api_key = "sk-intruder".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a keyed add onto an occupied identity must conflict");

        assert!(
            // Round-7 review: the embedded id itself, not just the prefix.
            error.contains("already exists (id m-a)"),
            "the error must name the conflict: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(prefs.advanced.saved_models.len(), 1, "no second record");
        let kept = prefs
            .model_by_id("m-a")
            .expect("the retained record survives");
        assert_eq!(kept.name, "Model m-a", "the retained record is untouched");
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the conflict must fire BEFORE any credential effect: {:?}",
            store.ops()
        );
    });
}

#[test]
fn edit_intent_on_a_vanished_id_is_rejected_even_when_the_identity_is_occupied() {
    crate::platform::test_support::with_temp_home("save-edit-intent-occupied", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-a", true)]);
        // The editor was open on m-gone; m-gone was removed and its identity
        // was recreated as m-a. The identity hit must NOT fold the edit into
        // m-a (that would silently drop the user's changes) — the edit
        // intent forces the rejection.
        let model = model_deletion_test_model("m-gone", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, Some(true), &store)
            .expect_err("an edit of a removed id must be rejected");

        assert!(
            error.starts_with("save_model: [refusal:record_removed_during_edit] "),
            "the stale-edit classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("removed while this editor was open"),
            "the error must name the stale edit: {error}"
        );
        // Exact-string twin of the prefix pin above (round-5 review): the
        // starts_with/contains pair passes on degraded shapes — a doubled
        // inner prefix ("save_model: [refusal:x] save_model: …", the exact
        // bug this stack's base once carried) and a doubled token both slip
        // through it. This byte-exact assert is the detector for the
        // single-wrap contract: exactly one `save_model: ` prefix, exactly
        // one token, the redacted English sentence unchanged.
        assert_eq!(
            error,
            "save_model: [refusal:record_removed_during_edit] the selected model was removed while this editor was open; reopen the model list and edit the current record",
            "the stale-edit refusal must keep its exact single-wrap command shape: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(prefs.advanced.saved_models.len(), 1, "no second record");
        let kept = prefs
            .model_by_id("m-a")
            .expect("the occupied record survives untouched");
        assert_eq!(kept.name, "Model m-a");
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the rejection must fire BEFORE any credential effect: {:?}",
            store.ops()
        );
    });
}

#[test]
fn edit_intent_on_a_vanished_unoccupied_id_is_rejected_too() {
    crate::platform::test_support::with_temp_home("save-edit-intent-unoccupied", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-a", true)]);
        // Fresh id AND fresh identity (nothing to fold into) — an edit intent
        // on a missing id is still a stale editor, not a deliberate add.
        let mut model = model_deletion_test_model("m-gone", false);
        model.model = "another-model".to_string();
        model.base_url = "https://another-gateway.test".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, Some(true), &store)
            .expect_err("an edit intent on an absent id must be rejected");

        assert!(
            error.starts_with("save_model: [refusal:record_removed_during_edit] "),
            "the stale-edit classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("removed while this editor was open"),
            "the error must name the stale edit: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(
            prefs.advanced.saved_models.len(),
            1,
            "the stale edit must not create a record"
        );
    });
}

#[test]
fn anthropic_and_chat_presets_are_distinct_identities_at_null_mode() {
    crate::platform::test_support::with_temp_home("save-protocol-identity", || {
        // An ordinary gateway: the official DeepSeek endpoint folds every
        // protocol to one Chat identity (pinned by the convergence controls
        // below), so the distinct-identity witness needs a host where the
        // preset metadata still decides the wire.
        let mut chat_seed = model_deletion_test_model("m-chat", true);
        chat_seed.base_url = "https://gateway.test".to_string();
        seed_model_deletion_prefs(&[chat_seed]);
        // Same (model, base_url), both endpoint_mode=null: the Messages
        // preset dispatches the Anthropic Messages wire while the chat
        // preset runs Chat Completions — two legal configurations for one
        // gateway, so the keyless Add must land as a distinct record, not
        // fold idempotently into the chat record (review P2).
        let anthropic_json = serde_json::json!({
            "id": "m-messages",
            "name": "Model m-messages",
            "preset": "anthropic",
            "model": "deepseek-v4-pro",
            "base_url": "https://gateway.test"
        });
        let model: SavedModel =
            serde_json::from_value(anthropic_json).expect("deserialize anthropic fixture");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let persisted = super::settings::save_model_inner(model, None, &store)
            .expect("a keyless Messages add at a chat-occupied gateway must land distinctly");

        assert_eq!(
            persisted, "m-messages",
            "the fresh Messages record is persisted, not the chat record's id"
        );
        let prefs = UserPrefs::load();
        assert_eq!(prefs.advanced.saved_models.len(), 2, "both records exist");
        let chat = prefs.model_by_id("m-chat").expect("chat record survives");
        let messages = prefs
            .model_by_id("m-messages")
            .expect("messages record exists");
        assert_ne!(
            chat.effective_route(),
            messages.effective_route(),
            "the two protocols must carry distinct route keys"
        );

        // The same protocol again is one OCCUPIED identity: the second
        // keyless Messages add is refused instead of folding (round-2 review
        // — this comment used to claim the old idempotent fold the fix
        // above removed).
        let again: SavedModel = serde_json::from_value(serde_json::json!({
            "id": "m-again",
            "name": "Model m-again",
            "preset": "anthropic",
            "model": "deepseek-v4-pro",
            "base_url": "https://gateway.test"
        }))
        .expect("deserialize second anthropic fixture");
        // Same protocol, same identity: an occupied identity is now a
        // refusal rather than a success-shaped no-op (review follow-up).
        let error = super::settings::save_model_inner(again, None, &store)
            .expect_err("a repeated keyless Messages add must be refused");
        assert!(
            // Round-7 review: the embedded id itself, not just the prefix.
            error.contains("already exists (id m-messages)"),
            "the refusal must name the occupied identity: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "the repeat must not create a third record"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "no keyring write may run on any keyless lane: {:?}",
            store.ops()
        );
    });
}

#[test]
fn official_deepseek_endpoint_refuses_a_keyless_occupied_add() {
    crate::platform::test_support::with_temp_home("save-official-deepseek-converge", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-chat", true)]);
        // The official DeepSeek endpoint dispatches Chat Completions no
        // matter what protocol metadata a client record carries, so the
        // identity must converge the same way: a keyless Messages add at
        // that host resolves onto the existing chat record and is refused
        // as an occupied identity instead of landing as a second record
        // with a route nothing dispatches.
        let model: SavedModel = serde_json::from_value(serde_json::json!({
            "id": "m-messages",
            "name": "Model m-messages",
            "preset": "anthropic",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com"
        }))
        .expect("deserialize official-host messages fixture");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        // The identity converges, so the add is an Add onto an occupied
        // identity — refused, not silently folded (review follow-up).
        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a keyless add at the converged identity must be refused");

        assert!(
            // Round-7 review: the embedded id itself, not just the prefix.
            error.contains("already exists (id m-chat)"),
            "the refusal must name the occupied identity: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(
            prefs.advanced.saved_models.len(),
            1,
            "no second record may appear at the converged identity"
        );
        let chat = prefs.model_by_id("m-chat").expect("chat record survives");
        assert!(
            chat.name == "Model m-chat",
            "the existing record is kept, not overwritten: {:?}",
            chat.name
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "no keyring write may run on the keyless occupied-identity refusal: {:?}",
            store.ops()
        );
    });
}

#[test]
fn unreadable_previous_credential_refuses_the_replace() {
    crate::platform::test_support::with_temp_home("save-replace-read-error", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-model-api-key:model:m-r", "sk-old");
        store.fail_get();

        // The Replace arm cannot capture the working secret — proceeding
        // would overwrite it with no restore record for a failed commit.
        // The save must be refused BEFORE any keyring effect (review P2).
        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, Some(true), &store)
            .expect_err("an unreadable previous secret must refuse the replace");

        assert!(
            error.starts_with("save_model: [refusal:credential_read_failed] "),
            "the unreadable-capture classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("could not be read from the keyring"),
            "the error must name the unreadable capture: {error}"
        );
        assert!(
            store.ops().iter().any(|op| op == "get_authoritative"),
            "the transactional capture must go through the authoritative read (cache bypass): {:?}",
            store.ops()
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            store.ops()
        );
        let prefs = UserPrefs::load();
        let kept = prefs
            .model_by_id("m-r")
            .expect("the record survives the refusal");
        assert_eq!(
            kept.credential_ref.as_ref().map(|r| r.account.clone()),
            Some("model:m-r".to_string()),
            "the stored reference is untouched"
        );
    });
}

#[test]
fn unreachable_previous_credential_refuses_the_replace() {
    crate::platform::test_support::with_temp_home("save-replace-keyring-unreachable", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();
        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, Some(true), &store)
            .expect_err("an ambiguous fallback miss must not count as verified absence");

        assert!(
            error.starts_with("save_model: [refusal:keyring_unreachable] "),
            "the unreachable-keyring classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(error.contains("OS keyring is unreachable"), "{error}");
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            store.ops()
        );
        assert!(
            UserPrefs::load().model_by_id("m-r").is_some(),
            "the saved configuration survives the refusal"
        );
    });
}

#[test]
fn fallback_some_on_unreachable_keyring_still_refuses_model_and_search_replace() {
    crate::platform::test_support::with_temp_home("replace-fallback-some-unreachable", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-fb", true)]);
        let model_ref = CredentialReference::for_model("m-fb");
        let model_store = PerRefFaultStore::new();
        model_store.seed(&model_ref, "sk-file-fallback-old-model");
        model_store.unreachable_for(&model_ref);

        let mut model = model_deletion_test_model("m-fb", true);
        model.api_key = "sk-new-model".to_string();
        let model_err = super::settings::save_model_inner(model, Some(true), &model_store)
            .expect_err("fallback Some under an unreachable OS keyring must still refuse");
        assert!(
            model_err.ends_with(crate::platform::prefs::PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE),
            "{model_err}"
        );
        assert!(model_store.ops().iter().all(|op| !op.starts_with("set:")));
        assert_eq!(
            model_store.value(&model_ref).as_deref(),
            Some("sk-file-fallback-old-model"),
            "prior fallback value is left untouched"
        );

        seed_search_deletion_prefs();
        let search_ref = SearchProvider::Tavily.credential_reference();
        let search_store = PerRefFaultStore::new();
        search_store.seed(&search_ref, "sk-file-fallback-old-search");
        search_store.unreachable_for(&search_ref);
        let mut search = search_deletion_payload(None);
        let entry = search
            .credentials
            .entry(SearchProvider::Tavily)
            .or_default();
        entry.api_key = "sk-new-search".to_string();
        entry.credential_action = Some(CredentialEditAction::Replace);

        let search_err = super::settings::persist_search_settings_inner(search, &search_store)
            .expect_err("search Replace over fallback Some + unreachable keyring must refuse");
        assert!(
            search_err.ends_with(crate::platform::prefs::PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE),
            "{search_err}"
        );
        assert!(search_store.ops().iter().all(|op| !op.starts_with("set:")));
        assert_eq!(
            search_store.value(&search_ref).as_deref(),
            Some("sk-file-fallback-old-search")
        );
    });
}

#[test]
fn keep_existing_fresh_key_captures_on_an_unreachable_keyring() {
    crate::platform::test_support::with_temp_home("save-keep-existing-unreachable", || {
        // Fresh KeepExisting+key writes to keyring so it captures first (like
        // Replace). A pure first key (verified None in fallback, no stored
        // pointer) still keeps its unreachable-keyring first-key carve-out.
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();
        let mut model = model_deletion_test_model("m-keep", false);
        model.api_key = "sk-new".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let saved_id = super::settings::save_model_inner(model, None, &store)
            .expect("a pure first keep-existing key keeps its unreachable first-key carve-out");
        assert_eq!(saved_id, "m-keep");
        assert!(
            store.ops().iter().any(|op| op.starts_with("set:")),
            "the first key must reach the keyring write: {:?}",
            store.ops()
        );
        assert!(
            store
                .ops()
                .iter()
                .any(|op| op.starts_with("get_authoritative")),
            "the KeepExisting write arm must run the authoritative capture read: {:?}",
            store.ops()
        );
        assert!(UserPrefs::load().model_by_id("m-keep").is_some());
    });
}

#[test]
fn unreachable_orphan_prior_refuses_the_fresh_keep_existing_write() {
    crate::platform::test_support::with_temp_home("save-keep-existing-unreachable-orphan", || {
        // KeepExisting-lane twin of `unreachable_previous_credential_refuses_the_replace`:
        // the fresh-id carve-out only covers a VERIFIED-absent slot. A seeded
        // orphan prior at the deterministic reference (the leftover of a
        // removed record's credential_ref) is an unverified prior even for a
        // fresh id, so the KeepExisting write arm must refuse with zero
        // keyring writes — the authoritative capture read answers Some, and
        // overwriting it under an unreachable OS keyring would land in the
        // file store and get shadowed by the healed keyring.
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();
        // Defense in depth: if the unverified-prior gate is ever bypassed, the
        // write must not silently succeed — the injected failure both fails the
        // bypassed set and leaves its recorded `set:` op for the zero-writes
        // assertion below.
        store.fail_set_with(
            crate::platform::credential_store::CredentialError::with_kind(
                "injected unreachable write",
                crate::platform::credential_store::CredentialErrorKind::KeyringUnreachable,
            ),
        );
        let reference =
            crate::platform::credential_store::CredentialReference::for_model("m-keep2");
        store.seed(
            &format!("{}:{}", reference.service, reference.account),
            "sk-orphan-prior",
        );
        let mut model = model_deletion_test_model("m-keep2", false);
        model.api_key = "sk-new".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("an unverified orphan prior must refuse the keep-existing write");

        assert!(
            error.starts_with("save_model: [refusal:keyring_unreachable] "),
            "the unreachable-keyring classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(error.contains("OS keyring is unreachable"), "{error}");
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            store.ops()
        );
        assert_eq!(
            crate::platform::credential_store::CredentialStore::get_authoritative(
                &store, &reference
            )
            .expect("authoritative read after the refusal")
            .as_deref(),
            Some("sk-orphan-prior"),
            "the orphan prior is left untouched"
        );
        assert!(
            UserPrefs::load().model_by_id("m-keep2").is_none(),
            "the refused add must not persist the record"
        );
    });
}

#[test]
fn keep_existing_fresh_key_refuses_failed_capture_with_read_failed_code() {
    crate::platform::test_support::with_temp_home("save-keep-existing-read-error", || {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_get();
        let mut model = model_deletion_test_model("m-keep", false);
        model.api_key = "sk-new".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("an unreadable prior secret must refuse before overwriting it");
        assert!(
            error.starts_with("save_model: [refusal:credential_read_failed] "),
            "KeepExisting capture read failure must carry credential_read_failed: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "capture refusal precedes any keyring write: {:?}",
            store.ops()
        );
        assert!(UserPrefs::load().model_by_id("m-keep").is_none());
    });
}

#[test]
fn keep_existing_fresh_key_restores_preexisting_orphan_on_commit_failure() {
    crate::platform::test_support::with_temp_home("keep-existing-orphan-restore", || {
        seed_model_deletion_prefs(&[]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let reference =
            crate::platform::credential_store::CredentialReference::for_model("m-orphan");
        store.seed(
            &format!("{}:{}", reference.service, reference.account),
            "sk-prior-orphan-secret",
        );
        let mut model = model_deletion_test_model("m-orphan", false);
        model.api_key = "sk-new-replacement".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let error = {
            let _save_fault = crate::platform::prefs::fail_settings_saves_for_test();
            super::settings::save_model_inner(model, None, &store)
        }
        .expect_err("injected commit failure must fail the save");
        assert!(error.contains("save settings failed"), "{error}");
        let restored = crate::platform::credential_store::CredentialStore::get_authoritative(
            &store, &reference,
        )
        .expect("authoritative read after rollback");
        assert_eq!(
            restored.as_deref(),
            Some("sk-prior-orphan-secret"),
            "failed commit must restore the pre-existing orphan, never delete it: {restored:?}"
        );
    });
}

#[test]
fn credential_store_unavailable_kind_maps_to_store_unavailable_token() {
    use crate::platform::credential_store::{CredentialError, CredentialErrorKind};
    crate::platform::test_support::with_temp_home("save-store-unavailable-refusal", || {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set_with(CredentialError::with_kind(
            "platform credential store unavailable",
            CredentialErrorKind::StoreUnavailable,
        ));
        let mut model = model_deletion_test_model("m-store-unavail", false);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("StoreUnavailable write failure must refuse the save");
        assert!(
            error.starts_with("save_model: [refusal:credential_store_unavailable] "),
            "StoreUnavailable write failure must carry credential_store_unavailable: {error}"
        );
        assert_single_refusal_wrap(&error);
    });
}

/// Seeds a legacy plaintext `api_key` straight into settings.json (the raw
/// write bypasses the transaction sanitize — the same seeding shape the prefs
/// migration fixtures use) and returns the file bytes for the byte-identity
/// assertion.
fn seed_legacy_plaintext_settings(id: &str, key: &str) -> Vec<u8> {
    let mut prefs = UserPrefs::default();
    let mut model = model_deletion_test_model(id, false);
    model.api_key = key.to_string();
    prefs.advanced.saved_models.push(model);
    prefs.advanced.active_model_id = Some(id.to_string());
    let mut doc = serde_json::to_value(&prefs).expect("serialize fixture prefs");
    doc["advanced"]["saved_models"][0]["api_key"] = serde_json::json!(key);
    let path = crate::platform::paths::settings_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(&doc).expect("serialize fixture doc");
    std::fs::write(&path, &bytes).unwrap();
    bytes
}

#[test]
fn failed_migration_carries_its_kind_token_through_save_model() {
    use crate::platform::credential_store::{CredentialError, CredentialErrorKind};
    // Command-layer e2e for the migration refusal classification: a legacy
    // plaintext api_key in settings.json is migrated at the transaction's
    // load by the REAL SystemCredentialStore, so the injected store below can
    // only fail a migration that a mutant reroutes through it — the gate
    // itself must refuse from the real backend's error kind. Both rounds
    // assert the `[refusal:<code>]` token assembled by `save_model_inner`
    // (migration first_error_kind -> migration_failure_refusal ->
    // with_refusal_tag), the unchanged gate sentence, zero operations on the
    // command store, and a byte-identical settings.json: the pre-write gate
    // refuses before any file write, so the legacy plaintext key survives on
    // disk as its only durable copy while the store is broken (round-41
    // contract), and the incoming typed key never reaches the file either.

    // Round 1: a corrupt file-store blob fails the migration with kind Other,
    // which maps to `credential_write_failed`. This arm is the one that kills
    // the first_error_kind-deletion mutant: kind None collapses to the same
    // fallback as StoreUnavailable, so only a kind that maps DIFFERENTLY from
    // `credential_store_unavailable` can pin the recording wiring.
    crate::platform::test_support::with_temp_home("save-migration-token-other", || {
        let _restore = crate::platform::test_support::EnvRestore::capture(&[
            "CODEWHALE_SECRET_BACKEND",
            "DEEPSEEK_SECRET_BACKEND",
            "CODEWHALE_HOME",
            "DEEPSEEK_API_KEY",
        ]);
        // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized in-process.
        unsafe {
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
            std::env::remove_var("DEEPSEEK_SECRET_BACKEND");
            std::env::remove_var("DEEPSEEK_API_KEY");
        }
        let codewhale_home = std::path::PathBuf::from(
            std::env::var_os("CODEWHALE_HOME").expect("with_temp_home sets CODEWHALE_HOME"),
        );
        let secrets_path = codewhale_home.join("secrets").join("secrets.json");
        std::fs::create_dir_all(secrets_path.parent().unwrap()).unwrap();
        std::fs::write(&secrets_path, "{ definitely not json").unwrap();
        let before = seed_legacy_plaintext_settings("m-legacy", "sk-legacy-plaintext-m-legacy");

        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set_with(CredentialError::with_kind(
            "platform credential store unavailable",
            CredentialErrorKind::StoreUnavailable,
        ));
        let mut model = model_deletion_test_model("m-new", false);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("the failed load-time migration must abort the save");

        assert!(
            error.starts_with("save_model: [refusal:credential_write_failed] "),
            "a real file-store migration failure (kind Other) must carry \
             credential_write_failed through the command token: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains(crate::platform::credential_store::CREDENTIAL_STORE_UNAVAILABLE_ERROR),
            "the generic migration refusal sentence stays unchanged: {error}"
        );
        assert!(
            store.ops().is_empty(),
            "the pre-write gate must refuse before the command store is consulted: {:?}",
            store.ops()
        );
        let after = std::fs::read(crate::platform::paths::settings_path()).unwrap();
        assert_eq!(
            after, before,
            "the pre-write gate leaves settings.json byte-identical (the legacy \
             plaintext key survives on disk as its only durable copy)"
        );
        assert!(
            !String::from_utf8_lossy(&after).contains("sk-new"),
            "the refused save must never persist the incoming typed key as plaintext"
        );
    });

    // Round 2: a relative CODEWHALE_HOME resolves the file backend to the
    // write-refusing store (ReadOnly -> StoreUnavailable) and must surface
    // the `credential_store_unavailable` token through the same command join.
    crate::platform::test_support::with_temp_home("save-migration-token-store-unavailable", || {
        let _restore = crate::platform::test_support::EnvRestore::capture(&[
            "CODEWHALE_SECRET_BACKEND",
            "DEEPSEEK_SECRET_BACKEND",
            "CODEWHALE_HOME",
            "DEEPSEEK_API_KEY",
        ]);
        // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized in-process.
        unsafe {
            std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
            std::env::remove_var("DEEPSEEK_SECRET_BACKEND");
            std::env::remove_var("DEEPSEEK_API_KEY");
            // The secrets crate refuses relative credential paths without
            // touching the filesystem: the backend becomes write-refusing.
            std::env::set_var("CODEWHALE_HOME", "pinvou3-broken-relative-codewhale-home");
        }
        let before = seed_legacy_plaintext_settings("m-legacy", "sk-legacy-plaintext-m-legacy");

        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set_with(CredentialError::with_kind(
            "platform credential store unavailable",
            CredentialErrorKind::StoreUnavailable,
        ));
        let mut model = model_deletion_test_model("m-new", false);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("the write-refusing real backend must abort the save");

        assert!(
            error.starts_with("save_model: [refusal:credential_store_unavailable] "),
            "a real ReadOnly backend (StoreUnavailable) must carry \
             credential_store_unavailable through the command token: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            store.ops().is_empty(),
            "the pre-write gate must refuse before the command store is consulted: {:?}",
            store.ops()
        );
        let after = std::fs::read(crate::platform::paths::settings_path()).unwrap();
        assert_eq!(
            after, before,
            "the pre-write gate leaves settings.json byte-identical (the legacy \
             plaintext key survives on disk as its only durable copy)"
        );
    });
}

#[test]
fn keyring_write_failure_refuses_the_save_with_the_unreachable_code() {
    crate::platform::test_support::with_temp_home("save-keyring-write-refusal", || {
        // `fail_set` injects an unreachable-keyring CredentialError: only that
        // genuine outage family maps to `keyring_unreachable`.
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set();
        let mut model = model_deletion_test_model("m-write", false);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a failing keyring write must refuse the save");

        assert!(
            error.starts_with("save_model: [refusal:keyring_unreachable] "),
            "the write-failure classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        let prefs = UserPrefs::load();
        assert!(
            prefs.model_by_id("m-write").is_none(),
            "the refused add must not persist the record"
        );
    });
}

#[test]
fn non_outage_credential_write_failure_uses_credential_write_failed_code() {
    use crate::platform::credential_store::{CredentialError, CredentialErrorKind};
    crate::platform::test_support::with_temp_home("save-file-write-refusal", || {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set_with(CredentialError::with_kind(
            "file-backed secret store I/O error: No space left on device (os error 28)",
            CredentialErrorKind::Other,
        ));
        let mut model = model_deletion_test_model("m-file-write", false);
        model.api_key = "sk-new".to_string();

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a failing credential write must refuse the save");

        assert!(
            error.starts_with("save_model: [refusal:credential_write_failed] "),
            "a file I/O write failure must carry credential_write_failed: {error}"
        );
        assert!(
            !error.contains("keyring_unreachable"),
            "a file I/O failure must never be labeled keyring_unreachable: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(UserPrefs::load().model_by_id("m-file-write").is_none());
    });
}

#[test]
fn keep_existing_explicit_store_set_failure_emits_the_write_refusal() {
    crate::platform::test_support::with_temp_home("save-keep-existing-set-refusal", || {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let reference =
            crate::platform::credential_store::CredentialReference::for_model("m-keep-set");
        store.seed(
            &format!("{}:{}", reference.service, reference.account),
            "sk-stored-before",
        );
        store.fail_set();

        let mut model = model_deletion_test_model("m-keep-set", false);
        model.api_key = "sk-typed-key".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a failing KeepExisting store.set must refuse the save");

        assert!(
            error.starts_with("save_model: [refusal:keyring_unreachable] "),
            "the explicit KeepExisting store.set refusal must emit its code: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            store
                .ops()
                .iter()
                .any(|op| op.starts_with("set:pinvou3-model-api-key:model:m-keep-set=")),
            "the explicit KeepExisting fresh-id arm must reach store.set: {:?}",
            store.ops()
        );
        let stored = crate::platform::credential_store::CredentialStore::get_authoritative(
            &store, &reference,
        )
        .expect("the failed set leaves prior stored secret readable");
        assert_eq!(stored.as_deref(), Some("sk-stored-before"));
        assert!(UserPrefs::load().model_by_id("m-keep-set").is_none());
    });
}

#[cfg(unix)]
#[test]
fn settings_file_write_failure_carries_settings_write_failed_token() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-settings-write-refusal", || {
        let path = crate::platform::paths::settings_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}").unwrap();
        std::fs::File::create(path.with_file_name("settings.json.lock"))
            .expect("pre-create the settings lock file");
        if !crate::platform::test_support::dir_read_only_or_skip(
            &crate::platform::paths::pinvou3_home(),
            "settings_file_write_failure_carries_settings_write_failed_token",
        ) {
            return;
        }

        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let model = model_deletion_test_model("m-disk-full", false);
        let error = super::settings::save_model_inner(model, None, &store)
            .expect_err("a failed settings.json commit must refuse the save");

        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        assert!(
            error.starts_with("save_model: [refusal:settings_write_failed] "),
            "save_unlocked failure must carry settings_write_failed: {error}"
        );
        assert!(error.contains("save settings failed:"), "{error}");
        assert_single_refusal_wrap(&error);
    });
}

/// The interrupted-replacement save failure (live settings.json missing,
/// recovery candidates preserved) must ride its own
/// `settings_recovery_required` token: the write-failed copy promises "the
/// saved configuration is unchanged" and advises a retry, which in this
/// layout can rebuild settings.json from defaults (round-1014 review P2).
/// Valve-driven, so it runs on every platform; the cfg(windows) fixture
/// `windows_partial_replace_preserves_occupied_recovery_candidates` shows
/// the real disk layout this valve mimics.
#[test]
fn settings_recovery_required_save_failure_carries_its_token() {
    crate::platform::test_support::with_temp_home("save-settings-recovery-refusal", || {
        let path = crate::platform::paths::settings_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}").unwrap();

        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let model = model_deletion_test_model("m-recovery", false);
        let error = {
            let _fault = crate::platform::prefs::fail_settings_saves_recovery_required_for_test();
            super::settings::save_model_inner(model, None, &store)
                .expect_err("a recovery-required save failure must refuse the save")
        };

        assert!(
            error.starts_with("save_model: [refusal:settings_recovery_required] "),
            "the interrupted-replacement failure must carry settings_recovery_required, \
             not the unchanged-configuration settings_write_failed: {error}"
        );
        assert!(error.contains("save settings failed:"), "{error}");
        assert_single_refusal_wrap(&error);
        assert!(
            !error.contains("settings_write_failed"),
            "the generic write-failed code must not ride alongside the recovery code: {error}"
        );
    });
}

/// Round-33 review P2 (round two): the interrupted-replacement save failure
/// (`settings_recovery_required`) plus a FAILED credential rollback must
/// carry BOTH codes on the wire — the leading `settings_recovery_required`
/// tag stays primary and the failed rollback rides a second leading
/// `credential_recovery_failed` tag (`TransactionError::secondary_refusal`)
/// — so the UI can render both localized recovery steps instead of dropping
/// the store-desync warning behind the file advice (restoring the old file
/// can still leave the independent store at the rejected new value). The raw
/// clause stays in the message for logs and the CLI. Valve-driven (every
/// platform); the restore failure rides the gated guard-read double (the
/// peer-check arm of the restore hook).
#[test]
fn dual_recovery_failure_carries_both_refusal_tokens() {
    crate::platform::test_support::with_temp_home("save-dual-recovery-refusal", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = GuardReadFailsAfterSet::gating_after(1);
        store.seed("pinvou3-model-api-key:model:m-r", "sk-old");

        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        let error = {
            let _fault = crate::platform::prefs::fail_settings_saves_recovery_required_for_test();
            super::settings::save_model_inner(model, None, &store)
                .expect_err("the dual recovery failure must refuse the save")
        };

        assert!(
            error.starts_with(
                "save_model: [refusal:settings_recovery_required] \
                 [refusal:credential_recovery_failed] ",
            ),
            "the dual failure must lead with BOTH refusal tags — the file-recovery \
             primary and the failed-rollback secondary — so the UI can render both \
             localized recovery steps: {error}"
        );
        assert_refusal_token_wraps(&error, 2);
        assert!(error.contains("save settings failed"), "{error}");
        assert!(
            error.contains("credential recovery failed"),
            "the rollback clause stays in the message for logs and the CLI: {error}"
        );
        assert!(
            error.contains("injected get failure"),
            "the rollback clause must name the backend failure: {error}"
        );
        assert!(
            !error.contains("settings_write_failed"),
            "the generic write-failed code must not ride alongside: {error}"
        );
    });
}

#[tokio::test]
async fn join_blocking_panic_returns_secret_redacted_error_without_panicking() {
    let secret_err = super::settings::join_blocking("join_panic_str", || -> Result<(), String> {
        panic!("worker boom with sk-test-secret-1234567890");
    })
    .await
    .expect_err("a panicking worker must surface Err");
    assert!(
        secret_err.starts_with("join_panic_str: "),
        "the sanitized label prefix must lead the join error: {secret_err}"
    );
    assert!(
        !secret_err.contains("sk-test-secret-1234567890") && secret_err.contains("[REDACTED]"),
        "the secret-bearing panic prose must be redacted: {secret_err}"
    );
    assert!(
        !secret_err.contains("任务失败"),
        "the hardcoded Chinese panic fragment must not return: {secret_err}"
    );

    let payload_err = super::settings::join_blocking("join_panic_any", || -> Result<(), String> {
        std::panic::panic_any(42usize);
    })
    .await
    .expect_err("a non-string panic payload must surface Err without double-panicking");
    assert!(
        payload_err.starts_with("join_panic_any: ") && !payload_err.contains("任务失败"),
        "non-string panic payload must be sanitized through the same wrapper: {payload_err}"
    );
}

#[test]
fn converted_stock_identity_refusal_carries_the_token_end_to_end() {
    crate::platform::test_support::with_temp_home("save-converted-stock-refusal-token", || {
        // The synthesized stock row ("default", keyless) plus a surviving
        // record that already owns the same identity: an add resolving onto
        // the stock row CONVERTS it (the stock id is retained), and the
        // retained id then exact-matches the surviving spelling — the
        // save must refuse BEFORE any credential effect, with the
        // classification riding the command error for the tri-lingual UI.
        let stock_json = serde_json::json!({
            "id": "default",
            "name": "Model default",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com",
            "first_run_synthesized": true
        });
        let stock: SavedModel =
            serde_json::from_value(stock_json).expect("deserialize stock fixture");
        seed_model_deletion_prefs(&[stock, model_deletion_test_model("m-twin", false)]);
        let model = model_deletion_test_model("m-fresh", false);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(model, None, &store).expect_err(
            "an add converting the stock row onto an occupied identity must be refused",
        );

        assert!(
            error.starts_with("save_model: [refusal:converted_stock_identity_occupied] "),
            "the converted-stock classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("already exists at the converted stock identity"),
            "the English body stays byte-identical after the token: {error}"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede any credential effect: {:?}",
            store.ops()
        );
    });
}

#[test]
fn destination_conflict_refusal_carries_the_token_end_to_end() {
    crate::platform::test_support::with_temp_home("save-destination-refusal-token", || {
        let mut m_a = model_deletion_test_model("m-a", false);
        let mut m_b = model_deletion_test_model("m-b", false);
        m_b.model = "other-model".to_string();
        m_b.base_url = "https://other-gateway.test".to_string();
        seed_model_deletion_prefs(&[m_a.clone(), m_b]);
        // Editing m-a onto m-b's identity introduces a conflict the old
        // identity did not have — refuse, and carry the classification on
        // the command error (the frontend maps this exact spelling to the
        // localized modelSaveRefusals copy).
        m_a.model = "other-model".to_string();
        m_a.base_url = "https://other-gateway.test".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(m_a, Some(true), &store)
            .expect_err("an edit introducing a destination conflict must be refused");

        assert!(
            error.starts_with("save_model: [refusal:destination_identity_occupied] "),
            "the destination-conflict classification must ride the command error: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(
            error.contains("already exists at the target identity"),
            "the English body stays byte-identical after the token: {error}"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede any credential effect: {:?}",
            store.ops()
        );
    });
}

// ---- commit-failure credential restore (review P2: the restore must run in
// the same critical section as the overwrite it undoes) ----

#[cfg(unix)]
#[test]
fn commit_failure_restores_the_previous_secret() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-model-restore", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-model-api-key:model:m-r", "sk-old");

        // Replace with an explicit key: the Replace arm writes sk-new first,
        // then the read-only home fails the prefs commit — the recovery hook
        // must restore sk-old under the lock.
        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err — a panic on the
        // unexpected-success path used to leak the read-only data dir past
        // with_temp_home's silent cleanup (the CLI twins already ordered it
        // this way).
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-old".to_string()),
            "the recovery hook must restore the captured previous secret: {ops:?}"
        );
    });
}

#[cfg(unix)]
#[test]
fn commit_failure_deletes_the_new_secret_after_verified_absence() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-model-restore-absent", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err — a panic on the
        // unexpected-success path used to leak the read-only data dir past
        // with_temp_home's silent cleanup (the CLI twins already ordered it
        // this way).
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            ops.contains(&"delete:pinvou3-model-api-key:model:m-r".to_string()),
            "verified prior absence requires deleting the failed save's secret: {ops:?}"
        );
    });
}

// ---- the peer guards (REVIEW fixwave REQUIRED: the GUI guard's TRUE branch
// was unpinned — with the guard switched back to a cache-served plain `get`,
// the cache answers this transaction's own write, the guard can never fire,
// and the restore would silently clobber a peer's committed secret; these
// pins arm a peer commit BETWEEN the transaction's `set` and the recovery
// hook, which no externally-timed call can hit) ----

#[cfg(unix)]
#[test]
fn commit_failure_restore_leaves_a_peer_committed_secret_alone() {
    use crate::platform::credential_store::CredentialStore as _;
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-model-peer-guard", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-model-api-key:model:m-r", "sk-old");
        // A concurrent writer commits its own secret for the same reference
        // right after this save's write, before the commit fails.
        store.arm_peer_commit_after_set("pinvou3-model-api-key:model:m-r", "sk-peer");

        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err — a panic on the
        // unexpected-success path used to leak the read-only data dir past
        // with_temp_home's silent cleanup (the CLI twins already ordered it
        // this way).
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            !ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-old".to_string()),
            "the peer guard must skip the stale restore: {ops:?}"
        );
        let reference = crate::platform::credential_store::CredentialReference::for_model("m-r");
        assert_eq!(
            store.get_authoritative(&reference).expect("backend read"),
            Some("sk-peer".to_string()),
            "the peer's committed secret must survive the failed save"
        );
    });
}

#[cfg(unix)]
#[test]
fn commit_failure_absent_arm_leaves_a_peer_committed_secret_alone() {
    use crate::platform::credential_store::CredentialStore as _;
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-model-peer-guard-absent", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.arm_peer_commit_after_set("pinvou3-model-api-key:model:m-r", "sk-peer");

        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err — a panic on the
        // unexpected-success path used to leak the read-only data dir past
        // with_temp_home's silent cleanup (the CLI twins already ordered it
        // this way).
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            !ops.iter().any(|op| op.starts_with("delete:")),
            "the Absent arm's guard must skip the delete once a peer has committed: {ops:?}"
        );
        let reference = crate::platform::credential_store::CredentialReference::for_model("m-r");
        assert_eq!(
            store.get_authoritative(&reference).expect("backend read"),
            Some("sk-peer".to_string()),
            "the peer's committed secret must survive the failed save"
        );
    });
}

/// App-side twin of the CLI double's `failing_guard_reads_after_set`
/// (pinvoy-cli models.rs): every op delegates to an inner
/// [`RecordingCredentialStore`], but once `gate_after_sets` successful `set`s
/// have landed, `get_authoritative` fails persistently — the Replace arm's
/// capture read (which runs BEFORE the save's own write) succeeds while the
/// commit-failure recovery hook's peer-guard read (which runs AFTER it) hits
/// the injected failure. The platform double's sticky `fail_get` cannot stage
/// that split, and this file cannot modify it (the double lives outside this
/// lane's files), so the gate rides a wrapper — the same shape the
/// `GatedDeleteStore` wrapper below uses over `MemoryCredentialStore`. The
/// direct backend reader bypasses the gate so assertions can inspect what the
/// keyring actually holds (the CLI twin's `entries()`).
struct GuardReadFailsAfterSet {
    inner: crate::platform::credential_store::RecordingCredentialStore,
    sets_done: std::sync::Mutex<usize>,
    gate_after_sets: usize,
}

impl GuardReadFailsAfterSet {
    fn gating_after(gate_after_sets: usize) -> Self {
        Self {
            inner: crate::platform::credential_store::RecordingCredentialStore::new(),
            sets_done: std::sync::Mutex::new(0),
            gate_after_sets,
        }
    }

    fn ops(&self) -> Vec<String> {
        self.inner.ops()
    }

    fn seed(&self, label: &str, value: &str) {
        self.inner.seed(label, value);
    }

    fn arm_peer_commit_after_set(&self, label: &str, value: &str) {
        self.inner.arm_peer_commit_after_set(label, value);
    }

    /// Backend inspection that bypasses the failure gate.
    fn backend_value(&self, reference: &CredentialReference) -> Option<String> {
        crate::platform::credential_store::CredentialStore::get_authoritative(
            &self.inner,
            reference,
        )
        .expect("backend read")
    }
}

impl CredentialStore for GuardReadFailsAfterSet {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        self.inner.get(reference)
    }

    fn get_authoritative(
        &self,
        reference: &CredentialReference,
    ) -> Result<Option<String>, CredentialError> {
        // The inner call records the op; the open gate then discards the
        // answer so the caller sees a backend READ FAILURE — the shape
        // shared peer guard must propagate.
        let value = self.inner.get_authoritative(reference);
        if *self.sets_done.lock().expect("guard gate lock") >= self.gate_after_sets {
            return Err(CredentialError::new("injected get failure"));
        }
        value
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        let result = self.inner.set(reference, value);
        if result.is_ok() {
            *self.sets_done.lock().expect("guard gate lock") += 1;
        }
        result
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        self.inner.delete(reference)
    }

    fn os_keyring_unreachable(&self, reference: &CredentialReference) -> bool {
        self.inner.os_keyring_unreachable(reference)
    }
}

/// App-side twin of the CLI's
/// `search_set_rollback_guard_read_failure_is_surfaced_not_skipped`: the GUI
/// recovery hook's shared peer guard propagates a
/// guard-READ failure via `?`, and only the CLI lane pinned that arm. The
/// failed save must SURFACE the guard failure (appended to the save error),
/// never silently skip the rollback — a silent skip would report a clean save
/// failure while the keyring may hold either the failed save's secret or a
/// peer's newer commit, with no restore/delete ever run.
#[cfg(unix)]
#[test]
fn commit_failure_guard_read_failure_is_surfaced_not_skipped() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("save-model-guard-read-failure", || {
        seed_model_deletion_prefs(&[model_deletion_test_model("m-r", true)]);
        let store = GuardReadFailsAfterSet::gating_after(1);
        store.seed("pinvou3-model-api-key:model:m-r", "sk-old");
        // A concurrent writer commits its own secret right after this save's
        // write, before the commit fails — exactly the peer the guard exists
        // to notice. The guard's read then fails, so the conservative
        // contract is to leave the reference alone and SAY SO.
        store.arm_peer_commit_after_set("pinvou3-model-api-key:model:m-r", "sk-peer");

        let mut model = model_deletion_test_model("m-r", true);
        model.api_key = "sk-new".to_string();
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err — a panic on the
        // unexpected-success path used to leak the read-only data dir past
        // with_temp_home's silent cleanup (the CLI twins already ordered it
        // this way).
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(
            error.starts_with("save_model: [refusal:credential_recovery_failed] "),
            "a failed credential rollback must carry its own refusal code, not \
             settings_write_failed: {error}"
        );
        assert_single_refusal_wrap(&error);
        assert!(error.contains("save settings failed"), "{error}");
        assert!(
            error.contains("credential recovery failed"),
            "the failed guard read must be surfaced next to the save error, not silently \
             skipped: {error}"
        );
        assert!(
            error.contains("injected get failure"),
            "the recovery clause must name the backend read failure: {error}"
        );
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            !ops.contains(&"set:pinvou3-model-api-key:model:m-r=sk-old".to_string()),
            "the skipped restore must not rewrite the reference: {ops:?}"
        );
        assert!(
            !ops.iter().any(|op| op.starts_with("delete:")),
            "the skipped rollback must not have deleted anything either: {ops:?}"
        );
        let reference = crate::platform::credential_store::CredentialReference::for_model("m-r");
        assert_eq!(
            store.backend_value(&reference),
            Some("sk-peer".to_string()),
            "the skipped rollback must leave the peer's newer committed secret untouched"
        );
    });
}

// ---- destination check judges the FINAL normalized identity (r9 review P2,
// the triple-suffix witness: each pipeline stage strips one suffix, so the
// locked check compared an intermediate url while persistence landed at the
// bare identity) ----

#[test]
fn destination_check_rejects_a_triple_suffix_edit_at_the_final_identity() {
    crate::platform::test_support::with_temp_home("save-dest-triple-suffix", || {
        let mut a = model_deletion_test_model("m-a", false);
        a.base_url = "https://example.test/other".to_string();
        let mut b = model_deletion_test_model("m-b", false);
        b.base_url = "https://example.test/v1".to_string();
        seed_model_deletion_prefs(&[a, b]);

        // Edit m-a onto B's identity spelled with THREE stacked suffixes:
        // normalize_model_record strips one, destination_conflicts must fold
        // the rest (canonical_url_key is idempotent) and land on B's /v1.
        let mut edited = model_deletion_test_model("m-a", false);
        edited.base_url =
            "https://example.test/v1/chat/completions/chat/completions/chat/completions"
                .to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        let error = super::settings::save_model_inner(edited, None, &store)
            .expect_err("the triple-suffix edit must conflict at the final identity");

        assert!(
            error.contains("another model already exists"),
            "the error must name the destination conflict: {error}"
        );
        let prefs = UserPrefs::load();
        assert_eq!(prefs.advanced.saved_models.len(), 2, "no third record");
        assert_eq!(
            prefs.model_by_id("m-a").expect("m-a survives").base_url,
            "https://example.test/other",
            "the refused edit must not persist"
        );
        assert_eq!(
            prefs.model_by_id("m-b").expect("m-b survives").base_url,
            "https://example.test/v1",
            "the occupied identity is untouched"
        );
    });
}

// ---- search credential deletion ordering (search settings save commits before the keyring) ----

use crate::platform::prefs::{SearchCredential, SearchProvider};

fn search_deletion_credential(action: Option<CredentialEditAction>) -> SearchCredential {
    SearchCredential {
        credential_ref: Some(SearchProvider::Tavily.credential_reference()),
        credential_state: CredentialState::Configured,
        has_secret: true,
        credential_action: action,
        ..Default::default()
    }
}

fn search_deletion_payload(action: Option<CredentialEditAction>) -> SearchPrefs {
    SearchPrefs {
        provider: SearchProvider::Tavily,
        enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
        api_key: None,
        credentials: [(SearchProvider::Tavily, search_deletion_credential(action))]
            .into_iter()
            .collect(),
    }
}

fn seed_search_deletion_prefs() {
    UserPrefs::update_transaction(|prefs| {
        prefs.migrate_models();
        prefs.search = search_deletion_payload(None);
        Ok(())
    })
    .expect("seed search deletion prefs");
}

#[test]
fn persist_search_settings_commits_before_the_deferred_keyring_delete() {
    crate::platform::test_support::with_temp_home("search-delete-order", || {
        seed_search_deletion_prefs();
        let search = search_deletion_payload(Some(CredentialEditAction::Delete));
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_delete();

        // With the keyring delete failing, Ok + a committed removal is only
        // reachable when the prefs save landed BEFORE the delete attempt: the
        // reverted ordering runs the delete inside the transaction, where its
        // failure aborts the save (and records the keyring op).
        super::settings::persist_search_settings_inner(search, &store)
            .expect("the save must succeed");

        let prefs = UserPrefs::load();
        let credential = prefs.search.credentials.get(&SearchProvider::Tavily);
        // SearchPrefs::normalize retains out the secretless/refless entry, so
        // absence on disk is what a committed delete must produce.
        assert!(
            credential.is_none(),
            "the deleted credential must not survive in prefs: {:?}",
            credential
        );
        assert_eq!(
            store.ops(),
            vec!["delete:pinvou3-search-api-key:search:tavily".to_string()],
            "exactly one deferred keyring delete, attempted after the commit"
        );
    });
}

#[test]
fn persist_search_settings_failure_leaves_the_deferred_delete_unrun() {
    crate::platform::test_support::with_temp_home("search-delete-abort", || {
        seed_search_deletion_prefs();
        let mut search = search_deletion_payload(Some(CredentialEditAction::Delete));
        search.credentials.insert(
            SearchProvider::Bocha,
            SearchCredential {
                api_key: "sk-test-secret-1234567890".to_string(),
                credential_action: Some(CredentialEditAction::Replace),
                ..Default::default()
            },
        );
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_set();

        // A sibling provider's keyring set failure aborts the whole transaction;
        // the already-captured Tavily delete must stay unrun, or Tavily would be
        // left configured-but-secretless on disk.
        let error = super::settings::persist_search_settings_inner(search, &store)
            .expect_err("the failing sibling set must fail the save");

        assert!(error.contains("credential store unavailable"), "{error}");
        // Round-51 review: the Replace lane now CAPTURES before the write
        // (the first authoritative read) and the commit-failure hook runs
        // the shared peer-guarded restore for the armed record (the second
        // authoritative read — the failed set wrote nothing, so the guard
        // leaves the reference alone). What must stay absent is the KEYRING
        // DELETE: the aborted save leaves Tavily configured on disk.
        assert_eq!(
            store.ops(),
            vec![
                "get_authoritative".to_string(),
                "set:pinvou3-search-api-key:search:bocha=sk-test-secret-1234567890".to_string(),
                "get_authoritative".to_string(),
            ],
            "the aborted save must record the Replace capture, the failed sibling set and the \
             restore's peer check — and NO keyring delete: {:?}",
            store.ops()
        );
        let prefs = UserPrefs::load();
        let credential = prefs
            .search
            .credentials
            .get(&SearchProvider::Tavily)
            .expect("the aborted save must leave the provider configured in prefs");
        assert_eq!(credential.credential_state, CredentialState::Configured);
        assert!(credential.has_secret);
    });
}

// The injection mechanism (read-only PINVOU3_HOME directory) only exists on
// Unix: 0o555 blocks the save's tmp+rename there, while Windows ignores the
// directory read-only attribute — and the unix permission APIs this needs do
// not compile on Windows at all. The platform-independent abort direction
// (a failing in-transaction step keeps the deferred delete unrun) stays
// pinned for every OS by persist_search_settings_failure_leaves_the_
// deferred_delete_unrun above.
#[cfg(unix)]
#[test]
fn persist_search_settings_disk_failure_leaves_the_deferred_delete_unrun() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("search-delete-disk-fail", || {
        seed_search_deletion_prefs();
        let search = search_deletion_payload(Some(CredentialEditAction::Delete));
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        // A read-only PINVOU3_HOME fails the save's disk write AFTER the closure
        // captured the deferred delete — the one abort direction where the
        // post-commit hook placement (the hook runs only after save_unlocked
        // succeeded, no matter that the closure already captured the delete) is
        // the only thing keeping the keyring delete unrun.
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // Round-7 review: restore BEFORE expect_err (same panic-path
        // ordering as the save_model_inner sites above).
        let result = super::settings::persist_search_settings_inner(search, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        assert!(
            store.ops().is_empty(),
            "the aborted save must run no keyring op, deferred delete included: {:?}",
            store.ops()
        );
        let prefs = UserPrefs::load();
        let credential = prefs
            .search
            .credentials
            .get(&SearchProvider::Tavily)
            .expect("the aborted save must leave the provider configured in prefs");
        assert_eq!(credential.credential_state, CredentialState::Configured);
        assert!(credential.has_secret);
    });
}

// ---- round-51 review: the GUI lanes derive from the STORED pointer and arm
// the shared commit-failure restore on every keyring write ----

/// A Replace over an existing record must capture, overwrite, and save the
/// pointer at the slot the OLD RECORD names — not at the incoming payload's
/// `credential_reference()` synthesis. A stale form payload (no pointer)
/// used to send the write to the deterministic slot while the live secret
/// sat at the legacy/noncanonical stored slot: the old secret was orphaned
/// and the capture read a slot that holds nothing.
#[test]
fn replace_overwrites_the_stored_pointer_not_a_synthesized_slot() {
    crate::platform::test_support::with_temp_home("replace-stored-pointer", || {
        let legacy = serde_json::json!({
            "service": "pinvou3-model-api-key",
            "account": "model:legacy-m-r",
            "version": 1
        });
        let mut old_json = serde_json::json!({
            "id": "m-r",
            "name": "Model m-r",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com",
            "credential_ref": legacy,
            "credential_state": "configured",
            "has_secret": true
        });
        old_json["api_key"] = serde_json::json!("");
        let old: SavedModel = serde_json::from_value(old_json).expect("fixture model");
        seed_model_deletion_prefs(std::slice::from_ref(&old));
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-model-api-key:model:legacy-m-r", "sk-old");

        // The stale-payload shape: the form sends no pointer at all — the
        // old record's stored pointer must still win.
        let mut model = model_deletion_test_model("m-r", false);
        model.api_key = "sk-new".to_string();

        let (saved, _deferred, _restore) =
            super::settings::apply_model_credential(model, Some(&old), &store)
                .expect("the stored-pointer replace succeeds");

        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:legacy-m-r=sk-new".to_string()),
            "the overwrite must land at the stored slot: {ops:?}"
        );
        assert!(
            ops.iter().all(|op| !op.contains("model:m-r")),
            "the synthesized slot must not be touched: {ops:?}"
        );
        assert_eq!(
            saved.credential_ref.as_ref().map(|r| r.account.clone()),
            Some("model:legacy-m-r".to_string()),
            "the stored pointer is kept, not re-synthesized"
        );
    });
}

/// KeepExisting on a FRESH id with a typed key matches the Replace fresh-id
/// arm: capture runs first (deleting verified-absent write on a failed commit
/// when prior was absent, restoring prior orphan when present).
#[cfg(unix)]
#[test]
fn keep_existing_fresh_key_captures_and_arms_restore() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("keep-existing-fresh-key", || {
        seed_model_deletion_prefs(&[]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let mut model = model_deletion_test_model("m-fresh", false);
        model.api_key = "sk-new".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // The fault must be INDUCED before the save is meaningful: on a host
        // that does not enforce the mode (running as root) the persist would
        // succeed and nothing can be pinned here — skip via early return,
        // never by treating the un-induced probe as evidence (the provider
        // lane's convention).
        let fault_induced = std::fs::write(
            crate::platform::paths::pinvou3_home().join(".persist-fault-probe"),
            b"x",
        )
        .is_err();
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        let capture = ops
            .iter()
            .position(|op| op == "get_authoritative")
            .expect("the fresh-id KeepExisting write must capture authoritatively: {ops:?}");
        let set = ops
            .iter()
            .position(|op| op.starts_with("set:"))
            .expect("the typed key must reach store.set: {ops:?}");
        assert!(
            capture < set,
            "the authoritative capture must precede the write: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:m-fresh=sk-new".to_string()),
            "the key must have been written before the commit failed: {ops:?}"
        );
        assert!(
            ops.contains(&"delete:pinvou3-model-api-key:model:m-fresh".to_string()),
            "the verified-absent restore must delete the failed save's write: {ops:?}"
        );
    });
}

/// The fresh-id KeepExisting+key carve-out: with no previous record there is
/// nothing to verify, so an unreachable OS keyring must not refuse a first
/// key (matching Replace's fresh-id arm and the search/CLI upsert gate).
#[test]
fn keep_existing_fresh_key_proceeds_on_an_unreachable_keyring() {
    crate::platform::test_support::with_temp_home("keep-existing-fresh-unreachable", || {
        seed_model_deletion_prefs(&[]);
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();
        let mut model = model_deletion_test_model("m-fresh-outage", false);
        model.api_key = "sk-fresh-outage".to_string();
        model.credential_action = Some(CredentialEditAction::KeepExisting);

        let saved_id = super::settings::save_model_inner(model, None, &store)
            .expect("a fresh-id KeepExisting key must proceed on an unreachable keyring");
        assert_eq!(saved_id.as_str(), "m-fresh-outage");
        assert!(
            store.ops().iter().any(|op| op.starts_with("set:")),
            "the fresh key must reach the keyring write: {:?}",
            store.ops()
        );
    });
}

/// A Replace over a record with a STORED pointer commits the full contract
/// end-to-end: the capture reads the pointer authoritatively, the write
/// lands at the pointer, and the failed commit's restore puts the PREVIOUS
/// value back AT THAT SLOT through the shared peer-guarded restore (the
/// Previous arm). The KeepExisting and search-lane pins cover their arms;
/// this is the combination pin the round-51 review found missing: a model
/// Replace whose commit fails must leave the legacy slot holding exactly
/// the previous secret, never the failed save's key, and never at the
/// synthesized slot.
#[cfg(unix)]
#[test]
fn replace_over_stored_pointer_restores_the_previous_value_on_commit_failure() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("replace-pointer-restore", || {
        let legacy = serde_json::json!({
            "service": "pinvou3-model-api-key",
            "account": "model:legacy-m-rr",
            "version": 1
        });
        let mut old_json = serde_json::json!({
            "id": "m-rr",
            "name": "Model m-rr",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com",
            "credential_ref": legacy,
            "credential_state": "configured",
            "has_secret": true
        });
        old_json["api_key"] = serde_json::json!("");
        let old: SavedModel = serde_json::from_value(old_json).expect("fixture model");
        seed_model_deletion_prefs(std::slice::from_ref(&old));
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-model-api-key:model:legacy-m-rr", "sk-old");

        let mut model = model_deletion_test_model("m-rr", false);
        model.api_key = "sk-new".to_string();
        model.credential_action = Some(CredentialEditAction::Replace);

        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // The fault must be INDUCED before the save is meaningful: on a host
        // that does not enforce the mode (running as root) the persist would
        // succeed and nothing can be pinned here — skip via early return,
        // never by treating the un-induced probe as evidence (the provider
        // lane's convention).
        let fault_induced = std::fs::write(
            crate::platform::paths::pinvou3_home().join(".persist-fault-probe"),
            b"x",
        )
        .is_err();
        let result = super::settings::save_model_inner(model, None, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"get_authoritative".to_string()),
            "the Replace must capture the pointer's secret first (authoritative read): {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:legacy-m-rr=sk-new".to_string()),
            "the overwrite must land at the stored slot: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-model-api-key:model:legacy-m-rr=sk-old".to_string()),
            "the failed commit's Previous-arm restore must put the previous value back at \
             the stored slot: {ops:?}"
        );
        assert!(
            ops.iter().all(|op| !op.contains("model:m-rr")),
            "the synthesized slot must not be touched by write or restore: {ops:?}"
        );
    });
}

/// The search settings save's Replace lane runs the same capture/restore
/// contract (round-51 review): the capture reads the STORED pointer
/// authoritatively before the migration's write, and a failed prefs commit
/// restores the previous key AT THAT SLOT through the shared peer-guarded
/// restore.
#[cfg(unix)]
#[test]
fn search_settings_commit_failure_restores_the_previous_key_at_the_stored_slot() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("search-replace-restore", || {
        let legacy = CredentialReference {
            service: "pinvou3-search-api-key".to_string(),
            account: "legacy:tavily".to_string(),
            version: 1,
        };
        let mut seeded = search_deletion_payload(None);
        let credential = seeded.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.credential_ref = Some(legacy.clone());
        credential.credential_state = CredentialState::Configured;
        credential.has_secret = true;
        UserPrefs::update_transaction(|prefs| {
            prefs.migrate_models();
            prefs.search = seeded;
            Ok(())
        })
        .expect("seed the legacy search credential");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-search-api-key:legacy:tavily", "sk-old-search");

        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.api_key = "sk-new-search".to_string();
        // Payload carries NO pointer: the stored legacy pointer must be
        // carried by merge_stored_pointers_for_save/sanitize to target it.
        credential.credential_ref = None;

        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        // The fault must be INDUCED before the save is meaningful: on a host
        // that does not enforce the mode (running as root) the persist would
        // succeed and nothing can be pinned here — skip via early return,
        // never by treating the un-induced probe as evidence (the provider
        // lane's convention).
        let fault_induced = std::fs::write(
            crate::platform::paths::pinvou3_home().join(".persist-fault-probe"),
            b"x",
        )
        .is_err();
        let result = super::settings::persist_search_settings_inner(search, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("the failing disk write must fail the save");

        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"get_authoritative".to_string()),
            "the Replace must capture first (authoritative read): {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:legacy:tavily=sk-new-search".to_string()),
            "the replacement must have been written at the stored slot: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:legacy:tavily=sk-old-search".to_string()),
            "the commit-failure restore must put the previous key back at the stored slot: \
             {ops:?}"
        );
        assert!(
            ops.iter().all(|op| !op.contains("search:tavily=")),
            "the synthesized slot must not be touched: {ops:?}"
        );
    });
}

/// The search Replace capture fails CLOSED: an unreadable previous secret
/// refuses the save before any keyring effect (the same doctrine the model
/// Replace arm applies), instead of collapsing into "absent" and saving
/// over a key the save could not verify.
#[test]
fn unreadable_previous_search_credential_refuses_the_save() {
    crate::platform::test_support::with_temp_home("search-replace-unreadable", || {
        seed_search_deletion_prefs();
        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.api_key = "sk-test-secret-1234567890".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_get();

        let error = super::settings::persist_search_settings_inner(search, &store)
            .expect_err("an unreadable previous secret must refuse the save");

        assert!(
            error.contains("could not be read from the keyring"),
            "the error must name the unreadable capture: {error}"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring write: {:?}",
            store.ops()
        );
    });
}

/// The search Replace capture's fresh-id carve-out (the same upsert gate
/// the CLI `settings search set` lane applies, round-51 review follow-up):
/// a Replace payload that names NO stored credential reference has no
/// previous secret to verify, so an unreachable keyring must not refuse
/// the save — the Absent-shape restore deletes only what this save writes,
/// and the write itself lands in the fallback the outage leaves readable.
/// Reverting the gate to an unconditional refusal turns this pin red.
#[test]
fn fresh_search_replace_proceeds_on_an_unreachable_keyring() {
    crate::platform::test_support::with_temp_home("search-replace-fresh-unreachable", || {
        // The FRESH shape needs no stored pointer on disk: the earlier fixture
        // seeded the canonical pointer, which the merge now correctly carries
        // (a payload cannot erase a stored pointer by sending `credential_ref:
        // null`). Start with an empty search credential table.
        UserPrefs::update_transaction(|prefs| {
            prefs.migrate_models();
            prefs.search = SearchPrefs {
                provider: SearchProvider::Tavily,
                enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
                api_key: None,
                credentials: Default::default(),
            };
            Ok(())
        })
        .expect("seed empty search credentials");
        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.credential_ref = None;
        credential.api_key = "sk-fresh-outage".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();

        super::settings::persist_search_settings_inner(search, &store).expect(
            "a first search key names no stored pointer and must proceed on an unreachable keyring",
        );

        assert!(
            store.ops().iter().any(|op| op.starts_with("set:")),
            "the fresh key must reach the keyring write: {:?}",
            store.ops()
        );
    });
}

/// The gate's other branch: a Replace over a STORED pointer on an
/// unreachable keyring refuses before any keyring effect — the ambiguous
/// miss must not read as "absent" for a credential the record still names
/// (the same verified-absence rule the CLI lane and the model Replace arm
/// apply).
#[test]
fn stored_pointer_search_replace_refuses_on_an_unreachable_keyring() {
    crate::platform::test_support::with_temp_home("search-replace-stored-unreachable", || {
        seed_search_deletion_prefs();
        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.api_key = "sk-stored-outage".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.set_keyring_unreachable();

        let error = super::settings::persist_search_settings_inner(search, &store)
            .expect_err("a pointer-backed replace on an unreachable keyring must refuse");

        assert!(
            error.contains("could not be verified"),
            "the refusal must be the shared unreachable-keyring sentence: {error}"
        );
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring write: {:?}",
            store.ops()
        );
    });
}

/// The existing-VALUE leg of the outage gate (round-16 review P2-2): a clear
/// that commits but fails its keyring cleanup removes the stored pointer
/// while the OS store still holds the old secret; during a later outage the
/// authoritative capture reads the FILE FALLBACK, so an existing fallback
/// value at the slot is proof of prior state even without a pointer. The
/// Replace used to sail through (`previous.is_some()` was only refused when a
/// pointer existed), overwriting only the fallback and reporting success —
/// the healed OS store's old value would silently take precedence again. The
/// subsequent read runs against a FRESH fake store modeling the recovered OS
/// keyring: the old value is still the effective credential, and the refused
/// save stranded nothing in the fallback to shadow it.
#[test]
fn fallback_backed_replace_without_pointer_refuses_and_survives_recovery() {
    crate::platform::test_support::with_temp_home(
        "search-replace-fallback-value-unreachable",
        || {
            // The state after a clear committed but its keyring cleanup
            // failed: the provider record and its stored pointer are gone
            // from settings, while the OS store still holds the old secret
            // and the fallback still answers the slot during an outage.
            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                prefs.search = SearchPrefs {
                    provider: SearchProvider::Tavily,
                    enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
                    api_key: None,
                    credentials: Default::default(),
                };
                Ok(())
            })
            .expect("seed the post-clear settings shape (no stored pointer)");
            let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
            let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
            credential.credential_ref = None;
            credential.api_key = "sk-outage-replace".to_string();

            let reference = SearchProvider::Tavily.credential_reference();
            let label = format!("{}:{}", reference.service, reference.account);
            let outage_store = crate::platform::credential_store::RecordingCredentialStore::new();
            outage_store.set_keyring_unreachable();
            outage_store.seed(&label, "sk-stale-fallback");

            let error = super::settings::persist_search_settings_inner(search, &outage_store)
                .expect_err("an outage replace over an existing fallback value must refuse");

            assert!(
                error.contains("could not be verified"),
                "the refusal must be the shared unreachable-keyring sentence: {error}"
            );
            assert!(
                outage_store.ops().iter().all(|op| !op.starts_with("set:")),
                "the refusal must precede the keyring/fallback write: {:?}",
                outage_store.ops()
            );

            // Subsequent read on a FRESH fake store modeling the healed OS
            // keyring: recovery's precedence is intact, and the refused save
            // left nothing behind that the recovery would shadow.
            let healed = crate::platform::credential_store::RecordingCredentialStore::new();
            healed.seed(&label, "sk-old-os");
            assert_eq!(
                healed
                    .get_authoritative(&reference)
                    .expect("the healed store reads"),
                Some("sk-old-os".to_string()),
                "after recovery the OS store's value takes precedence over the fallback"
            );
            assert_ne!(
                outage_store.cached_value(&label).as_deref(),
                Some("sk-outage-replace"),
                "the refused save must not have stranded the new key in the fallback"
            );
        },
    );
}

/// The web persist path funnels through the SAME shared capture (round-16
/// review P2-2): a Replace payload over an existing fallback value with no
/// stored pointer must refuse on an unreachable keyring there too, not only
/// on the search settings save.
#[test]
fn fallback_backed_web_replace_without_pointer_refuses_too() {
    crate::platform::test_support::with_temp_home(
        "search-replace-fallback-value-web-unreachable",
        || {
            UserPrefs::update_transaction(|prefs| {
                prefs.migrate_models();
                prefs.search = SearchPrefs {
                    provider: SearchProvider::Tavily,
                    enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
                    api_key: None,
                    credentials: Default::default(),
                };
                Ok(())
            })
            .expect("seed the post-clear settings shape (no stored pointer)");
            let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
            let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
            credential.credential_ref = None;
            credential.api_key = "sk-outage-web-replace".to_string();

            let reference = SearchProvider::Tavily.credential_reference();
            let label = format!("{}:{}", reference.service, reference.account);
            let outage_store = crate::platform::credential_store::RecordingCredentialStore::new();
            outage_store.set_keyring_unreachable();
            outage_store.seed(&label, "sk-stale-fallback");

            let error =
                super::settings::persist_web_settings_inner(web_patch(search), &outage_store)
                    .expect_err("the web path must refuse the same fallback-backed replace");

            assert!(
                error.contains("could not be verified"),
                "the refusal must be the shared unreachable-keyring sentence: {error}"
            );
            assert!(
                outage_store.ops().iter().all(|op| !op.starts_with("set:")),
                "the refusal must precede the keyring/fallback write: {:?}",
                outage_store.ops()
            );
        },
    );
}

/// The legacy top-level `search.api_key` payload is promoted into a Replace
/// credential BEFORE the capture runs, so the stored pointer's previous
/// secret is captured and restored on a failed prefs commit instead of being
/// overwritten without a rollback record.
#[cfg(unix)]
#[test]
fn legacy_top_level_search_key_is_captured_and_restored_at_the_stored_pointer() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("search-legacy-top-restore", || {
        let legacy = CredentialReference {
            service: "pinvou3-search-api-key".to_string(),
            account: "legacy:tavily".to_string(),
            version: 1,
        };
        UserPrefs::update_transaction(|prefs| {
            prefs.migrate_models();
            let mut credential = search_deletion_credential(None);
            credential.credential_ref = Some(legacy.clone());
            prefs.search = SearchPrefs {
                provider: SearchProvider::Tavily,
                enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
                api_key: None,
                credentials: [(SearchProvider::Tavily, credential)].into_iter().collect(),
            };
            Ok(())
        })
        .expect("seed the legacy search record");
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-search-api-key:legacy:tavily", "sk-old-legacy");

        // Payload carries only the legacy top-level key (credentials table
        // empty): promotion must carry the stored pointer from disk.
        let search = SearchPrefs {
            provider: SearchProvider::Tavily,
            enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
            api_key: Some("sk-new-top".to_string()),
            credentials: Default::default(),
        };
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        let fault_induced = std::fs::write(
            crate::platform::paths::pinvou3_home().join(".persist-fault-probe"),
            b"x",
        )
        .is_err();
        let result = super::settings::persist_search_settings_inner(search, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("the failing disk write must fail the save");
        assert!(error.contains("save settings failed"), "{error}");
        let ops = store.ops();
        assert!(
            ops.contains(&"get_authoritative".to_string()),
            "the promoted legacy Replace must capture first: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:legacy:tavily=sk-new-top".to_string()),
            "the top-level key must be written at the stored pointer: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:legacy:tavily=sk-old-legacy".to_string()),
            "the failed commit must restore the previous value at the stored pointer: {ops:?}"
        );
        assert!(
            ops.iter().all(|op| !op.contains("search:tavily=")),
            "the synthesized slot must not be touched: {ops:?}"
        );
    });
}

/// A payload-supplied `credential_ref` must never redirect a search write:
/// when the stored record names no pointer, the fresh key synthesizes the
/// deterministic slot, ignoring the payload's (bogus) reference.
#[test]
fn payload_search_ref_is_ignored_when_the_stored_record_has_none() {
    crate::platform::test_support::with_temp_home("search-ignore-payload-ref", || {
        UserPrefs::update_transaction(|prefs| {
            prefs.migrate_models();
            prefs.search = SearchPrefs {
                provider: SearchProvider::Tavily,
                enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
                api_key: None,
                credentials: Default::default(),
            };
            Ok(())
        })
        .expect("seed empty search credentials");
        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        let credential = search.credentials.get_mut(&SearchProvider::Tavily).unwrap();
        credential.credential_ref = Some(CredentialReference::for_model("bogus"));
        credential.api_key = "sk-ignore-ref".to_string();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();

        super::settings::persist_search_settings_inner(search, &store).expect("the save succeeds");
        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:search:tavily=sk-ignore-ref".to_string()),
            "the write must go to the deterministic slot: {ops:?}"
        );
        assert!(
            ops.iter().all(|op| !op.contains("model:bogus")),
            "the payload's foreign-service ref must not be touched: {ops:?}"
        );
    });
}

#[test]
fn persist_search_settings_ignores_a_forged_client_credential_ref() {
    crate::platform::test_support::with_temp_home("search-forged-ref", || {
        seed_search_deletion_prefs();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-search-api-key:search:tavily", "sk-search-old");
        let forged = crate::platform::credential_store::CredentialReference {
            service: "pinvou3-model-api-key".to_string(),
            account: "model:m-victim".to_string(),
            version: 1,
        };
        store.seed("pinvou3-model-api-key:model:m-victim", "sk-model-victim");
        let mut search = search_deletion_payload(Some(CredentialEditAction::Delete));
        search
            .credentials
            .get_mut(&SearchProvider::Tavily)
            .unwrap()
            .credential_ref = Some(forged.clone());

        super::settings::persist_search_settings_inner(search, &store)
            .expect("the delete commits against the stored provider reference");

        let ops = store.ops();
        assert!(
            ops.contains(&"delete:pinvou3-search-api-key:search:tavily".to_string()),
            "the provider's own deterministic reference is deleted: {ops:?}"
        );
        assert!(
            !ops.iter().any(|op| op.contains("pinvou3-model-api-key")),
            "a forged cross-service reference must never be deleted: {ops:?}"
        );
        assert_eq!(
            store
                .get_authoritative(&forged)
                .expect("victim read succeeds"),
            Some("sk-model-victim".to_string()),
            "the unrelated model secret must survive untouched"
        );
    });
}

#[cfg(unix)]
#[test]
fn persist_search_settings_commit_failure_restores_previous_secret() {
    use std::os::unix::fs::PermissionsExt as _;
    crate::platform::test_support::with_temp_home("search-replace-restore", || {
        seed_search_deletion_prefs();
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.seed("pinvou3-search-api-key:search:tavily", "sk-search-old");
        let mut search = search_deletion_payload(Some(CredentialEditAction::Replace));
        search
            .credentials
            .get_mut(&SearchProvider::Tavily)
            .unwrap()
            .api_key = "sk-search-new".to_string();

        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("make PINVOU3_HOME read-only");
        let result = super::settings::persist_search_settings_inner(search, &store);
        std::fs::set_permissions(
            crate::platform::paths::pinvou3_home(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("restore PINVOU3_HOME permissions");
        let error = result.expect_err("the failing disk write must fail the save");
        assert!(error.contains("save settings failed"), "{error}");

        let ops = store.ops();
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:search:tavily=sk-search-new".to_string()),
            "the replacement must have been written before the commit failed: {ops:?}"
        );
        assert!(
            ops.contains(&"set:pinvou3-search-api-key:search:tavily=sk-search-old".to_string()),
            "the in-lock recovery hook must restore the previous search secret: {ops:?}"
        );
        let reference = SearchProvider::Tavily.credential_reference();
        assert_eq!(
            store
                .get_authoritative(&reference)
                .expect("backend read succeeds"),
            Some("sk-search-old".to_string()),
            "the old secret must be live after the failed save"
        );
    });
}

fn web_patch(search: SearchPrefs) -> super::settings::WebSettingsPatch {
    super::settings::WebSettingsPatch {
        memory_enabled: None,
        search: Some(search),
    }
}

fn web_deletion_patch(action: Option<CredentialEditAction>) -> super::settings::WebSettingsPatch {
    web_patch(search_deletion_payload(action))
}

#[test]
fn persist_web_settings_commits_before_the_deferred_keyring_delete() {
    crate::platform::test_support::with_temp_home("web-delete-order", || {
        seed_search_deletion_prefs();
        let patch = web_deletion_patch(Some(CredentialEditAction::Delete));
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        store.fail_delete();

        // Web clients carry the same Delete action through WebSettingsPatch.search
        // (web_access_update_settings), so the web persist path must obey the
        // identical ordering: commit first, then attempt the deferred delete —
        // with the delete failing, Ok + a committed removal is only reachable
        // when the save landed first.
        super::settings::persist_web_settings_inner(patch, &store).expect("the save must succeed");

        let prefs = UserPrefs::load();
        // SearchPrefs::normalize retains out the secretless/refless entry, so
        // absence on disk is what a committed delete must produce.
        assert!(
            !prefs
                .search
                .credentials
                .contains_key(&SearchProvider::Tavily),
            "the deleted credential must not survive in prefs"
        );
        assert_eq!(
            store.ops(),
            vec!["delete:pinvou3-search-api-key:search:tavily".to_string()],
            "exactly one deferred keyring delete, attempted after the commit"
        );
    });
}

// ---- deferred delete vs a concurrent replacement of the same credential ----
//
// The post-commit delete must share the USER_PREFS_LOCK serialization with
// credential replacement writes (which run their keyring set inside the
// transaction, under the same lock). Otherwise two overlapping saves can run
// as: A commits Delete and pauses before cleanup, B sets a fresh secret for
// the same deterministic provider reference and commits Configured, A resumes
// and destroys B's secret — both saves succeed while prefs describe a
// configured provider whose secret is gone.

use crate::platform::credential_store::{
    CredentialError, CredentialReference, MemoryCredentialStore,
};

const BARRIER_REPLACEMENT_KEY: &str = "tvly-replacement-1234567890";
const BARRIER_ORIGINAL_KEY: &str = "tvly-original-1234567890";

/// Pause point between a committed save and its deferred keyring removal:
/// `delete` first reports "starting" on a channel, then blocks until the test
/// opens the gate, and only then forwards to the real in-memory store. Every
/// other op forwards untouched, so the replacement save runs at full speed.
struct GatedDeleteStore {
    inner: MemoryCredentialStore,
    delete_started: std::sync::mpsc::Sender<()>,
    gate: DeleteGate,
}

#[derive(Clone, Default)]
struct DeleteGate(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl DeleteGate {
    fn open(&self) {
        let (lock, signal) = &*self.0;
        *lock.lock().expect("delete gate lock") = true;
        signal.notify_all();
    }

    fn wait(&self) {
        let (lock, signal) = &*self.0;
        let mut open = lock.lock().expect("delete gate lock");
        while !*open {
            open = signal.wait(open).expect("delete gate signal");
        }
    }
}

impl CredentialStore for GatedDeleteStore {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        self.inner.get(reference)
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        self.inner.set(reference, value)
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        // Deterministic barrier: by the time the test observes this signal the
        // save has committed (the delete is post-commit by construction on
        // both the fixed and the racy ordering), and the removal stays paused
        // until the gate opens.
        let _ = self.delete_started.send(());
        self.gate.wait();
        self.inner.delete(reference)
    }
}

fn search_replacement_payload(key: &str) -> SearchPrefs {
    SearchPrefs {
        provider: SearchProvider::Tavily,
        enabled_providers: vec![SearchProvider::Bing, SearchProvider::Tavily],
        api_key: None,
        credentials: [(
            SearchProvider::Tavily,
            SearchCredential {
                api_key: key.to_string(),
                credential_action: Some(CredentialEditAction::Replace),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
    }
}

fn barrier_store() -> (
    std::sync::Arc<GatedDeleteStore>,
    DeleteGate,
    std::sync::mpsc::Receiver<()>,
) {
    let inner = MemoryCredentialStore::default();
    inner
        .set(
            &SearchProvider::Tavily.credential_reference(),
            BARRIER_ORIGINAL_KEY,
        )
        .expect("seed the original keyring secret");
    let (delete_started, delete_started_rx) = std::sync::mpsc::channel();
    let gate = DeleteGate::default();
    let store = std::sync::Arc::new(GatedDeleteStore {
        inner,
        delete_started,
        gate: gate.clone(),
    });
    (store, gate, delete_started_rx)
}

/// Drives the reviewer's interleaving deterministically: A's deferred delete
/// is observed paused after its save committed, B's replacement of the same
/// provider reference then runs, and the gate is released in the order each
/// ordering allows — replacement first on the racy ordering (which must fail
/// the final assertions red), delete first under the fixed serialization.
/// Channel signal + gate, no timing: whichever branch runs, the interleaving
/// is forced, not raced.
fn run_delete_replacement_barrier(
    label: &str,
    save_a_delete: impl FnOnce() -> Result<UserPrefs, String> + Send + 'static,
    save_b_replace: impl FnOnce() -> Result<UserPrefs, String> + Send + 'static,
    store: std::sync::Arc<GatedDeleteStore>,
    gate: DeleteGate,
    delete_started: std::sync::mpsc::Receiver<()>,
) {
    let reference = SearchProvider::Tavily.credential_reference();
    let a = std::thread::spawn(save_a_delete);
    // Deterministic pause: this returns only once A's save committed and its
    // deferred delete is blocked before the keyring removal.
    delete_started
        .recv()
        .expect("the deferred delete must start once A's save committed");

    let b = std::thread::spawn(save_b_replace);
    if crate::platform::prefs::UserPrefs::user_prefs_lock_free_for_test() {
        // Racy ordering: the deferred delete runs OUTSIDE the prefs lock, so
        // B's replacement commits first; resuming A's delete afterwards then
        // destroys B's fresh secret and the final assertions fail red.
        b.join()
            .unwrap()
            .expect("B's replacement save must succeed");
        gate.open();
    } else {
        // Fixed ordering: the deferred delete runs INSIDE the prefs-lock
        // critical section, so B's replacement is blocked on the lock until
        // the delete finished; opening the gate now lands the delete strictly
        // before B's keyring write.
        gate.open();
        b.join()
            .unwrap()
            .expect("B's replacement save must succeed");
    }
    a.join().unwrap().expect("A's delete save must succeed");

    let secret = store.inner.get(&reference).unwrap();
    let configured = UserPrefs::load()
        .search
        .credentials
        .get(&SearchProvider::Tavily)
        .map(|credential| credential.credential_state == CredentialState::Configured)
        .unwrap_or(false);
    assert_eq!(
        secret.as_deref(),
        Some(BARRIER_REPLACEMENT_KEY),
        "{label}: B's committed secret must survive A's deferred delete"
    );
    assert!(
        configured,
        "{label}: the replacement must leave the provider configured in prefs"
    );
}

#[test]
fn search_settings_deferred_delete_serializes_with_a_concurrent_replacement() {
    crate::platform::test_support::with_temp_home("search-delete-replace-race", || {
        seed_search_deletion_prefs();
        let (store, gate, delete_started) = barrier_store();
        let a_store = store.clone();
        let b_store = store.clone();

        run_delete_replacement_barrier(
            "save_search_settings",
            move || {
                super::settings::persist_search_settings_inner(
                    search_deletion_payload(Some(CredentialEditAction::Delete)),
                    a_store.as_ref(),
                )
            },
            move || {
                super::settings::persist_search_settings_inner(
                    search_replacement_payload(BARRIER_REPLACEMENT_KEY),
                    b_store.as_ref(),
                )
            },
            store,
            gate,
            delete_started,
        );
    });
}

#[test]
fn web_settings_deferred_delete_serializes_with_a_concurrent_replacement() {
    crate::platform::test_support::with_temp_home("web-delete-replace-race", || {
        seed_search_deletion_prefs();
        let (store, gate, delete_started) = barrier_store();
        let a_store = store.clone();
        let b_store = store.clone();

        run_delete_replacement_barrier(
            "save_web_settings",
            move || {
                super::settings::persist_web_settings_inner(
                    web_patch(search_deletion_payload(Some(CredentialEditAction::Delete))),
                    a_store.as_ref(),
                )
            },
            move || {
                super::settings::persist_web_settings_inner(
                    web_patch(search_replacement_payload(BARRIER_REPLACEMENT_KEY)),
                    b_store.as_ref(),
                )
            },
            store,
            gate,
            delete_started,
        );
    });
}

/// Round-54 audit A5 wiring pin (round-1 review m5: per-command labels and
/// ordering, not file-level markers — the file-granular form was
/// satisfiable by unrelated joins, e.g. interaction.rs's spawn_blocking
/// check passed on the pre-existing set_super_permission join while
/// accept_plan's was unwrapped, and a NEW bare command in a pinned file
/// stayed green): the settings transaction holds the cross-process
/// settings.json.lock across keychain I/O (a CLI `models` command parked
/// at a keychain prompt can hold it for minutes), so these command bodies
/// must reach it only through a blocking-worker join. Comment lines are
/// stripped so prose cannot satisfy it. Round-2 review m1: the scan also
/// stops at each file's test module and strips trailing comments, so a
/// needle cannot be satisfied from #[cfg(test)] code or a comment, and
/// the pet arm is scoped to the set_pet_enabled body.
#[test]
fn settings_transaction_commands_join_off_the_runtime() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            // Strip trailing `//` comments too: only real code can satisfy
            // a needle (the needles contain no `//`, so a cut can only
            // under-match, never over-match).
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    // Per-command needles: each settings-transaction command names itself
    // in its join label (the settings family's convention), and
    // accept_plan's commit joins through spawn_blocking with the claim
    // moved into the closure.
    let interaction = code(include_str!("interaction.rs"));
    for needle in [
        "join_blocking(\"confirm_code_yolo\"",
        "join_blocking(\"set_mode_default\"",
    ] {
        assert!(
            interaction.contains(needle),
            "interaction.rs lost its per-command join: {needle}"
        );
    }
    assert!(
        interaction.contains("spawn_blocking(move || plan_claim.commit())"),
        "accept_plan's commit must run on a blocking worker"
    );
    for (source, label, name) in [
        (
            include_str!("voice.rs"),
            "join_blocking(\"set_voice_shortcut_enabled\"",
            "voice.rs",
        ),
        (
            include_str!("global_shortcut.rs"),
            "join_blocking(\"set_global_shortcut_config\"",
            "global_shortcut.rs",
        ),
        (
            include_str!("computer_use.rs"),
            "join_blocking(\"computer_use_set_enabled\"",
            "computer_use.rs",
        ),
    ] {
        assert!(
            code(source).contains(label),
            "{name} lost its per-command join: {label}"
        );
    }
    // pet_window: the transaction must sit INSIDE the blocking closure —
    // ordering scoped to the set_pet_enabled body (round-2 m1: a bare
    // spawn_blocking anywhere before the function used to satisfy the
    // whole-file ordering form).
    let pet_window = code(include_str!("../../features/pet/pet_window.rs"));
    let body_start = pet_window
        .find("fn set_pet_enabled")
        .expect("pet_window.rs must define set_pet_enabled");
    let body = &pet_window[body_start..];
    let spawn_at = body
        .find("spawn_blocking")
        .expect("set_pet_enabled must join its settings transaction");
    let txn_at = body
        .find("update_transaction")
        .expect("set_pet_enabled must run the settings transaction");
    assert!(
        spawn_at < txn_at,
        "set_pet_enabled must run the settings transaction inside its blocking worker"
    );
}

/// The draft-default switch must PROPAGATE the persistence failure to the
/// wire (review JensenChen28 5780647695 + zhuowp 5780927743 second finding):
/// the log-only tolerance answered `Ok(stale defaults)`, so both IPC
/// bridges filed the old default while the frontend drew the draft chip as
/// the target — the switch was never durable and a session materialized
/// afterwards ran the OLD posture. The store-level behavior lives in
/// sessions tests (`set_mode_default_persist_failure_propagates_and_keeps_mirror`);
/// this pins the command-layer wiring — the `?` on the store call inside
/// the join closure, comment-stripped, from a file that cannot match its
/// own needle (same rules as the settings-transaction join pin above).
/// Mutation (red): dropping the `?` (log-only form) fails the assert.
#[test]
fn set_mode_default_command_propagates_persist_failure() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let interaction = code(include_str!("interaction.rs"));
    let join = interaction
        .find("join_blocking(\"set_mode_default\"")
        .expect("the set_mode_default command must join its settings transaction");
    // Round-5 review：窗口裁到本命令体结束（下一个命令项）——无界尾扫会让
    // 后续其他命令里出现第二个 set_mode_default 写点也满足本断言（假绿）。
    let body_raw = &interaction[join..];
    let body = &body_raw[..body_raw
        .find("\n#[tauri::command]")
        .unwrap_or(body_raw.len())];
    assert!(
        body.contains("store.set_mode_default(lane, mode)?;"),
        "set_mode_default must propagate the persist failure with `?` (no Ok(stale defaults) answer)"
    );
}

/// The set_global_shortcut_config committed-persist arm must compose the
/// wire result from the PERSISTED prefs, not the apply outcome (review
/// round 3, both lanes): a disabled save's outcome carries no accelerator,
/// and a `from_outcome` there would strand the just-saved combo — both UI
/// mirrors skip a null response, so the next toggle re-submits the stale
/// combo over this save. The composition helper has its own unit test in
/// the command file; this pins the WIRING, from a file that cannot match
/// its own needle. Comment lines are stripped and the scan stops at the
/// test module, so prose or #[cfg(test)] code cannot satisfy it (same
/// rules as settings_transaction_commands_join_off_the_runtime).
#[test]
fn global_shortcut_persist_arm_reports_the_persisted_accelerator() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let source = code(include_str!("global_shortcut.rs"));
    assert!(
        source.contains(
            "Ok(persisted) => Ok(GlobalShortcutApplyResult::persisted(outcome, persisted)),"
        ),
        "the committed-persist arm must report the persisted prefs' accelerator"
    );
}

/// The persist gate IS the contract (review round 5): Invalid and Conflict
/// must return BEFORE the settings transaction — a conflict outcome that
/// reaches the transaction would persist enabled=true plus the accelerator
/// while nothing is registered, exactly the "prefs must describe the still-
/// active state" violation the predicate's unit test documents. That unit
/// test cannot see the gate, so this pins the wiring: gate → early return →
/// transaction, comment-stripped, from a file that cannot match its own
/// needle.
#[test]
fn global_shortcut_persist_gate_precedes_the_transaction() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let source = code(include_str!("global_shortcut.rs"));
    let gate = source
        .find("if !should_persist(outcome.status) {")
        .expect("the persist gate must decide before the transaction");
    let early_return = source
        .find("return Ok(GlobalShortcutApplyResult::from_outcome(outcome));")
        .expect("non-persisting outcomes must return before the transaction");
    let persist = source
        .find("UserPrefs::update_transaction")
        .expect("the command must run the settings transaction");
    assert!(
        gate < early_return && early_return < persist,
        "the gate's early return must precede the settings transaction"
    );
}

/// The persist path must store the CANONICAL accelerator (the raw input may
/// be an alias spelling or friendly case), and a disable with unparsable
/// input must fail validation only when ENABLING — the enable-side early
/// invalid is what keeps the lazy parse from rejecting a legitimate disable
/// (review round 5). Both live in the command file; pinned from here so the
/// needles cannot match their own asserts.
#[test]
fn global_shortcut_persist_writes_and_lazy_parse_stay_pinned() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let source = code(include_str!("global_shortcut.rs"));
    assert!(
        source.contains("prefs.global_shortcut_accelerator = canonical.clone();"),
        "the transaction must persist the canonical accelerator, not the raw input"
    );
    assert!(
        source.contains(
            "Err(message) if enabled => return Ok(GlobalShortcutApplyResult::invalid(message))"
        ),
        "an unparsable accelerator must fail the request only when enabling"
    );
}

// ── Tri-mode: mode 写命令的目标会话门（ensure_mode_target_session） ──────

/// `set_session_mode` / `set_ask_on_guardrail` 的目标会话门：id 形状 + 会话
/// 存在两道校验（`set_multi_agent_mode` 同款，无 aux 限制）。校验失败必须
/// Err，且**不得**铸造 mode 条目或写 `_ask_on_guardrail.json` sidecar——
/// 命令层在任何写动作之前调本门，这里钉住门本身的行为与无副作用。
#[test]
fn mode_target_gate_rejects_bogus_ids_without_side_effects() {
    crate::platform::test_support::with_temp_home("mode-target-gate", || {
        let store = SessionStore::boot().expect("boot");
        let sidecar = crate::platform::paths::sessions_root().join("_ask_on_guardrail.json");
        // Round-5 review：无副作用面改读持久铸点——mode 写命令铸造落
        // `_session_mode_states.json`（共享表），ask 覆写落
        // `_ask_on_guardrail.json`。原断言读的 `mode_states` 内存镜是 aux
        // 专用表，模式命令不写它，断言不可失败。
        let mode_map = store.shared_mode_map_file();
        let mode_map_before = std::fs::read_to_string(&mode_map).ok();

        // 非法 id 形状（路径逃逸字符）。报错文本内嵌了会话 id，不得回显进
        // panic 文案（CodeQL cleartext-logging；裸 assert! 自带条件文本，
        // 诊断信息已足够）。
        let error = ensure_mode_target_session("set_session_mode", "../escape", &store)
            .expect_err("a bad id shape must be rejected");
        assert!(error.contains("Invalid session id"));

        // 合法形状但不存在的会话。
        let error = ensure_mode_target_session("set_ask_on_guardrail", "ghost-session", &store)
            .expect_err("a nonexistent session must be rejected");
        assert!(error.contains("会话不存在"));

        // round-32 评审 m1b：discard_plan 是第五条模式写命令，同样过存在性门
        // （此前是唯一漏门的面——IPC 直调任意 id 可铸幻影条目）。
        let error = ensure_mode_target_session("discard_plan", "ghost-session", &store)
            .expect_err("a nonexistent session must be rejected");
        assert!(error.contains("会话不存在"));

        // 以上失败都不得留下持久化痕迹。
        let mode_map_after = std::fs::read_to_string(&mode_map).ok();
        assert_eq!(
            mode_map_before, mode_map_after,
            "a rejected id must not write the shared mode map"
        );
        assert!(
            !sidecar.exists(),
            "a rejected id must not write the ask_on_guardrail sidecar"
        );

        // 真实存在的会话通过（plain 会话即合法目标，无 aux 限制）。
        let chat = store
            .create_new("mode-target-real".to_string(), None, std::env::temp_dir())
            .expect("create chat session");
        ensure_mode_target_session("set_session_mode", &chat.metadata.id, &store)
            .expect("a real session passes the gate");
    });
}

// ── Tri-mode: mode 持久化失败必须可报告（round-r8 评审 P2） ─────────────

/// `set_mode_reported`（三条显式切换命令的写入通道）在落盘失败时必须返回
/// `Err`，而内存切换已经生效——`Err` 的语义是「已生效、未保存」，不是「未
/// 生效」。侧车目录只读（Unix 语义）注入失败：读方据此在 UI 呈现「重启后
/// 恢复旧模式」，而 lenient 的 `set_mode` 仍返回 `Ok`（既有 GUI 语义不变，
/// 只是命令层不再把失败吞成完全成功）。恢复目录权限后再退出，避免污染
/// temp home 清理。chmod 语义仅 Unix，其余平台无条件跳过（#154 同款门）。
#[test]
#[cfg(unix)]
fn set_mode_reported_surfaces_persist_failure_while_memory_switch_lands() {
    use std::os::unix::fs::PermissionsExt;
    crate::platform::test_support::with_temp_home("mode-persist-reported", || {
        let store = SessionStore::boot().expect("boot");
        let chat = store
            .create_new(
                "mode-persist-durability".to_string(),
                None,
                std::env::temp_dir(),
            )
            .expect("create chat session");
        let sid = chat.metadata.id;

        // 基线：正常落盘成功。
        store
            .set_mode_reported(&sid, SerializableMode::Plan)
            .expect("the baseline persist lands");
        assert_eq!(store.mode_state(&sid).mode, SerializableMode::Plan);
        // Round-33 review NIT: the second read re-asserts the persisted mode
        // deterministically (the previous form compared an expression with
        // itself and could never fail).
        assert_eq!(
            store.mode_state(&sid).mode,
            SerializableMode::Plan,
            "baseline read is stable"
        );

        // 注入：共享 mode 表所在目录只读，原子 RMW 的临时写无法创建。
        let sessions_dir = crate::platform::paths::sessions_root();
        let before = std::fs::metadata(&sessions_dir)
            .expect("stat sessions dir")
            .permissions();
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o555))
            .expect("chmod sessions dir read-only");
        // 权限必须恢复（with_temp_home 的清理写不回来）。
        struct Restore<'a>(&'a std::path::Path, std::fs::Permissions);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, self.1.clone());
            }
        }
        let _restore = Restore(&sessions_dir, before);

        // 报告道：Err 且内存已生效（Plan 已切）。
        let error = store
            .set_mode_reported(&sid, SerializableMode::Yolo)
            .expect_err("a failed persist must be reported");
        assert!(!error.is_empty(), "the reported error carries the cause");
        assert_eq!(
            store.mode_state(&sid).mode,
            SerializableMode::Yolo,
            "the in-memory switch landed even though the persist failed"
        );

        // lenient 道语义不变：吞掉失败返回 Ok。
        store
            .set_mode(&sid, SerializableMode::Auto)
            .expect("the lenient lane stays infallible");
        assert_eq!(store.mode_state(&sid).mode, SerializableMode::Auto);
    });
}

// ── Tri-mode: 会话 mode 写路径的统一发布序列（publish_session_mode_change）──

/// mode 写命令的发布序列收敛：`set_plan_mode_next` / `exit_plan_to_yolo` 的
/// 写库后必须走 `publish_session_mode_change`（此前只写 store：无引擎姿态
/// 热同步、无 `chat:mode_changed`，多端模式芯片不收敛），`accept_plan` 在
/// commit 之后也走同一序列（Plan 的 pending mode 在 claim 处才变成会话
/// mode）。命令体无法在单测构造（State/AppHandle/EnginePool 均需运行时），
/// 按 repo 惯例钉装配：门/写库/发布/commit 的相对顺序 + 旧的内联序列不再
/// 出现在这两个 chip 命令里。
#[test]
fn session_mode_write_paths_publish_through_the_shared_sequence() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let source = code(include_str!("interaction.rs"));

    // 每条命令的写库动作之后立即是统一发布调用。
    for (signature, label) in [
        (
            "pub async fn set_plan_mode_next(",
            "set_plan_mode_next must publish through the shared sequence",
        ),
        (
            "pub async fn exit_plan_to_yolo(",
            "exit_plan_to_yolo must publish through the shared sequence",
        ),
        (
            "pub async fn set_session_mode(",
            "set_session_mode must publish through the shared sequence",
        ),
        (
            "pub async fn set_ask_on_guardrail(",
            "set_ask_on_guardrail must publish through the shared sequence",
        ),
    ] {
        let body = source
            .split(signature)
            .nth(1)
            .unwrap_or_else(|| panic!("{label}: command body missing"));
        // The three explicit switches use the reported lane
        // (`.set_mode_reported(`, review round-r8 P2: a persist failure
        // must ride the response, not vanish); the ask command keeps its
        // own write.
        let write_at = body
            .find(".set_mode_reported(")
            .or_else(|| body.find(".set_mode("))
            .or_else(|| body.find(".set_ask_on_guardrail("))
            .unwrap_or_else(|| panic!("{label}: store write missing"));
        // The outcome wrapper must carry the durability signal for the
        // three switches (reverting the response shape back to the bare
        // state would silently drop the persist outcome again).
        if signature != "pub async fn set_ask_on_guardrail(" {
            assert!(
                body.contains("SessionModeSwitchOutcome"),
                "{label}: response must be SessionModeSwitchOutcome (persist failures ride the response)"
            );
        }
        let publish_at = body
            .find("publish_session_mode_change(")
            .unwrap_or_else(|| panic!("{label}: publish call missing"));
        assert!(write_at < publish_at, "{label}: write must precede publish");
    }

    // review P2（receipt-equals-effective）：ask 半边失败随 outcome 走——
    // publish 之后再 return Err 会让 UI 报「切换失败」，而模式已生效且
    // 广播已把各面收敛到新模式（回执与生效状态相矛盾的字面反例）。
    let session_body = source
        .split("pub async fn set_session_mode(")
        .nth(1)
        .expect("set_session_mode body missing")
        .split("pub async fn set_ask_on_guardrail(")
        .next()
        .expect("set_session_mode body terminator missing");
    assert!(
        session_body.contains("ask_error,"),
        "set_session_mode: the ask half must ride the SessionModeSwitchOutcome (ask_error field)"
    );
    assert!(
        !session_body.contains("if let Some(error) = ask_error"),
        "set_session_mode: the ask failure must not be re-lifted into the Err lane after the publish"
    );

    // v3.5（评审 minor-4）：set_plan_mode_next / exit_plan_to_yolo /
    // set_session_mode / set_ask_on_guardrail 过同一目标会话存在性门，且门
    // 在写库之前——这些命令远程可达，缺门即可为任意 id 铸 mode 条目 +
    // sidecar（round-10 评审：行为测试直调门本身，钉不住接线；本源码循环
    // 的签名清单此前漏了后两条，删门全绿）。
    // 各命令自己的持久化写锚点：set_ask_on_guardrail 写 ask 侧车而非 mode
    // 条目（round-10 评审扩展本循环时按命令族取锚）。
    for (signature, write_anchor) in [
        ("pub async fn set_plan_mode_next(", ".set_mode_reported("),
        ("pub async fn exit_plan_to_yolo(", ".set_mode_reported("),
        ("pub async fn set_session_mode(", ".set_mode_reported("),
        (
            "pub async fn set_ask_on_guardrail(",
            ".set_ask_on_guardrail(",
        ),
    ] {
        let body = source
            .split(signature)
            .nth(1)
            .unwrap_or_else(|| panic!("{signature}: command body missing"));
        let gate_at = body
            .find("ensure_mode_target_session(")
            .unwrap_or_else(|| panic!("{signature}: target-session gate missing"));
        let write_at = body
            .find(write_anchor)
            .unwrap_or_else(|| panic!("{signature}: store write missing"));
        assert!(
            gate_at < write_at,
            "{signature}: gate must precede the store write"
        );
    }

    // accept_plan：发布必须紧跟 commit（claimed mode 在那里才最终落定），
    // 且失败只记日志不打断已提交的 turn。
    let body = source
        .split("pub async fn accept_plan(")
        .nth(1)
        .expect("accept_plan body");
    let commit_at = body
        .find("spawn_blocking(move || plan_claim.commit())")
        .expect("accept_plan commit join missing");
    let publish_at = body
        .find("publish_session_mode_change(")
        .expect("accept_plan must publish the claimed mode");
    assert!(
        commit_at < publish_at,
        "accept_plan must publish only after the claim commit"
    );

    // 发布序列内部顺序：引擎姿态热同步（无引擎则跳过）→ 解析新状态 → 广播。
    let publish_raw = source
        .split("async fn publish_session_mode_change(")
        .nth(1)
        .expect("publish_session_mode_change body");
    // Round-5 review：窗口裁到发布函数结束（下一个 fn 项）——旧的无界尾扫
    // 会把文件后续任意函数里的 eprintln 误判为 log-and-succeed 回潮（假红）。
    let publish_end = ["\nasync fn ", "\nfn ", "\npub async fn ", "\npub fn "]
        .iter()
        .filter_map(|marker| publish_raw.find(marker))
        .min()
        .unwrap_or(publish_raw.len());
    let publish = &publish_raw[..publish_end];
    let sync_at = publish
        .find("sync_engine_safety_posture(")
        .expect("the posture sync must come first");
    let state_at = publish
        .find("store.mode_state(")
        .expect("the refreshed state read must follow the sync");
    let emit_at = publish
        .find("emit_mode_changed(")
        .expect("the mode_changed broadcast must follow");
    assert!(
        sync_at < state_at && state_at < emit_at,
        "ordering: posture sync → refreshed state → chat:mode_changed"
    );
    let guard = source
        .split("async fn sync_engine_safety_posture(")
        .nth(1)
        .expect("sync_engine_safety_posture body");
    assert!(
        guard.contains("if pool.handle_for(session_id).await.is_some()"),
        "the posture sync must stay gated on a live engine (no engine = no \
         emission trigger, next spawn arms the persisted posture)"
    );
    // zhuowp round-4 P2（翻转 v3.5 minor-8 的取舍）：live 同步失败必须上抛——
    // 旧的 log-and-succeed 让 UI 报告新模式而 live engine 仍持旧 ruleset，且
    // 普通发送不带 ruleset 替换、无法自愈。store 写已落库，因此错误以可见
    // 失败浮出（用户重试切换即对已持久化模式重跑同步、治愈引擎）；广播只在
    // 同步成功后发出，任何 surface 都不会在引擎仍持旧 ruleset 时被告知新模式。
    assert!(
        publish.contains("sync_engine_safety_posture(session_id, pool).await?"),
        "a failed posture sync must propagate: reporting success while the \
         live engine holds the previous ruleset silently desyncs enforcement \
         (ordinary sends carry no ruleset replacement)"
    );
    assert!(
        !publish.contains("eprintln!"),
        "the log-and-succeed shape must stay deleted (a failed sync must not \
         broadcast or report success)"
    );
}

/// v3.5（评审 minor-1/minor-2）：`decide_approval` 的副作用次序 —— decision
/// 校验先于登记摘除（摘除不可逆，非法值必须原样 Err 不留任何痕迹），授予/
/// 拒绝缓存在 engine 调用成功之后写入（失败的点击不得替用户放行/拒绝后续
/// 同族调用）。命令体无法单测构造（EnginePool 句柄需运行时），按 repo 惯例
/// 钉装配次序。
#[test]
fn decide_approval_side_effect_ordering_is_pinned() {
    fn code(source: &str) -> String {
        source
            .lines()
            .take_while(|line| !line.trim_start().starts_with("mod tests"))
            .map(|line| line.split("//").next().unwrap_or(""))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let source = code(include_str!("interaction.rs"));
    let body = source
        .split("pub async fn decide_approval(")
        .nth(1)
        .and_then(|rest| rest.split("pub async fn get_pending_approvals(").next())
        .expect("decide_approval body");
    let validate_at = body
        .find("invalid decision")
        .unwrap_or_else(|| panic!("decision validation missing"));
    let remove_at = body
        .find("pending_approvals::remove_fenced(")
        .unwrap_or_else(|| panic!("registry removal missing"));
    let approve_at = body
        .find("approve_tool_call(")
        .unwrap_or_else(|| panic!("engine approve call missing"));
    let grant_at = body
        .find("remember_grant(")
        .unwrap_or_else(|| panic!("grant cache write missing"));
    let deny_at = body
        .find("deny_tool_call(")
        .unwrap_or_else(|| panic!("engine deny call missing"));
    let denial_at = body
        .find("remember_denial(")
        .unwrap_or_else(|| panic!("denial cache write missing"));
    assert!(
        validate_at < remove_at,
        "decision must be validated before the irreversible registry removal"
    );
    assert!(
        approve_at < grant_at && deny_at < denial_at,
        "grant/denial caches must be written only after the engine call succeeded"
    );
    // The failure-arm restore must be fenced (reviewer P2): a registry
    // mutation racing the await (turn-terminal sweep, session purge, a
    // concurrent decision) or an engine eviction/rebuild must cancel the
    // restore instead of recreating a closed approval lifecycle's entry.
    // The compare-and-restore must share one registry critical section —
    // the previous read-generation-then-record pair left a window where a
    // sweep could advance the generation between the comparison and the
    // insertion (review round 7).
    let restore_at = body
        .find("pending_approvals::restore_if_generation_is(")
        .unwrap_or_else(|| panic!("fenced compare-and-restore missing"));
    assert!(
        body.find("pending_approvals::generation() == registry_generation")
            .is_none(),
        "the two-step read-generation-then-record fence is racy; use restore_if_generation_is"
    );
    assert!(
        body.find("pending_approvals::record(").is_none(),
        "the failure arm must restore through the fenced CAS, not a bare record"
    );
    assert!(
        body.find("remove_fenced(")
            .is_some_and(|at| at < restore_at),
        "the restore consumes the remove_fenced generation snapshot"
    );
    assert!(
        body.find("engine_incarnation(&session_id).await == Some(incarnation)")
            .is_some(),
        "the send-failure restore must be gated on the engine incarnation fence"
    );
    // The engine's ack/settle contract splits Err into a determinate refusal
    // (decision provably not applied → the card stays a live pending request,
    // restore keeps it retryable) and an UNKNOWN outcome (both ack windows
    // expired → the decision may still be late-committed and executed, and a
    // late commit has no host reconciliation event and cannot establish the
    // promised session grant/denial memory). Restoring active decision
    // controls for an unknown outcome promises a fresh decision on a possibly
    // consumed approval (review P2): the restore must sit inside the
    // determinate arm — the unknown-outcome classifier must gate it, and the
    // unknown arm must not re-register the entry by any other means.
    let classifier_at = body
        .find("pending_approvals::approval_outcome_is_unknown(&error)")
        .unwrap_or_else(|| panic!("unknown-outcome classifier missing"));
    let restore_at2 = body
        .rfind("pending_approvals::restore_if_generation_is(")
        .unwrap_or_else(|| panic!("failure-arm restore missing"));
    assert!(
        classifier_at < restore_at2,
        "the restore must be gated on the unknown-outcome classification"
    );
    // Mounted-surface disposition broadcasts (reviewer P2 second pass +
    // round-18 detached-worker eviction residue): the registry restore fence
    // only covers remounts, while the mounted cards (chat lane / codex
    // native lane) keep their active decision controls unless told
    // otherwise. Two failure shapes must tell them, both through the
    // resolved-shaped channel via the single payload constructor with
    // decision "unknown" (emit + remote forward), BEFORE the command
    // returns its Err:
    //   (a) UNKNOWN outcome (both ack windows expired) - a fresh click may
    //       hit a consumed approval;
    //   (b) determinate refusal whose engine incarnation moved on - the
    //       entry cannot be restored (a rebuilt engine never answers the old
    //       id) and every next click can only fail "approval not found".
    // A determinate refusal on a STILL-LIVE engine must NOT broadcast: the
    // restored card stays a live retryable pending request.
    let err_return_at = body
        .rfind("decide_approval({decision}): {error:#}")
        .unwrap_or_else(|| panic!("failure-arm Err return missing"));
    assert!(
        classifier_at < err_return_at,
        "the unknown-outcome classifier must precede the failure-arm return"
    );
    let failure_slice = &body[classifier_at..err_return_at];
    let payload_sites: Vec<usize> = failure_slice
        .match_indices("approval_resolved_payload(")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        payload_sites.len(),
        3,
        "exactly three failure-arm dispositions: the fence-cancelled restore sub-arm, the incarnation-mismatch determinate sub-arm, and the unknown arm (round-20 review: a fence-cancelled restore must notify the mounted faces too, not strand them clickable)"
    );
    let (cancelled_payload_at, mismatch_payload_at, unknown_payload_at) =
        (payload_sites[0], payload_sites[1], payload_sites[2]);
    let incarnation_at = failure_slice
        .find("engine_still_live")
        .unwrap_or_else(|| panic!("determinate-arm incarnation fence missing"));
    assert!(
        incarnation_at < cancelled_payload_at,
        "the fence-cancelled disposition broadcasts after the incarnation fence, inside the still-live sub-arm"
    );
    let cancelled_gap = &failure_slice[incarnation_at..cancelled_payload_at];
    assert!(
        cancelled_gap.contains("restore_if_generation_is(")
            && cancelled_gap.contains("if !pending_approvals::restore_if_generation_is("),
        "the still-live sub-arm must keep the fenced restore and broadcast only when the fence cancelled it"
    );
    assert!(
        cancelled_payload_at < mismatch_payload_at,
        "the incarnation-mismatch broadcast follows the fence-cancelled one"
    );
    let mismatch_gap = &failure_slice[cancelled_payload_at..mismatch_payload_at];
    assert!(
        mismatch_gap.contains("} else {"),
        "the mismatch broadcast must sit in the else-arm (a cancelled-restore broadcast never reaches it)"
    );
    for site in [
        cancelled_payload_at,
        mismatch_payload_at,
        unknown_payload_at,
    ] {
        let emit_at = failure_slice[site..]
            .find(r#"app.emit("chat:approval_resolved""#)
            .unwrap_or_else(|| panic!("disposition emit missing"));
        let forward_at = failure_slice[site..]
            .find("forward_app_event(")
            .unwrap_or_else(|| panic!("disposition remote forward missing"));
        assert!(
            emit_at < forward_at,
            "the disposition must emit before the remote forward"
        );
        assert!(
            failure_slice[site..site + 160].contains("\"unknown\""),
            "the disposition payload must carry the unknown decision value"
        );
    }
    assert!(
        classifier_at + unknown_payload_at < err_return_at,
        "the unknown disposition must broadcast before the command returns its error"
    );
}

/// `chat:mode_changed` 的 payload 契约：mode 为 snake_case 序列化值，
/// ask_on_guardrail 为会话解析值——远程端/前端按字段名收敛，形状漂移即红。
#[test]
fn mode_changed_payload_contract_is_pinned() {
    let payload = mode_changed_payload("s-conv", SerializableMode::Yolo, false);
    assert_eq!(payload["session_id"], "s-conv");
    assert_eq!(payload["mode"], "yolo");
    assert_eq!(payload["ask_on_guardrail"], false);
    let payload = mode_changed_payload("s-conv", SerializableMode::Auto, true);
    assert_eq!(payload["mode"], "auto");
    assert_eq!(payload["ask_on_guardrail"], true);
    // Round-11: key-set parity with the approval payloads' exact pins — value
    // drift was already caught above, but adding an extraneous key stayed
    // green. The wire contract is exactly these three fields.
    let mut keys: Vec<&str> = payload
        .as_object()
        .expect("mode_changed payload must be an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["ask_on_guardrail", "mode", "session_id"],
        "the mode_changed payload key set is the contract: no extra fields"
    );
}

// ---- Review fixes: server-derived model credentials, legacy search top-level
// key capture, and non-short-circuiting multi-provider rollback ----

struct PerRefFaultStore {
    values: std::sync::Mutex<std::collections::HashMap<String, String>>,
    ops: std::sync::Mutex<Vec<String>>,
    fail_set: std::sync::Mutex<std::collections::HashSet<String>>,
    fail_get: std::sync::Mutex<std::collections::HashSet<String>>,
    fail_delete: std::sync::Mutex<std::collections::HashSet<String>>,
    unreachable: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl PerRefFaultStore {
    fn new() -> Self {
        Self {
            values: std::sync::Mutex::new(std::collections::HashMap::new()),
            ops: std::sync::Mutex::new(Vec::new()),
            fail_set: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_get: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_delete: std::sync::Mutex::new(std::collections::HashSet::new()),
            unreachable: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    fn label(reference: &CredentialReference) -> String {
        format!("{}:{}", reference.service, reference.account)
    }

    fn seed(&self, reference: &CredentialReference, value: &str) {
        self.values
            .lock()
            .expect("fault store values lock")
            .insert(Self::label(reference), value.to_string());
    }

    fn value(&self, reference: &CredentialReference) -> Option<String> {
        self.values
            .lock()
            .expect("fault store values lock")
            .get(&Self::label(reference))
            .cloned()
    }

    fn ops(&self) -> Vec<String> {
        self.ops.lock().expect("fault store ops lock").clone()
    }

    fn fail_set_for(&self, reference: &CredentialReference) {
        self.fail_set
            .lock()
            .expect("fault store fail_set lock")
            .insert(Self::label(reference));
    }

    fn fail_get_for(&self, reference: &CredentialReference) {
        self.fail_get
            .lock()
            .expect("fault store fail_get lock")
            .insert(Self::label(reference));
    }

    fn fail_delete_for(&self, reference: &CredentialReference) {
        self.fail_delete
            .lock()
            .expect("fault store fail_delete lock")
            .insert(Self::label(reference));
    }

    fn unreachable_for(&self, reference: &CredentialReference) {
        self.unreachable
            .lock()
            .expect("fault store unreachable lock")
            .insert(Self::label(reference));
    }
}

impl CredentialStore for PerRefFaultStore {
    fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
        let label = Self::label(reference);
        self.ops
            .lock()
            .expect("fault store ops lock")
            .push(format!("get:{label}"));
        if self
            .fail_get
            .lock()
            .expect("fail_get lock")
            .contains(&label)
        {
            return Err(CredentialError::new("injected get failure"));
        }
        Ok(self.value(reference))
    }

    fn get_authoritative(
        &self,
        reference: &CredentialReference,
    ) -> Result<Option<String>, CredentialError> {
        let label = Self::label(reference);
        self.ops
            .lock()
            .expect("fault store ops lock")
            .push(format!("get_authoritative:{label}"));
        if self
            .fail_get
            .lock()
            .expect("fail_get lock")
            .contains(&label)
        {
            return Err(CredentialError::new("injected authoritative get failure"));
        }
        Ok(self.value(reference))
    }

    fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
        let label = Self::label(reference);
        self.ops
            .lock()
            .expect("fault store ops lock")
            .push(format!("set:{label}"));
        if self
            .fail_set
            .lock()
            .expect("fail_set lock")
            .contains(&label)
        {
            return Err(CredentialError::new("injected set failure"));
        }
        self.values
            .lock()
            .expect("fault store values lock")
            .insert(label, value.to_string());
        Ok(())
    }

    fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
        let label = Self::label(reference);
        self.ops
            .lock()
            .expect("fault store ops lock")
            .push(format!("delete:{label}"));
        if self
            .fail_delete
            .lock()
            .expect("fail_delete lock")
            .contains(&label)
        {
            return Err(CredentialError::new("injected delete failure"));
        }
        self.values
            .lock()
            .expect("fault store values lock")
            .remove(&label);
        Ok(())
    }

    fn os_keyring_unreachable(&self, reference: &CredentialReference) -> bool {
        self.unreachable
            .lock()
            .expect("unreachable lock")
            .contains(&Self::label(reference))
    }
}

fn unique_route_model(id: &str, slug: &str, with_credential: bool) -> SavedModel {
    let mut model = model_deletion_test_model(id, with_credential);
    model.model = format!("wire-{slug}");
    model.base_url = format!("https://{slug}.example.test/v1");
    model
}

#[cfg(unix)]
fn with_unwritable_home_commit<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let home = crate::platform::paths::pinvou3_home();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o555))
        .expect("make PINVOU3_HOME read-only");
    let result = body();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755))
        .expect("restore PINVOU3_HOME permissions");
    result
}

#[cfg(unix)]
#[test]
fn model_replace_and_keep_existing_ignore_forged_credential_ref() {
    crate::platform::test_support::with_temp_home("model-forged-ref-server-derived", || {
        let victim = model_deletion_test_model("m-victim", true);
        let victim_ref = victim.credential_ref.clone().expect("victim ref");
        seed_model_deletion_prefs(&[victim]);

        let store = PerRefFaultStore::new();
        store.seed(&victim_ref, "sk-victim-live-secret");
        let foreign_ref = CredentialReference {
            service: "pinvou3-mcp-secret".to_string(),
            account: "mcp:tool:token".to_string(),
            version: 1,
        };
        store.seed(&foreign_ref, "sk-mcp-live-secret");

        // 1. Fresh-id Replace with a forged ref pointing at victim's model
        //    slot: write goes ONLY to new model's canonical slot, and failed
        //    commit restores a pre-existing orphan at that canonical slot.
        let canonical_a = CredentialReference::for_model("m-new-a");
        store.seed(&canonical_a, "sk-prior-orphan-a");
        let mut model_a = unique_route_model("m-new-a", "new-a", false);
        model_a.api_key = "sk-new-a-key".to_string();
        model_a.credential_action = Some(CredentialEditAction::Replace);
        model_a.credential_ref = Some(victim_ref.clone());
        let error = with_unwritable_home_commit(|| {
            super::settings::save_model_inner(model_a, None, &store).map(|_| ())
        })
        .expect_err("read-only home must fail the prefs commit");
        assert!(error.contains("save settings failed"), "{error}");
        assert_eq!(
            store.value(&victim_ref).as_deref(),
            Some("sk-victim-live-secret")
        );
        assert_eq!(
            store.value(&canonical_a).as_deref(),
            Some("sk-prior-orphan-a")
        );
        let ops = store.ops();
        let victim_label = PerRefFaultStore::label(&victim_ref);
        assert!(
            ops.iter()
                .any(|op| op == &format!("set:pinvou3-model-api-key:model:m-new-a")),
            "canonical slot was written: {ops:?}"
        );
        assert!(
            ops.iter()
                .all(|op| !op.starts_with(&format!("set:{victim_label}"))
                    && !op.starts_with(&format!("delete:{victim_label}"))),
            "victim slot must never be written or deleted: {ops:?}"
        );

        // 2. Fresh-id KeepExisting+key with a forged cross-service ref: write
        //    targets only the canonical model slot and rollback deletes only
        //    that newly written canonical entry (credential_restore armed).
        let canonical_b = CredentialReference::for_model("m-new-b");
        let mut model_b = unique_route_model("m-new-b", "new-b", false);
        model_b.api_key = "sk-keep-b-key".to_string();
        model_b.credential_action = Some(CredentialEditAction::KeepExisting);
        model_b.credential_ref = Some(foreign_ref.clone());
        with_unwritable_home_commit(|| {
            super::settings::save_model_inner(model_b, None, &store).map(|_| ())
        })
        .expect_err("second read-only home commit must also fail");
        assert_eq!(
            store.value(&foreign_ref).as_deref(),
            Some("sk-mcp-live-secret")
        );
        assert_eq!(
            store.value(&canonical_b),
            None,
            "KeepExisting+key rollback must delete the verified-absent canonical slot"
        );
        let ops = store.ops();
        assert!(
            ops.iter()
                .any(|op| op == &format!("set:{}", PerRefFaultStore::label(&canonical_b)))
                && ops
                    .iter()
                    .any(|op| op == &format!("delete:{}", PerRefFaultStore::label(&canonical_b)))
                && ops.iter().all(|op| !op.contains("pinvou3-mcp-secret")),
            "KeepExisting+key must write/roll back only canonical slot: {ops:?}"
        );

        // 3. Successful commit persists the server-derived ref on disk, not
        //    the forged client ref, so later deletes can never reach victim.
        let mut model_c = unique_route_model("m-new-c", "new-c", false);
        model_c.api_key = "sk-new-c-key".to_string();
        model_c.credential_action = Some(CredentialEditAction::Replace);
        model_c.credential_ref = Some(victim_ref.clone());
        super::settings::save_model_inner(model_c, None, &store)
            .expect("healthy commit with server-derived ref succeeds");
        let persisted = UserPrefs::load_for_validation().expect("valid persisted settings");
        let saved_c = persisted
            .model_by_id("m-new-c")
            .expect("new model persisted");
        assert_eq!(
            saved_c.credential_ref,
            Some(CredentialReference::for_model("m-new-c")),
            "persisted credential_ref is server-derived canonical slot"
        );
        assert_eq!(
            store.value(&victim_ref).as_deref(),
            Some("sk-victim-live-secret")
        );
        assert_eq!(
            store
                .value(&CredentialReference::for_model("m-new-c"))
                .as_deref(),
            Some("sk-new-c-key")
        );
    });
}

#[test]
fn model_forged_credential_ref_on_unreachable_keyring_cannot_touch_victim() {
    crate::platform::test_support::with_temp_home("model-forged-ref-unreachable", || {
        let victim = model_deletion_test_model("m-victim-u", true);
        let victim_ref = victim.credential_ref.clone().expect("victim ref");
        seed_model_deletion_prefs(&[victim]);
        let store = PerRefFaultStore::new();
        store.seed(&victim_ref, "sk-victim-unreachable-secret");
        store.unreachable_for(&victim_ref);

        // Fresh id whose forged ref points at an unreachable victim slot:
        // only the model's canonical slot is consulted/written. First-time
        // set on a canonical slot without a prior stored pointer succeeds.
        let mut fresh = unique_route_model("m-fresh-u", "fresh-u", false);
        fresh.api_key = "sk-fresh-key".to_string();
        fresh.credential_action = Some(CredentialEditAction::Replace);
        fresh.credential_ref = Some(victim_ref.clone());
        super::settings::save_model_inner(fresh, None, &store)
            .expect("fresh-id write to own canonical slot is allowed and safe");
        assert_eq!(
            store.value(&victim_ref).as_deref(),
            Some("sk-victim-unreachable-secret")
        );
        assert_eq!(
            store
                .value(&CredentialReference::for_model("m-fresh-u"))
                .as_deref(),
            Some("sk-fresh-key")
        );

        // Existing model with a prior stored pointer whose own canonical
        // slot is unreachable still refuses before any set.
        let old = model_deletion_test_model("m-old-u", true);
        let old_ref = old.credential_ref.clone().expect("old ref");
        seed_model_deletion_prefs(&[old, model_deletion_test_model("m-victim-u", true)]);
        store.unreachable_for(&old_ref);
        let mut edit = unique_route_model("m-old-u", "fresh-u", true);
        edit.api_key = "sk-edit-u".to_string();
        edit.credential_action = Some(CredentialEditAction::Replace);
        edit.credential_ref = Some(victim_ref.clone());
        let error = super::settings::save_model_inner(edit, Some(true), &store)
            .expect_err("prior canonical pointer + unreachable keyring refuses");
        assert!(error.contains("OS keyring is unreachable"), "{error}");
        assert_eq!(
            store.value(&victim_ref).as_deref(),
            Some("sk-victim-unreachable-secret")
        );
    });
}

fn legacy_top_level_search(
    provider: SearchProvider,
    key: &str,
    map_entry: Option<SearchCredential>,
) -> SearchPrefs {
    let mut credentials = std::collections::BTreeMap::new();
    if let Some(entry) = map_entry {
        credentials.insert(provider, entry);
    }
    SearchPrefs {
        provider,
        enabled_providers: vec![SearchProvider::Bing, provider],
        api_key: Some(key.to_string()),
        credentials,
    }
}

fn seed_stored_bocha_pointer() {
    UserPrefs::update_transaction(|prefs| {
        let reference = SearchProvider::Bocha.credential_reference();
        prefs.search = SearchPrefs {
            provider: SearchProvider::Bocha,
            enabled_providers: vec![SearchProvider::Bing, SearchProvider::Bocha],
            api_key: None,
            credentials: [(
                SearchProvider::Bocha,
                SearchCredential {
                    api_key: String::new(),
                    credential_ref: Some(reference),
                    credential_state: CredentialState::Configured,
                    has_secret: true,
                    credential_action: None,
                },
            )]
            .into_iter()
            .collect(),
        };
        Ok(())
    })
    .expect("seed stored Bocha credential_ref");
}

#[cfg(unix)]
#[test]
fn legacy_top_level_search_api_key_rolls_back_on_failed_commit() {
    for via_web in [false, true] {
        for omitted in [true, false] {
            let label = format!("legacy-top-rollback-{via_web}-{omitted}");
            crate::platform::test_support::with_temp_home(&label, || {
                seed_stored_bocha_pointer();
                let store = PerRefFaultStore::new();
                let bocha_ref = SearchProvider::Bocha.credential_reference();
                store.seed(&bocha_ref, "sk-bocha-old-live");
                let keep = SearchCredential {
                    credential_action: Some(CredentialEditAction::KeepExisting),
                    ..Default::default()
                };
                let mut incoming = legacy_top_level_search(
                    SearchProvider::Bocha,
                    " sk-top-new ",
                    if omitted { None } else { Some(keep) },
                );
                incoming.api_key = Some(" sk-top-new ".to_string());
                let result = with_unwritable_home_commit(|| {
                    if via_web {
                        super::settings::persist_web_settings_inner(web_patch(incoming), &store)
                            .map(|_| ())
                    } else {
                        super::settings::persist_search_settings_inner(incoming, &store).map(|_| ())
                    }
                });
                result.expect_err("read-only home commit must fail");
                assert_eq!(
                    store.value(&bocha_ref).as_deref(),
                    Some("sk-bocha-old-live"),
                    "failed commit (via_web={via_web}, omitted={omitted}) must restore old Bocha secret"
                );
                let bocha_set_label = format!("set:{}", PerRefFaultStore::label(&bocha_ref));
                let sets = store
                    .ops()
                    .into_iter()
                    .filter(|op| op == &bocha_set_label)
                    .count();
                assert_eq!(
                    sets, 2,
                    "one Replace write and one rollback restore: {sets}"
                );
            });
        }
    }
}

#[test]
fn legacy_top_level_search_partial_set_failure_restores_earlier_provider() {
    crate::platform::test_support::with_temp_home("legacy-top-partial-set", || {
        seed_stored_bocha_pointer();
        let store = PerRefFaultStore::new();
        let bocha_ref = SearchProvider::Bocha.credential_reference();
        let tavily_ref = SearchProvider::Tavily.credential_reference();
        store.seed(&bocha_ref, "sk-bocha-old");
        store.seed(&tavily_ref, "sk-tavily-old");
        store.fail_set_for(&tavily_ref);

        let tavily = SearchCredential {
            api_key: "sk-tavily-new".to_string(),
            credential_action: Some(CredentialEditAction::Replace),
            ..Default::default()
        };
        let mut search = legacy_top_level_search(SearchProvider::Bocha, "sk-bocha-new", None);
        search.credentials.insert(SearchProvider::Tavily, tavily);
        let error = super::settings::persist_search_settings_inner(search, &store)
            .expect_err("Tavily set failure aborts the settings transaction");
        assert!(
            error.contains(crate::platform::credential_store::CREDENTIAL_STORE_UNAVAILABLE_ERROR)
                || error.contains("credential store unavailable"),
            "unexpected error: {error}"
        );
        assert_eq!(
            store.value(&bocha_ref).as_deref(),
            Some("sk-bocha-old"),
            "Bocha (sorted before Tavily) was written first and must be rolled back"
        );
        assert_eq!(store.value(&tavily_ref).as_deref(), Some("sk-tavily-old"));
        assert!(UserPrefs::load().search.api_key.is_none());
    });
}

#[test]
fn legacy_top_level_search_unreachable_keyring_gates_replace_and_allows_first_time() {
    // Prior stored credential_ref + unreachable OS keyring miss refuses with zero sets.
    crate::platform::test_support::with_temp_home("legacy-top-unreachable-prior", || {
        seed_stored_bocha_pointer();
        let store = PerRefFaultStore::new();
        let bocha_ref = SearchProvider::Bocha.credential_reference();
        store.unreachable_for(&bocha_ref);
        let search = legacy_top_level_search(SearchProvider::Bocha, "sk-top-unreachable", None);
        let error = super::settings::persist_search_settings_inner(search, &store)
            .expect_err("ambiguous unreachable keyring miss must refuse Replace");
        assert!(error.contains("OS keyring is unreachable"), "{error}");
        assert!(
            store.ops().iter().all(|op| !op.starts_with("set:")),
            "refusal must precede any keyring write: {:?}",
            store.ops()
        );
        assert_eq!(store.value(&bocha_ref), None);

        let error = super::settings::persist_web_settings_inner(
            web_patch(legacy_top_level_search(
                SearchProvider::Bocha,
                "sk-top-unreachable-web",
                None,
            )),
            &store,
        )
        .expect_err("web persist path must enforce the same unreachable gate");
        assert!(error.contains("OS keyring is unreachable"), "{error}");
        assert!(store.ops().iter().all(|op| !op.starts_with("set:")));
    });

    // First-time set (no prior credential_ref in stored prefs) succeeds.
    crate::platform::test_support::with_temp_home("legacy-top-unreachable-first", || {
        UserPrefs::update_transaction(|prefs| {
            prefs.search = SearchPrefs {
                provider: SearchProvider::Bocha,
                enabled_providers: vec![SearchProvider::Bing, SearchProvider::Bocha],
                ..Default::default()
            };
            Ok(())
        })
        .expect("seed Bocha provider with no credential_ref");
        let store = PerRefFaultStore::new();
        let bocha_ref = SearchProvider::Bocha.credential_reference();
        store.unreachable_for(&bocha_ref);
        let search = legacy_top_level_search(SearchProvider::Bocha, "  sk-first-time  ", None);
        let saved = super::settings::persist_search_settings_inner(search, &store)
            .expect("first-time set on unreachable OS keyring uses fallback and succeeds");
        assert_eq!(
            store.value(&bocha_ref).as_deref(),
            Some("sk-first-time"),
            "trimmed top-level key is stored via Replace"
        );
        assert!(saved.search.api_key.is_none());
        assert!(UserPrefs::load().search.api_key.is_none());
    });
}

#[test]
fn search_restore_guard_failure_does_not_abort_other_providers() {
    let store = PerRefFaultStore::new();
    let bocha = SearchProvider::Bocha.credential_reference();
    let metaso = SearchProvider::Metaso.credential_reference();
    let tavily = SearchProvider::Tavily.credential_reference();

    // Seed backend with OUR written values so non-guarded entries would restore.
    store.seed(&bocha, "written-bocha");
    store.seed(&metaso, "written-metaso");
    store.seed(&tavily, "written-tavily");
    // First popped tuple is tavily (last pushed): its guard read fails.
    store.fail_get_for(&tavily);

    let restores = std::cell::RefCell::new(vec![
        crate::platform::prefs::CredentialRestore::for_write(
            bocha.clone(),
            Some("old-bocha".to_string()),
            "written-bocha".to_string(),
        ),
        crate::platform::prefs::CredentialRestore::for_write(
            metaso.clone(),
            None,
            "written-metaso".to_string(),
        ),
        crate::platform::prefs::CredentialRestore::for_write(
            tavily.clone(),
            Some("old-tavily".to_string()),
            "written-tavily".to_string(),
        ),
    ]);
    let error = super::settings::run_search_restore_hooks(&store, &restores)
        .expect_err("one failed guard must still be reported");
    assert!(error.contains("search:tavily"), "{error}");
    assert!(error.contains("peer check failed"), "{error}");
    assert!(!error.contains("search:bocha"), "{error}");
    assert!(!error.contains("search:metaso"), "{error}");
    assert!(
        restores.borrow().is_empty(),
        "all records visited and drained"
    );
    assert_eq!(store.value(&bocha).as_deref(), Some("old-bocha"));
    assert_eq!(
        store.value(&metaso),
        None,
        "Absent delete sibling still ran"
    );
    assert_eq!(
        store.value(&tavily).as_deref(),
        Some("written-tavily"),
        "failed peer guard never overwrites an unverified reference"
    );
}

#[test]
fn search_restore_set_and_delete_failures_do_not_stop_siblings() {
    let store = PerRefFaultStore::new();
    let bocha = SearchProvider::Bocha.credential_reference();
    let metaso = SearchProvider::Metaso.credential_reference();
    let tavily = SearchProvider::Tavily.credential_reference();
    let baidu = SearchProvider::Baidu.credential_reference();

    store.seed(&bocha, "written-bocha");
    store.seed(&metaso, "written-metaso");
    store.seed(&tavily, "written-tavily");
    store.seed(&baidu, "written-baidu");
    store.fail_set_for(&tavily);
    store.fail_delete_for(&metaso);

    let restores = std::cell::RefCell::new(vec![
        crate::platform::prefs::CredentialRestore::for_write(
            bocha.clone(),
            Some("old-bocha".to_string()),
            "written-bocha".to_string(),
        ),
        crate::platform::prefs::CredentialRestore::for_write(
            metaso.clone(),
            None,
            "written-metaso".to_string(),
        ),
        crate::platform::prefs::CredentialRestore::for_write(
            baidu.clone(),
            None,
            "written-baidu".to_string(),
        ),
        crate::platform::prefs::CredentialRestore::for_write(
            tavily.clone(),
            Some("old-tavily".to_string()),
            "written-tavily".to_string(),
        ),
    ]);
    let error = super::settings::run_search_restore_hooks(&store, &restores)
        .expect_err("restore set and delete failures must be joined");
    assert!(error.contains("search:tavily"), "{error}");
    assert!(error.contains("search:metaso"), "{error}");
    assert!(!error.contains("search:bocha"), "{error}");
    assert!(!error.contains("search:baidu"), "{error}");
    assert!(error.contains("restore failed"), "{error}");
    assert!(error.contains("delete failed"), "{error}");
    assert!(restores.borrow().is_empty());
    assert_eq!(store.value(&bocha).as_deref(), Some("old-bocha"));
    assert_eq!(store.value(&tavily).as_deref(), Some("written-tavily"));
    assert_eq!(store.value(&metaso).as_deref(), Some("written-metaso"));
    assert_eq!(store.value(&baidu), None);
}
