// architecture-guard: allow-target-cfg -- Exercise the real command and EnginePool using the Windows native command fixture.
#![cfg(windows)]

//! The Windows-native `native_verified_mode_survives_knowledge_refresh` test is
//! authoritative for the verified mode carried through `chat_with_reservation`.
//! It changes the live mode during knowledge refresh and checks the mode used
//! at submission through the real EnginePool. Portable source pins check call
//! presence and order only.

use super::{SerializableMode, chat_with_reservation};
use crate::app::commands::native_test_support::with_native_pool;
use crate::app::commands::personas::equip_persona;
use crate::features::assistant::route_wire_cap_tests::start_wire_cap_probe;
use crate::platform::paths;
use crate::platform::prefs::UserPrefs;
use crate::platform::test_support::EnvRestore;
use std::future::{Future, poll_fn};
use std::task::Poll;
use std::time::Duration;
use tauri::Manager;

#[test]
fn native_mode_refusal_releases_the_chat_reservation() {
    with_native_pool("chatmode", |app, store, pool, runtime| {
        // A missing saved-model binding stops any unexpected admission before client setup.
        let missing_model = "native-mode-refusal-missing-model";
        let session = store
            .create_new(
                "deepseek-chat".into(),
                Some(missing_model.into()),
                paths::pinvou3_home(),
            )
            .unwrap();
        let sid = session.metadata.id;
        store.set_mode(&sid, SerializableMode::Plan).unwrap();
        assert_eq!(
            store.session_model_override(&sid).as_deref(),
            Some(missing_model)
        );
        let persona = "pinvou-card-creator";
        runtime
            .block_on(equip_persona(
                sid.clone(),
                persona.into(),
                app.handle().clone(),
                app.state(),
            ))
            .unwrap();
        let pending_body = store
            .mode_state(&sid)
            .pending_persona_body
            .expect("equipping a real persona must stage its one-shot body");
        assert_eq!(store.active_persona_id(&sid).as_deref(), Some(persona));

        let reservation = pool.reserve_turn(&sid).unwrap();
        assert!(pool.reserve_turn(&sid).is_err());
        let result = runtime.block_on(chat_with_reservation(
            "A message that would set the session title".into(),
            None,
            sid.clone(),
            None,
            Some(SerializableMode::Yolo),
            reservation,
            pool,
            store,
            app.handle(),
        ));

        assert_eq!(result, Err("session_mode_changed".into()));
        let after = store.load(&sid).unwrap();
        assert_eq!(after.metadata.title, session.metadata.title);
        assert!(after.messages.is_empty());
        assert_eq!(store.active_persona_id(&sid).as_deref(), Some(persona));
        assert_eq!(
            store.mode_state(&sid).pending_persona_body.as_deref(),
            Some(pending_body.as_str())
        );
        let retry = pool
            .reserve_turn(&sid)
            .expect("a rejected mode must release the turn");
        retry.ensure_active().unwrap();
    });
}

#[test]
fn native_verified_mode_survives_knowledge_refresh() {
    with_native_pool("chatmode", |app, store, pool, runtime| {
        runtime.block_on(async {
            let (base_url, probe, server) = start_wire_cap_probe().await;
            let model = "native-mode-admission-probe";
            let environment = [
                "DEEPSEEK_PROVIDER",
                "DEEPSEEK_MODEL",
                "DEEPSEEK_BASE_URL",
                "DEEPSEEK_API_KEY",
                "NO_PROXY",
            ];
            let _restore = EnvRestore::capture(&environment);
            // Route this test only to the local probe even when the developer
            // has provider overrides.
            // SAFETY: The native fixture holds ENV_LOCK during all env writes.
            unsafe {
                std::env::remove_var("DEEPSEEK_PROVIDER");
                std::env::remove_var("DEEPSEEK_MODEL");
                std::env::set_var("DEEPSEEK_BASE_URL", &base_url);
                std::env::remove_var("DEEPSEEK_API_KEY");
                std::env::set_var("NO_PROXY", "127.0.0.1");
            }
            let local_model = serde_json::from_value(serde_json::json!({
                "id": model,
                "name": model,
                "preset": "deepseek",
                "model": model,
                "base_url": base_url,
                "auth_mode": "none",
            }))
            .unwrap();
            UserPrefs::update_transaction(|prefs| {
                prefs.advanced.saved_models = vec![local_model];
                prefs.advanced.active_model_id = Some(model.into());
                Ok(())
            })
            .unwrap();

            let sid = store
                .create_new(model.into(), Some(model.into()), paths::pinvou3_home())
                .unwrap()
                .metadata
                .id;
            store.set_mode(&sid, SerializableMode::Plan).unwrap();
            store.set_mounted_collection(&sid, Some(42));
            assert_eq!(store.mounted_collection_ids(&sid), vec![42]);
            let reservation = pool.reserve_turn(&sid).unwrap();
            let message = "Check the mode used for this turn";
            let mut chat = Box::pin(chat_with_reservation(
                message.into(),
                None,
                sid.clone(),
                None,
                Some(SerializableMode::Plan),
                reservation,
                pool,
                store,
                app.handle(),
            ));

            pool.with_live_engine_table_locked_for_test(async {
                // The mounted knowledge path waits on the live-engine table
                // after admission and before assembling the real engine turn.
                let pending = poll_fn(|cx| Poll::Ready(chat.as_mut().poll(cx).is_pending())).await;
                assert!(pending, "admitted chat must wait for the knowledge refresh");
                // The mode command persists before hot-syncing the engine table.
                // Exercise that same store mutation while this fixture owns the table.
                store
                    .set_mode_reported(&sid, SerializableMode::Yolo)
                    .unwrap();
                assert_eq!(store.mode_state(&sid).mode, SerializableMode::Yolo);
            })
            .await;
            let request = async {
                tokio::time::timeout(Duration::from_secs(30), chat)
                    .await
                    .map_err(|_| "chat submission timed out".to_string())??;
                tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        let request = probe
                            .bodies
                            .lock()
                            .unwrap()
                            .iter()
                            .filter_map(|body| serde_json::from_str::<serde_json::Value>(body).ok())
                            .find(|request| {
                                request["model"].as_str() == Some(model)
                                    && request["messages"].is_array()
                            });
                        if let Some(request) = request {
                            break request;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .map_err(|_| "the loopback probe did not receive a chat request".to_string())
            }
            .await;
            let stored_mode = store.mode_state(&sid).mode;
            // Reclaim the native forwarder before releasing the isolated data
            // directory even when submission or receipt collection failed.
            pool.evict(&sid).await;
            server.abort();
            let _ = server.await;
            let messages = request.unwrap()["messages"].to_string();
            assert!(messages.contains(message));
            assert!(
                messages.contains("本轮为 Plan 模式，只读调研"),
                "the actual model request must retain the admitted Plan mode"
            );
            assert_eq!(stored_mode, SerializableMode::Yolo);
        });
    });
}
