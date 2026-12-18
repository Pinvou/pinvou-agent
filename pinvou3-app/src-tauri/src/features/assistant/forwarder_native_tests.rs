// architecture-guard: allow-target-cfg -- The native forwarder test uses a windowless Wry app with Windows any-thread event-loop creation.
#![cfg(windows)]

use super::{Event, RecoveryReceipt, SessionStore, TurnLifecycle, TurnShellTaskRegistry};
use super::{Pinvou3Bridge, spawn_event_forwarder};
use crate::features::assistant::timing;
use crate::platform::{paths, test_support::EnvRestore};
use deepseek_tui::config::Config;
use deepseek_tui::core::engine::{Engine, EngineConfig};
use deepseek_tui::features::Feature;
use deepseek_tui::tools::shell::new_shared_shell_manager;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tauri::Listener;

#[test]
fn native_forwarder_persists_only_current_recovery_and_settles_terminal_once() {
    crate::platform::test_support::run_on_engine_thread("native-forwarder-harness", || {
        crate::platform::test_support::with_temp_home("pinvou-native-recovery-forwarder", || {
            let workspace = paths::pinvou3_home().join("workspace");
            let profile = paths::pinvou3_home().join("user-profile");
            std::fs::create_dir(&workspace).unwrap();
            std::fs::create_dir(&profile).unwrap();
            let _profile = EnvRestore::capture(&["USERPROFILE", "HOME"]);
            // SAFETY: with_temp_home holds the shared environment lock for this closure.
            unsafe {
                std::env::set_var("USERPROFILE", &profile);
                std::env::set_var("HOME", &profile);
            }

            let mut context = tauri::generate_context!();
            context.config_mut().app.windows.clear();
            context.config_mut().identifier =
                format!("org.pinvou.recoveryforwardertest{}", std::process::id());
            let app = tauri::Builder::<tauri::Wry>::default()
                .any_thread()
                .build(context)
                .unwrap();
            let emitted = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
            let capture = emitted.clone();
            app.listen("chat:transient_error", move |event| {
                capture
                    .lock()
                    .push(serde_json::from_str(event.payload()).unwrap());
            });

            let store = SessionStore::boot().unwrap();
            let session_id = store
                .create_new("recovery-fixture".into(), None, workspace.clone())
                .unwrap()
                .metadata
                .id;
            let timeline_turn = timing::start_turn(&session_id);
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut config = EngineConfig {
                    workspace: workspace.clone(),
                    ..Default::default()
                };
                config.features.disable(Feature::Mcp);
                // The retired route cannot construct a client. This test
                // needs only the handle and must avoid provider auth setup.
                let mut api = Config::default();
                api.provider = Some("antigravity".into());
                api.auth_mode = Some("none".into());
                api.base_url = Some("http://127.0.0.1:9".into());
                // Use the real handle but drive its event receiver directly. The
                // provider actor is never run and receives no model operations.
                let (_engine, handle) = Engine::new(config, &api);
                let (input, receiver) = tokio::sync::mpsc::channel(8);
                *handle.rx_event.write().await = receiver;
                let shells = new_shared_shell_manager(workspace.clone());
                let tasks = TurnShellTaskRegistry::new(shells.clone());
                let (turn_events, _turn_receiver) = tokio::sync::broadcast::channel(16);
                let mut forwarder = spawn_event_forwarder(
                    app.handle().clone(),
                    handle,
                    store,
                    Pinvou3Bridge::test_fixture(None),
                    workspace,
                    None,
                    session_id.clone(),
                    turn_events,
                    None,
                    None,
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(TurnLifecycle::default()),
                    shells,
                    tasks,
                    0,
                    Arc::new(AtomicBool::new(true)),
                );

                let waiting = RecoveryReceipt {
                    agent_id: None,
                    operation_id: Some("foreground-recovery".into()),
                    turn_id: Some("live-engine-turn".into()),
                    attempt: 2,
                    max_attempts: 20,
                    next_retry_at_ms: Some(2_000_000_000_000),
                    state: "waiting".into(),
                };
                let mut stale_foreground = waiting.clone();
                stale_foreground.operation_id = Some("stale-foreground-operation".into());
                stale_foreground.turn_id = Some("foreign-engine-turn".into());
                let mut child_waiting = waiting.clone();
                child_waiting.agent_id = Some("child-recovery".into());
                child_waiting.operation_id = Some("child-operation".into());
                let mut child_terminal = child_waiting.clone();
                child_terminal.state = "recovered".into();
                child_terminal.next_retry_at_ms = None;
                // Child receipts persist under their own agent group even
                // when they carry the origin turn id of another turn.
                let mut origin_child_waiting = child_waiting.clone();
                origin_child_waiting.agent_id = Some("origin-child".into());
                origin_child_waiting.operation_id = Some("origin-operation".into());
                origin_child_waiting.turn_id = Some("foreign-engine-turn".into());
                let mut origin_child_terminal = origin_child_waiting.clone();
                origin_child_terminal.state = "recovered".into();
                origin_child_terminal.next_retry_at_ms = None;
                let mut pending_child = child_waiting.clone();
                pending_child.agent_id = Some("pending-child".into());
                pending_child.operation_id = Some("pending-operation".into());
                let mut old_terminal = child_terminal.clone();
                old_terminal.agent_id = pending_child.agent_id.clone();
                old_terminal.operation_id = Some("previous-operation".into());
                let mut late_previous_waiting = pending_child.clone();
                late_previous_waiting.operation_id = Some("previous-operation".into());
                let mut second_pending_child = pending_child.clone();
                second_pending_child.agent_id = Some("pending-child-2".into());
                second_pending_child.operation_id = Some("pending-operation-2".into());
                let mut stopped = pending_child.clone();
                stopped.state = "stopped".into();
                stopped.next_retry_at_ms = None;
                let mut second_stopped = second_pending_child.clone();
                second_stopped.state = "stopped".into();
                second_stopped.next_retry_at_ms = None;

                input
                    .send(Event::TurnStarted {
                        turn_id: "live-engine-turn".into(),
                        created_at: chrono::Utc::now(),
                        route: None,
                        submission_id: None,
                    })
                    .await
                    .unwrap();
                for receipt in [
                    &waiting,
                    &stale_foreground,
                    &child_waiting,
                    &child_terminal,
                    &origin_child_waiting,
                    &origin_child_terminal,
                    &pending_child,
                    &old_terminal,
                    &late_previous_waiting,
                    &second_pending_child,
                ] {
                    input
                        .send(Event::ModelRecovery {
                            receipt: receipt.clone(),
                        })
                        .await
                        .unwrap();
                }
                drop(input);
                match tokio::time::timeout(Duration::from_secs(20), &mut forwarder).await {
                    Ok(joined) => joined.unwrap(),
                    Err(_) => {
                        forwarder.abort();
                        let _ = forwarder.await;
                        panic!("forwarder must drain the closed input");
                    }
                }

                // Foreground receipts follow the current turn; child receipts
                // keep their own origin turn and agent group. The older
                // operation's terminal tombstones only that operation, and the
                // stream closes both live operations in arrival order.
                let expected = [
                    (timeline_turn, &waiting),
                    ("agent:child-recovery".into(), &child_waiting),
                    ("agent:child-recovery".into(), &child_terminal),
                    ("agent:origin-child".into(), &origin_child_waiting),
                    ("agent:origin-child".into(), &origin_child_terminal),
                    ("agent:pending-child".into(), &pending_child),
                    ("agent:pending-child".into(), &old_terminal),
                    ("agent:pending-child-2".into(), &second_pending_child),
                    ("agent:pending-child".into(), &stopped),
                    ("agent:pending-child-2".into(), &second_stopped),
                ]
                .map(|(turn_id, receipt)| (turn_id, serde_json::to_value(receipt).unwrap()));
                let expected_payloads: Vec<_> = expected
                    .iter()
                    .map(|(_, receipt)| {
                        serde_json::json!({
                            "session_id": session_id,
                            "error": "Rate limit exceeded: model recovery state changed",
                            "model_recovery": receipt,
                        })
                    })
                    .collect();
                assert_eq!(*emitted.lock(), expected_payloads);

                let persisted: Vec<_> = timing::read_timeline(&session_id)
                    .unwrap()
                    .into_iter()
                    .filter(|row| row.event == "model_recovery")
                    .map(|row| {
                        (
                            row.turn_id,
                            serde_json::to_value(row.model_recovery.unwrap()).unwrap(),
                        )
                    })
                    .collect();
                timing::clear_session(&session_id);
                assert_eq!(persisted, expected);
            });
        });
    });
}
