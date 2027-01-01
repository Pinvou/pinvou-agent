// architecture-guard: allow-target-cfg -- These command tests use Wry's Windows any-thread event loop. Portable tests use separate fixtures.
#![cfg(windows)]

use crate::features::assistant::engine_pool::EnginePool;
use crate::features::sessions::SessionStore;
use crate::platform::{paths, test_support::EnvRestore};
use std::sync::Arc;
use tauri::Manager;

pub(super) fn with_native_pool(
    fixture: &'static str,
    check: impl FnOnce(&tauri::App, &SessionStore, &EnginePool, &tokio::runtime::Runtime)
    + Send
    + 'static,
) {
    // Keep Wry creation and isolated application data on the same dedicated thread.
    crate::platform::test_support::run_on_engine_thread("native-command-harness", move || {
        crate::platform::test_support::with_temp_home(&format!("pinvou-native-{fixture}"), || {
            // Bridge startup also resolves the OS home for legacy prompt cleanup.
            let profile = paths::pinvou3_home().join("user-profile");
            std::fs::create_dir(&profile).unwrap();
            let _home = EnvRestore::capture(&["USERPROFILE", "HOME"]);
            // SAFETY: with_temp_home holds ENV_LOCK until this closure returns.
            unsafe {
                std::env::set_var("USERPROFILE", &profile);
                std::env::set_var("HOME", &profile);
            }
            assert_eq!(paths::user_home_dir(), profile);
            let mut context = tauri::generate_context!();
            context.config_mut().app.windows.clear();
            context.config_mut().identifier =
                format!("org.pinvou.{fixture}test{}", std::process::id());
            let app = tauri::Builder::<tauri::Wry>::default()
                .any_thread()
                .build(context)
                .unwrap();
            let store = SessionStore::boot().unwrap();
            let pool = EnginePool::new_with_dependencies(
                app.handle().clone(),
                store.clone(),
                Arc::new(|_, _| Vec::new()),
                Arc::new(|_| Vec::new()),
            )
            .unwrap();
            app.manage(store.clone());
            app.manage(pool.clone());
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap();
            check(&app, &store, &pool, &runtime);
        });
    });
}
