fn command_names(source: &str) -> Vec<&str> {
    let mut commands = Vec::new();
    let mut command_attribute_seen = false;
    // rustfmt 1.99 wraps long `passthrough!` invocations vertically, so the
    // domain and the command name may live on the lines after the macro
    // opens; hunt for the name across lines instead of assuming one line.
    let mut in_passthrough = false;
    let mut domain_seen = false;
    for line in source.lines() {
        let line = line.trim();
        if in_passthrough {
            let rest = if domain_seen {
                line
            } else {
                match line.split_once(',') {
                    Some((_, after)) => {
                        domain_seen = true;
                        after.trim()
                    }
                    None => continue,
                }
            };
            if let Some(name) = rest.split('(').next() {
                if !name.is_empty() {
                    commands.push(name);
                    in_passthrough = false;
                    domain_seen = false;
                }
            }
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("async_command_passthrough!(")
            .or_else(|| line.strip_prefix("sync_command_passthrough!("))
        {
            in_passthrough = true;
            if let Some((_, after)) = rest.split_once(',') {
                domain_seen = true;
                if let Some(name) = after.trim().split('(').next() {
                    if !name.is_empty() {
                        commands.push(name);
                        in_passthrough = false;
                        domain_seen = false;
                    }
                }
            }
            continue;
        }
        if line.starts_with("#[tauri::command") {
            command_attribute_seen = true;
            continue;
        }
        if !command_attribute_seen {
            continue;
        }
        if let Some((_, suffix)) = line.split_once("fn ") {
            commands.push(
                suffix
                    .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .next()
                    .expect("command function name"),
            );
            command_attribute_seen = false;
        }
    }
    commands
}

macro_rules! command_protocol {
    ($test_name:ident, $source:literal, [$($command:literal),* $(,)?]) => {
        #[test]
        fn $test_name() {
            let expected: &[&str] = &[$($command),*];
            assert_eq!(command_names(include_str!($source)).as_slice(), expected);
        }
    };
}

command_protocol!(
    artifacts_protocol,
    "artifacts.rs",
    [
        "read_artifact_text",
        "write_artifact_text",
        "list_deliverable_index",
        "list_deliverable_index_v2",
        "artifact_info",
        "read_artifact_image_b64",
        "read_artifact_thumbnail",
        "render_artifact_visual",
        "open_external_url",
        "open_user_external_url",
        "detect_obsidian",
        "open_in_system",
        "open_containing_folder",
        "reveal_session_folder",
        "open_scheduled_task_folder",
        "open_artifact_window"
    ]
);
command_protocol!(attachments_protocol, "attachments.rs", []);
command_protocol!(
    assistant_response_protocol,
    "assistant_response.rs",
    ["export_assistant_response", "open_assistant_share_target"]
);
command_protocol!(
    chat_protocol,
    "chat.rs",
    ["chat", "steer_chat", "withdraw_steer"]
);
command_protocol!(
    computer_use_protocol,
    "computer_use.rs",
    [
        "computer_use_get_status",
        "computer_use_grant",
        "computer_use_revoke",
        "computer_use_stop",
        "computer_use_confirm",
        "computer_use_deny",
        "computer_use_set_enabled",
        "computer_use_set_virtual_display_preference",
        "computer_use_request_permissions",
        "computer_use_permission_status"
    ]
);
command_protocol!(
    connectors_protocol,
    "connectors.rs",
    [
        "set_disabled_connectors",
        "get_disabled_connectors",
        "set_bundle_visibility",
        "get_bundle_visibility",
        "enable_marketplace_packages",
        "set_project_skills_enabled",
        "get_project_skills_enabled",
        "refresh_connector_auth_gates",
        "feishu_ensure_cli",
        "feishu_connect_begin",
        "feishu_cancel",
        "feishu_logout",
        "feishu_apply_skills",
        "feishu_skills_state",
        "wecom_ensure_cli",
        "wecom_connect_begin",
        "wecom_cancel",
        "wecom_logout",
        "wecom_apply_skills",
        "wecom_skills_state",
        "dingtalk_ensure_cli",
        "dingtalk_connect_begin",
        "dingtalk_cancel",
        "dingtalk_logout",
        "dingtalk_apply_skills",
        "dingtalk_skills_state",
        "tmeet_ensure_cli",
        "tmeet_connect_begin",
        "tmeet_cancel",
        "tmeet_logout",
        "tmeet_apply_skills",
        "tmeet_skills_state",
        "ima_connect",
        "ima_logout"
    ]
);
command_protocol!(
    dependencies_protocol,
    "dependencies.rs",
    ["check_dependencies", "install_dependencies"]
);
command_protocol!(
    global_shortcut_protocol,
    "global_shortcut.rs",
    ["set_global_shortcut_config"]
);
command_protocol!(
    files_protocol,
    "files.rs",
    [
        "ingest_file",
        "ingest_draft_file_chunk",
        "cancel_draft_file_upload",
        "adopt_draft_attachment",
        "discard_dropped_attachment",
        "resolve_conversation_attachment",
        "open_conversation_attachment",
        "reveal_conversation_attachment",
        "save_paste_image",
        "verify_upload",
        "paste_clipboard_image",
    ]
);
command_protocol!(
    interaction_protocol,
    "interaction.rs",
    [
        "compact_now",
        "get_mode_state",
        "get_code_permission_prefs",
        "confirm_code_yolo",
        "get_mode_defaults",
        "set_mode_default",
        "set_plan_mode_next",
        "exit_plan_to_yolo",
        "set_multi_agent_mode",
        "accept_plan",
        "get_super_permission_status",
        "set_super_permission",
        "discard_plan",
        "submit_user_input",
        "cancel_user_input",
        "get_pending_user_inputs",
        "summon_pinvou",
        "decide_approval",
        "get_pending_approvals",
        "set_session_mode",
        "set_ask_on_guardrail"
    ]
);
command_protocol!(
    knowledge_protocol,
    "knowledge.rs",
    [
        "session_mount_collection",
        "session_add_mounted_collection",
        "session_set_mounted_collection_enabled",
        "session_remove_mounted_collection",
        "session_unmount_collection",
        "session_mounted_collection",
        "session_mounted_collections",
        "session_mounted_collections_snapshot",
        "kb_start_scan",
        "kb_scan_status",
        "kb_type_counts",
        "kb_collection_list",
        "kb_collection_create",
        "kb_collection_update",
        "kb_collection_delete",
        "kb_collection_add_sources",
        "kb_index_status",
        "kb_index_cancel",
        "kb_index_failed_files",
        "kb_index_resume",
        "kb_index_retry_file",
        "kb_documents",
        "kb_documents_for_publish",
        "kb_remove_document",
        "kb_embed_info",
        "kb_search",
        "kb_stats",
        "kb_model_status",
        "kb_model_cancel",
        "kb_model_load_after_first_frame",
        "kb_model_download"
    ]
);

/// round-10 补钉：审批记忆随会话删除清空（claim 2 的唯一实现线）是
/// composition root 里的一行——`session_purged_hook` 内的
/// `pending_approvals::clear_session`。钩子机制与 clear_session 行为各有
/// 行为钉，但这行接线此前删掉全绿。邻座两条 clear（timing/pending_user_input）
/// 一并钉住，防未来的 hook 体检把审批记忆漏掉。
#[test]
fn session_purged_hook_clears_approval_memory() {
    let app_entrypoint = include_str!("../../lib.rs");
    // 钩子体内含多层 `);`（邻居 clear 的参数收尾），按首个 `);` 切会截断——
    // 改取注册点之后的固定窗口。
    let hook = app_entrypoint
        .split("register_session_purged_hook(")
        .nth(1)
        .expect("the session purged hook must be registered in lib.rs");
    // Round-13: floor the fixed window to a char boundary — lib.rs carries
    // multibyte comments, and a blind byte slice would panic with an opaque
    // "not a char boundary" instead of a real assertion if a future edit
    // straddles the offset.
    let window_end = hook.len().min(1500);
    let window_end = hook
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= window_end)
        .last()
        .unwrap_or(0);
    let body = &hook[..window_end];
    assert!(
        body.contains("crate::features::assistant::pending_approvals::clear_session("),
        "the purged hook must clear approval memory (grant/denial/pending) for the deleted session"
    );
    assert!(
        body.contains("pending_user_input::clear_session("),
        "pre-existing neighbor clear (pending_user_input) must stay wired"
    );
    assert!(
        body.contains("timing::clear_session("),
        "pre-existing neighbor clear (timing) must stay wired"
    );
}

#[test]
fn preinstalled_model_startup_commands_are_not_registered() {
    let app_entrypoint = include_str!("../../lib.rs");
    for removed in [
        "detect_local_vllm_setup",
        "bootstrap_local_vllm",
        "decline_local_vllm_setup",
    ] {
        assert!(
            !app_entrypoint.contains(removed),
            "removed preinstalled-model startup command is still registered: {removed}"
        );
    }
}

// command_protocol! pins the source-side list only; the invoke-handler
// registration for this module is otherwise unpinned (dropping an entry
// 404s the command with every test green — global_shortcut.rs documents
// the same class for its own command, whose single-entry pin stays
// comma-sensitive). Sort both sides: registration order need not follow
// file order, but the sets must match exactly so a dropped, renamed, or
// unregistered command fails here.
//
// Split on the module path instead of matching line prefixes plus a
// trailing comma: an entry may legitimately end the handler list
// without one (rustfmt keeps either form), and a comma-strict parse
// would fail on good code. Residual limitations, shared with
// command_names: text mentioning the path — a comment included —
// counts as an occurrence, and include_str! cannot see #[cfg] (the
// handler list carries none today).
#[test]
fn remote_knowledge_registrations_match_the_command_surface() {
    let lib = include_str!("../../lib.rs");
    let mut registered: Vec<&str> = lib
        .split("commands::remote_knowledge::")
        .skip(1)
        .filter_map(|rest| {
            let end = rest
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
                .map_or(rest.len(), |(i, _)| i);
            if end == 0 { None } else { Some(&rest[..end]) }
        })
        .collect();
    let mut defined = command_names(include_str!("remote_knowledge.rs"));
    registered.sort_unstable();
    defined.sort_unstable();
    assert_eq!(
        defined, registered,
        "every command in remote_knowledge.rs must stay registered in lib.rs's generate_handler, and vice versa"
    );
}

command_protocol!(
    marketplace_protocol,
    "marketplace.rs",
    [
        "list_marketplace_tools",
        "install_marketplace_tool",
        "get_marketplace_tool_auth_status",
        "start_marketplace_tool_oauth_login",
        "cancel_marketplace_tool_oauth_login",
        "uninstall_marketplace_tool",
        "list_marketplace_skills",
        "install_marketplace_skill",
        "update_marketplace_skill",
        "update_bundle_display_meta",
        "import_plugin_package_cmd",
        "import_plugin_package_bytes_cmd",
        "import_skill_md_bytes",
        "uninstall_marketplace_skill",
        "list_recycled_plugins",
        "restore_recycled_plugin",
        "purge_recycled_plugin",
        "export_recycled_plugin",
        "export_installed_plugin",
        "bundle_readiness",
        "export_plugin_spec"
    ]
);
command_protocol!(
    memory_protocol,
    "memory.rs",
    [
        "get_memory_profile",
        "update_memory_profile",
        "clear_memory_profile",
        "get_memory_overview",
        "list_pending_memory",
        "suggest_memory",
        "organize_memory",
        "get_memory_organize_history",
        "confirm_pending_memory",
        "ignore_pending_memory",
        "never_pending_memory",
        "list_recent_work_memory",
        "upsert_recent_work_memory",
        "archive_recent_work_memory",
        "delete_memory_preference",
        "update_memory_preference",
        "update_work_context_memory",
        "delete_work_context_memory",
        "update_timed_memory",
        "delete_timed_memory",
        "edit_last_turn"
    ]
);
command_protocol!(
    monitor_protocol,
    "monitor.rs",
    [
        "get_monitor_snapshot",
        "discover_local_vllm",
        "get_backend_status"
    ]
);
command_protocol!(
    pet_protocol,
    "pet.rs",
    [
        "begin_detach_drag",
        "set_pet_enabled",
        "get_pet_scale",
        "set_pet_scale",
        "set_pet_activity_visible",
        "save_pet_position",
        "save_pet_vertical_alignment",
        "open_main_from_pet",
        "take_pet_navigation",
        "queue_pet_reply",
        "take_pet_reply",
        "get_selected_pet",
        "set_selected_pet"
    ]
);
command_protocol!(
    personas_protocol,
    "personas.rs",
    [
        "list_personas",
        "read_persona_body",
        "equip_persona",
        "create_persona",
        "update_persona",
        "delete_persona",
        "save_session_persona_events",
        "get_session_persona_events",
        "save_session_pinvou_reviews",
        "get_session_pinvou_reviews",
        "unequip_persona",
        "get_active_persona"
    ]
);
command_protocol!(
    projects_protocol,
    "projects.rs",
    [
        "list_projects",
        "create_project",
        "update_project",
        "delete_project",
        "move_session_to_project",
        "ensure_folder_projects",
        "projects_set_never_materialize",
        "align_session_to_project",
        "rebind_workspace_root"
    ]
);
command_protocol!(
    runtime_protocol,
    "runtime.rs",
    [
        "cancel_generation",
        "get_platform_capabilities",
        "list_shell_tasks",
        "cancel_shell_task"
    ]
);
command_protocol!(
    remote_control_protocol,
    "remote_control.rs",
    [
        "web_access_enable",
        "web_access_disable",
        "web_access_status",
        "web_access_rotate",
        "web_access_revoke_host_workspace",
        "web_access_bridge_ready",
        "web_access_rpc_begin",
        "web_access_rpc_respond",
        "web_access_publish_event",
        "web_access_list_host_files",
        "web_access_list_sessions",
        "web_access_list_archived_sessions",
        "web_access_create_session",
        "web_access_load_session_chunk",
        "web_access_cancel_session_download",
        "web_access_ingest_file",
        "web_access_upload_attachment_chunk",
        "web_access_abort_attachment_upload",
        "web_access_discard_attachment",
        "web_access_read_conversation_attachment_chunk",
        "web_access_create_session_and_chat",
        "web_access_create_session_and_chat_with_model",
        "web_access_chat",
        "web_access_create_codex_acp_session",
        "web_access_list_codex_workspace",
        "web_access_search_codex_workspace",
        "web_access_preview_codex_workspace_file",
        "web_access_get_codex_workspace_changes",
        "web_access_get_codex_workspace_diff",
        "web_access_cancel_codex_acp",
        "web_access_codex_acp_prompt",
        "web_access_get_codex_acp_timeline",
        "web_access_get_codex_acp_session_info",
        "web_access_set_codex_acp_model",
        "web_access_set_codex_acp_mode",
        "web_access_set_codex_acp_config_option",
        "web_access_get_codex_acp_pending_permissions",
        "web_access_respond_codex_acp_permission",
        "web_access_get_codex_acp_pending_elicitations",
        "web_access_respond_codex_acp_elicitation",
        "web_access_list_codex_acp_sessions",
        "web_access_list_acp_agents",
        "web_access_get_acp_agent_status",
        "web_access_transcribe_voice_audio",
        "web_access_read_artifact_chunk",
        "web_access_update_settings",
        "web_access_artifact_info",
        "web_access_read_artifact_text",
        "web_access_write_artifact_text",
        "web_access_read_artifact_image_b64",
        "web_access_read_artifact_thumbnail",
        "web_access_render_artifact_visual"
    ]
);
command_protocol!(
    scheduled_protocol,
    "scheduled.rs",
    [
        "list_scheduled_tasks",
        "read_scheduled_task",
        "list_scheduled_task_runs",
        "list_scheduled_runs",
        "create_scheduled_task",
        "update_scheduled_task",
        "pause_scheduled_task",
        "resume_scheduled_task",
        "set_scheduled_task_pinned",
        "delete_scheduled_task",
        "run_scheduled_task_now",
        "mark_scheduled_run_viewed",
        "scheduled_task_chat_prompt"
    ]
);
command_protocol!(
    sessions_protocol,
    "sessions.rs",
    [
        "clear_session",
        "list_sessions",
        "list_archived_sessions",
        "fork_session",
        "create_session",
        "get_session_workspace_binding",
        "load_session",
        "get_session_transcript_revision",
        "delete_session",
        "export_session",
        "import_session_archive",
        "rename_session",
        "set_session_pinned",
        "set_session_archived",
        "get_or_create_aux_session",
        "discard_aux_session",
        "reset_aux_session",
        "get_active_session",
        "save_session_messages",
        "save_session_artifacts",
        "save_session_pinvou_scene_events",
        "get_session_pinvou_scene_events",
        "save_session_steered_messages",
        "get_session_steered_messages",
        "list_workspace_files"
    ]
);
command_protocol!(
    settings_protocol,
    "settings.rs",
    [
        "get_settings",
        "get_ask_on_guardrail_default",
        "set_ask_on_guardrail_default",
        "submit_feedback",
        "get_effective_model_config",
        "list_models",
        "probe_local_server_kind",
        "reveal_model_api_key",
        "save_model",
        "delete_model",
        "set_active_model",
        "set_session_model",
        "get_session_model_id",
        "get_session_model_ref",
        "get_image_input_capability",
        "test_search_provider",
        "test_model_connection",
        "probe_endpoint_models",
        "test_image_input_capability",
        "update_settings",
        "update_search_settings",
        "save_settings_and_restart",
        "save_search_settings_and_restart"
    ]
);
command_protocol!(
    timeline_protocol,
    "timeline.rs",
    ["get_session_timeline", "get_session_stats"]
);
command_protocol!(
    startup_protocol,
    "startup.rs",
    ["report_frontend_startup", "reveal_startup_window"]
);
command_protocol!(
    updater_protocol,
    "updater.rs",
    [
        "get_app_version",
        "check_for_update",
        "download_update",
        "install_update",
        "restart_app",
        "cancel_download",
        "report_pending_update_result"
    ]
);
command_protocol!(
    voice_protocol,
    "voice.rs",
    [
        "set_voice_shortcut_enabled",
        "set_voice_shortcut_recording",
        "transcribe_voice_audio",
        "postprocess_voice_text",
        "reset_microphone_permission",
        "voice_asr_status",
        "install_voice_asr",
        "cancel_voice_asr"
    ]
);
// 多智能体（会话内主动委派，ADR-0006）。独立入口/台账/审批命令已随收缩
// 退役，只剩子智能体执行记录的只读投影；开关命令在 interaction.rs。
command_protocol!(
    multiagent_protocol,
    "multiagent.rs",
    ["list_subagent_transcripts", "read_subagent_transcript"]
);
// The four files below were previously outside the protocol snapshot; this is
// additive coverage, and the command lists match the current source files.
command_protocol!(
    acp_providers_protocol,
    "acp_providers.rs",
    [
        "list_acp_providers",
        "save_acp_provider",
        "delete_acp_provider",
        "switch_acp_provider",
        "switch_acp_provider_official",
        "uninstall_acp_agent",
        "cancel_acp_agent_install",
        "get_acp_provider_key",
        "logout_acp_agent",
        "export_acp_providers",
        "import_acp_providers",
        "probe_acp_agent_models",
        "set_codex_acp_session_provider"
    ]
);
command_protocol!(
    remote_knowledge_protocol,
    "remote_knowledge.rs",
    [
        "remote_kb_connections",
        "remote_kb_request_join",
        "remote_kb_probe_private_endpoint",
        "remote_kb_request_join_confirmed",
        "remote_kb_connection_identity",
        "remote_kb_pending_joins",
        "remote_kb_refresh_join",
        "remote_kb_cancel_join",
        "remote_kb_create_share",
        "remote_kb_shares",
        "remote_kb_stop_share",
        "remote_kb_join_requests",
        "remote_kb_approve_join_request",
        "remote_kb_reject_join_request",
        "remote_kb_model_status",
        "remote_kb_download_model",
        "remote_kb_devices",
        "remote_kb_update_device",
        "remote_kb_update_collection",
        "remote_kb_remove_device",
        "remote_kb_trashed_collections",
        "remote_kb_trashed_documents",
        "remote_kb_permanently_delete_collection",
        "remote_kb_permanently_delete_document",
        "remote_kb_remove_connection",
        "remote_kb_collections",
        "remote_kb_create_collection",
        "remote_kb_delete_collection",
        "remote_kb_restore_collection",
        "remote_kb_documents",
        "remote_kb_document_statuses",
        "remote_kb_discover_folder_files",
        "remote_kb_upload_files",
        "remote_kb_replace_document",
        "remote_kb_delete_document",
        "remote_kb_restore_document",
        "remote_kb_download_document",
        "remote_kb_search",
        "session_mounted_remote_collections",
        "session_add_mounted_remote_collection",
        "session_set_mounted_remote_collection_enabled",
        "session_remove_mounted_remote_collection"
    ]
);
command_protocol!(
    shared_knowledge_host_protocol,
    "shared_knowledge_host.rs",
    [
        "shared_kb_host_status",
        "shared_kb_host_lan_endpoints",
        "shared_kb_discover_nearby",
        "shared_kb_host_install",
        "shared_kb_host_upgrade",
        "shared_kb_host_reconnect",
        "shared_kb_host_set_owner_device",
        "shared_kb_host_remove",
        "shared_kb_host_backup",
        "shared_kb_host_restore"
    ]
);
command_protocol!(
    diagnostics_protocol,
    "diagnostics.rs",
    ["record_authority_sync_diagnostics"]
);

// Round-34 MAJOR-2: the reset's emit-before-error sequencing must be
// EXECUTED, not inferred — the pre-fix bug (event gated behind the
// command's `?`) left web clients buffering a stale aux transcript when
// the create half failed after the delete half committed.
#[test]
fn reset_finish_emits_the_committed_delete_even_when_the_create_half_failed() {
    use crate::app::commands::sessions::reset_aux_session_finish;

    // The exact post-fix failure shape: delete committed (Some), create
    // half failed (Err) — the event fires AND the error still returns.
    let outcome: (Option<String>, Result<(), std::io::Error>) = (
        Some("aux-parent".to_string()),
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the parent session no longer exists",
        )),
    );
    let emitted = std::cell::RefCell::new(Vec::new());
    let result = reset_aux_session_finish(outcome, |aux_id| {
        emitted.borrow_mut().push(aux_id.to_string());
    });
    assert!(
        result.is_err(),
        "the create-half failure must still surface to the command"
    );
    assert_eq!(
        emitted.borrow().clone(),
        vec!["aux-parent".to_string()],
        "the committed delete's event must fire before the error returns"
    );

    // Control: no committed delete, no event, and success passes through.
    let emitted = std::cell::RefCell::new(Vec::new());
    let result: Result<u8, std::io::Error> = reset_aux_session_finish((None, Ok(7u8)), |aux_id| {
        emitted.borrow_mut().push(aux_id.to_string());
    });
    assert_eq!(result.expect("success passes through"), 7);
    assert!(emitted.borrow().is_empty(), "no committed delete, no event");

    // And the event still fires on the success shape (fresh session).
    let emitted = std::cell::RefCell::new(Vec::new());
    let result: Result<u8, std::io::Error> =
        reset_aux_session_finish((Some("aux-parent".to_string()), Ok(7u8)), |aux_id| {
            emitted.borrow_mut().push(aux_id.to_string());
        });
    assert_eq!(result.expect("success passes through"), 7);
    assert_eq!(emitted.borrow().clone(), vec!["aux-parent".to_string()]);
}

// Round-34 minor 17: the four inline aux refusals are command-layer guards
// with no executable driver (State/AppHandle construction is not unit-wide),
// so their presence is pinned by source shape — a deleted guard flips its
// pin red.
#[test]
fn aux_refusal_guards_stay_in_their_commands() {
    let sessions = include_str!("sessions.rs");
    let interaction = include_str!("interaction.rs");
    let projects = include_str!("projects.rs");

    // The discard command was removed with its dead frontend chain; the
    // remaining three refusals stay pinned.
    assert!(
        interaction
            .contains("set_multi_agent_mode: auxiliary conversations do not take multi-agent mode"),
        "set_multi_agent_mode must reject aux ids explicitly",
    );
    assert!(
        sessions.contains(
            "rename_session: auxiliary conversations are managed through their main session"
        ),
        "rename_session must keep its aux refusal",
    );
    assert!(
        sessions.contains(
            "set_session_pinned: auxiliary conversations are managed through their main session"
        ),
        "set_session_pinned must keep its aux refusal",
    );
    assert!(
        sessions.contains(
            "set_session_archived: auxiliary conversations are managed through their main session"
        ),
        "set_session_archived must keep its aux refusal",
    );
    assert!(
        projects.contains("move_session_to_project: auxiliary conversations are managed through their main session"),
        "move_session_to_project must keep its aux refusal",
    );
    // Round-36 minor 3: the newest campaign member (round-34 minor 6).
    let settings = include_str!("settings.rs");
    assert!(
        settings.contains(
            "set_session_model: auxiliary conversations inherit the main session's model"
        ),
        "set_session_model must keep its aux refusal",
    );
    // The sched- send gates go through the alias-defeating predicate, not
    // exact prefix matching (round-34 minor 4; the contains() form was
    // corrected to the exact call shape — a re-spelled prefix would
    // false-pass a substring hunt, round-35 minor 8). The duplicated
    // per-sender gates were folded into the shared admit_reserved_turn
    // prelude (dead-code wave RT3 F-RT3-1), so the predicate now appears
    // exactly once there and every reserved-turn sender (send /
    // edit-resend / eval) inherits it; a deleted guard still flips red.
    let pool = include_str!("../../features/assistant/engine_pool.rs");
    assert!(
        pool.matches("crate::features::sessions::is_sched_session_id(session_id)")
            .count()
            >= 1,
        "the shared sched- send gate must use the case-insensitive predicate",
    );
    assert!(
        !pool.contains("starts_with(\"sched-\")"),
        "no sched- send gate may keep the exact prefix check",
    );
}

// Round-35 MAJOR-2: the aux-cascade wiring inside
// `EnginePool::delete_chat_session` is load-bearing production routing (its
// doc forbids substituting a bare delete) and had NO executing caller — a
// mutation swapping the wrapper for a direct gate call kept every Rust test
// green. Source-shape pin (the same class as the refusal pins above): the
// method body must route through `delete_chat_session_with_aux_cascade`
// and must not call the gate directly.
#[test]
fn delete_chat_session_keeps_its_aux_cascade_wrapper() {
    let pool = include_str!("../../features/assistant/engine_pool.rs");
    let method_start = pool
        .find("pub(crate) async fn delete_chat_session(")
        .expect("delete_chat_session must exist");
    let method_end = pool[method_start..]
        .find("/// Atomically reset a task's auxiliary conversation")
        .expect("the next method doc must exist");
    let body = &pool[method_start..method_start + method_end];
    assert!(
        body.contains("delete_chat_session_with_aux_cascade("),
        "delete_chat_session must route through the aux-cascade wrapper (the gate call inside it is the wrapper's own closure argument — the reviewed mutation removes the wrapper call entirely, which fails this pin)",
    );
}

// Round-2 review M-R2: the reserved-turn gate hold (admit_reserved_turn
// returns the per-session turn gate and every sender keeps it alive across
// get_or_spawn + engine submission) is load-bearing concurrency wiring — it
// upholds the cascade-cancel enqueue-ordering invariant documented on the
// module's cancel path — and has NO executing test: dropping the returned
// guard in a sender compiles and keeps the whole suite green (mutation-proven
// during the round-2 review). Source-shape pin: each reserved-turn sender
// body must destructure the returned gate binding and must not drop it early.
#[test]
fn reserved_turn_senders_hold_the_turn_gate_through_submission() {
    let pool = include_str!("../../features/assistant/engine_pool.rs");
    let spans = [
        (
            "async fn send_reserved_eval_user_message(",
            "pub(crate) async fn send_reserved_user_message(",
        ),
        (
            "pub(crate) async fn send_reserved_user_message(",
            "pub(crate) async fn run_scheduled_turn<F, Fut>(",
        ),
        (
            "pub(crate) async fn edit_last_turn_reserved(",
            "pub async fn compact_now(&self, session_id: &str) -> Result<()> {",
        ),
    ];
    for (start_marker, end_marker) in spans {
        let start = pool
            .find(start_marker)
            .unwrap_or_else(|| panic!("{start_marker} must exist"));
        let end = pool[start..]
            .find(end_marker)
            .unwrap_or_else(|| panic!("{end_marker} must follow {start_marker}"));
        let body = &pool[start..start + end];
        assert!(
            body.contains("let (reservation, _turn_gate) = "),
            "{start_marker} must keep the turn gate binding returned by admit_reserved_turn alive across engine submission — dropping it (e.g. `let (reservation, _)`) reopens the admitted-but-not-submitted window where a phase-2 cascade cancel can enqueue CancelSubAgents after the new turn's SendMessage",
        );
        assert!(
            body.contains("admit_reserved_turn("),
            "{start_marker} must admit through the shared prelude",
        );
        assert!(
            !body.contains("drop(_turn_gate)"),
            "{start_marker} must not drop the turn gate before submission completes",
        );
    }
}

// Round-6 review M6: the web edit_last_turn optimistic-concurrency guard is
// only meaningful in its wiring position — checked inside the turn gate
// (after `reserve_turn`, before the reserved submission) so a mismatched
// revision fails safe with the uncommitted reservation dropped and the
// transcript untouched. The helper has an executing test; the wiring does not
// (needs a full app harness). Source-shape pin: the guard must sit between
// the reservation and the reserved submission in the web command body.
#[test]
fn web_edit_last_turn_checks_the_revision_guard_inside_the_turn_gate() {
    let source = include_str!("memory.rs");
    let start = source
        .find("pub async fn edit_last_turn(")
        .expect("edit_last_turn must exist");
    let body = &source[start..];
    let body = &body[..body
        .find("\n#[tauri::command]")
        .or_else(|| body.find("\n#[cfg(test)]"))
        .expect("edit_last_turn body must be terminated by the next command or the test module")];
    let reserve = body
        .find("pool\n        .reserve_turn(&sid)")
        .or_else(|| body.find(".reserve_turn(&sid)"))
        .expect("edit_last_turn must hold the turn gate via reserve_turn");
    let guard = body
        .find("ensure_transcript_revision_current(&store, &sid, expected)?")
        .expect("edit_last_turn must run the revision guard when a revision is supplied");
    let submit = body
        .find("edit_last_turn_reserved(")
        .expect("edit_last_turn must submit through the reserved path");
    assert!(
        reserve < guard && guard < submit,
        "the revision guard must run inside the turn gate: after reserve_turn (a refusal drops \
         the uncommitted reservation) and before edit_last_turn_reserved (no partial mutation)"
    );
    assert!(
        body.contains("if let Some(expected) = expected_transcript_revision.as_deref()"),
        "the guard must stay conditional on the supplied revision (old clients unaffected)"
    );
}

// Round-36 minors 4+5: the two aux-classification surfaces an independent
// re-enumeration found beyond the 26 guard sites. The deliverables index is a
// cross-session surface, so it must skip aux records by the derived-id rule;
// the ACP classification must never call an aux id ACP — an aux of an ACP
// main inherits the exact ACP model string, so sniffing alone would let a
// raw-metadata scan hand a full-tool ACP agent an aux id outside the
// EnginePool pins.
#[test]
fn aux_stays_out_of_the_deliverables_index_and_acp_classification() {
    let deliverables = include_str!("../../features/deliverables.rs");
    assert!(
        deliverables.contains("crate::features::sessions::is_aux_session_id"),
        "the deliverables index must skip aux records (round-36 minor 4)",
    );
    let acp = include_str!("../../features/codex_acp/mod.rs");
    assert!(
        acp.matches("crate::features::sessions::is_aux_session_id")
            .count()
            >= 2,
        "is_acp_metadata and is_acp must both reject aux ids (round-36 minor 5)",
    );
}

// Round-5 review: the round-4 skipped-disclosure regression lived in THIS
// shell (flattening the command to `Ok(impl()?.rows)`), and the core
// contract in features::deliverables cannot pin it — a flattened shell
// compiles cleanly and passes every core test, while the JS merge maps a
// bare array to `{rows: [], skipped: []}`, silently re-creating the
// empty-panel bug. The command fn is executed directly so a signature or
// shape regression fails here, at the layer that owns it.
#[tokio::test]
async fn gui_command_shell_forwards_rows_and_skipped() {
    use crate::features::deliverables::DeliverableIndex;

    let (_lock, _home, _host) =
        crate::features::deliverables::gui_index_contract_tests::run_in_scratch_home();

    let shell: DeliverableIndex = super::artifacts::list_deliverable_index_v2()
        .await
        .expect("gui command");
    assert_eq!(shell.rows.len(), 1, "the shell keeps the rows");
    assert_eq!(shell.rows[0].session_id, "s-ok");
    assert_eq!(
        shell.skipped,
        vec!["s-huge".to_string()],
        "the shell must return DeliverableIndex whole, not flatten to rows"
    );
}

// Round-9 review (mixed-version web/desktop pairings): the UNVERSIONED
// command is the legacy wire surface an older, independently deployed web
// dist still consumes — its shape must stay a bare row array and a scan
// failure must degrade to an empty array, never a rejection (the dist
// handles rejections by rendering an empty panel). The rich shape is
// separately negotiated on list_deliverable_index_v2; this executing test
// pins the legacy side so the two contracts cannot silently swap.
#[tokio::test]
async fn legacy_list_deliverable_index_shell_keeps_the_bare_array_contract() {
    let (_lock, _home, _host) =
        crate::features::deliverables::gui_index_contract_tests::run_in_scratch_home();

    let rows: Vec<crate::features::deliverables::DeliverableItem> =
        super::artifacts::list_deliverable_index()
            .await
            .expect("gui command");
    assert_eq!(rows.len(), 1, "the legacy shell keeps the rows");
    assert_eq!(rows[0].session_id, "s-ok");

    // The degradation half: an undecidable sessions root must NOT reject
    // here (main's historical semantics never rejected, and the legacy dist
    // renders any rejection as an empty panel anyway) — it degrades to an
    // empty array. Shadow the sessions dir with a regular file so read_dir
    // fails with something other than NotFound (that arm is the clean-empty
    // case, not the failure case).
    let sessions = _home.path().join("sessions");
    std::fs::remove_dir_all(&sessions).expect("drop seeded sessions dir");
    std::fs::write(&sessions, b"not a directory").expect("shadow sessions root");
    let rows: Vec<crate::features::deliverables::DeliverableItem> =
        super::artifacts::list_deliverable_index()
            .await
            .expect("gui command");
    assert!(
        rows.is_empty(),
        "legacy shell degrades a scan failure to an empty array"
    );
}

/// 评审 5812242993（MINOR）：decide_approval 的授予/拒绝缓存写必须先过会话
/// 存活门——engine 往返期间会话被并发删除时，从未重绑会话（origin_generation
/// = None）的 None==Null 代比对恒过，迟交缓存会写进已消亡会话且无人清除；
/// agentic id 进程内复用时同族 key 即成跨生命周期放行。门是命令层一行接线
/// （`session_live` 采样自 durable_session_record_is_absent），行为面难做
/// 端到端（需要整条 tauri 命令栈），按本文件先例用源码钉锁住：删门即红。
#[test]
fn decide_approval_gates_memory_writes_on_session_liveness() {
    let body = include_str!("interaction.rs");
    let start = body
        .find("let session_live = !store.durable_session_record_is_absent(&session_id);")
        .expect("decide_approval must sample session liveness before the cache writes");
    // interaction.rs 同样携带多字节注释，盲切字节会 panic 在 char boundary
    // 上（同文件 session_purged_hook 钉的 round-13 教训）：按字符边界取窗。
    // 窗口 1800：容纳 round-32 在 liveness 采样与授权写之间插入的 outcome
    // 恒真不变式注释（三个字节级别：注释 +约150B，齿不变——两次缓存写仍须
    // 各自带 session_live 门）。
    let window_end = body.len().min(start + 1800);
    let window_end = body
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= window_end)
        .last()
        .unwrap_or(0);
    let window = &body[start..window_end];
    assert!(
        window.contains("decision == \"allow_for_session\" && session_live"),
        "the grant write must be gated on session liveness (stale grant into a deleted session must not be recorded)"
    );
    assert!(
        window.contains("decision == \"deny\" && session_live"),
        "the denial write must be gated on session liveness (same leak, fail-safe direction)"
    );
}
