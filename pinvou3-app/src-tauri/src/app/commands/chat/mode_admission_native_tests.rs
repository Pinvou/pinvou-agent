// architecture-guard: allow-target-cfg -- Exercise the real command and EnginePool using the Windows native command fixture.
#![cfg(windows)]

use super::{SerializableMode, chat_with_reservation};
use crate::app::commands::native_test_support::with_native_pool;
use crate::app::commands::personas::equip_persona;
use crate::platform::paths;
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
