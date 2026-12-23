#[cfg(test)]
pub(super) use deepseek_tui::models::Message;
pub(super) use deepseek_tui::session_manager::{SavedSession, SessionMetadata};
pub(super) use deepseek_tui::tools::user_input::{UserInputAnswer, UserInputResponse};
pub(super) use serde::{Deserialize, Serialize};
pub(super) use tauri::{AppHandle, Emitter, Manager, State};

pub(super) use crate::features::assistant::engine_pool::EnginePool;
pub(super) use crate::features::knowledge::KnowledgeService;
pub(super) use crate::features::monitor::{MonitorSnapshot, MonitorState, VllmSnapshot};
pub(super) use crate::features::sessions::{SerializableMode, SessionModeState};
pub(super) use crate::features::sessions::{SessionKind, SessionStore};
pub(super) use crate::platform::credential_store::{
    CredentialEditAction, CredentialState, CredentialStore, SystemCredentialStore,
};
pub(super) use crate::platform::prefs::{
    AdvancedPrefs, ChatPrefs, ColorScheme, Language, SavedModel, SearchPrefs, SidebarPrefs, Theme,
    UserPrefs,
};

/// Keep the Tauri transport boundary in `app::commands` while domain modules
/// retain the implementation. The generated function deliberately keeps the
/// original name and signature, so the frontend protocol does not change.
macro_rules! async_command_passthrough {
    ($domain:ident, $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty) => {
        #[tauri::command]
        pub async fn $name($($arg: $ty),*) -> $ret {
            $domain::$name($($arg),*).await
        }
    };
}

macro_rules! sync_command_passthrough {
    ($domain:ident, $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty) => {
        #[tauri::command]
        pub fn $name($($arg: $ty),*) -> $ret {
            $domain::$name($($arg),*)
        }
    };
    ($domain:ident, $name:ident($($arg:ident: $ty:ty),* $(,)?)) => {
        #[tauri::command]
        pub fn $name($($arg: $ty),*) {
            $domain::$name($($arg),*)
        }
    };
}

pub(super) use async_command_passthrough;
pub(super) use sync_command_passthrough;

/// Unified redaction at the command-layer error exit: `context` + redacted error string (credentials/keys
/// must not pass through verbatim to the frontend). Hoisted from the old settings.rs local; shared by settings / memory.
pub(crate) fn sanitize_command_error(context: &str, err: impl std::fmt::Display) -> String {
    format!(
        "{context}: {}",
        crate::platform::credential_store::redact_secret(&err.to_string())
    )
}

/// Resolve the current session id: prefer the argument, else
/// `store.active_id()`; when both are absent return None and let the caller
/// pick the fallback semantics (error or silent skip, e.g. memory's optional
/// refresh).
pub(super) fn resolve_session_id(
    session_id: Option<String>,
    store: &SessionStore,
) -> Option<String> {
    session_id.or_else(|| store.active_id())
}

/// Resolve the current session id, erroring uniformly with
/// `"no active session"` when none is active.
///
/// 收敛原本散落在 workflows/interaction/memory/chat 共 14 处的
/// `session_id.or_else(|| store.active_id()).ok_or_else(|| "no active session")`
/// 惯用法。行为保持不变：入参非空用入参，否则回退活跃会话，仍无则报错。
pub(super) fn require_active_sid(
    session_id: Option<String>,
    store: &SessionStore,
) -> Result<String, String> {
    resolve_session_id(session_id, store).ok_or_else(|| "no active session".to_string())
}

/// 导出文件名守卫（`assistant_response` / `sessions` 的导出命名共用）：只取输入
/// 的基础文件名，剥掉调用方扩展名后校验长度与控制/路径敏感字符；异常输入回退
/// 到调用方拼好的完整 fallback 文件名。扩展名的剥离与拼接（含 `.tar.xz` 多段
/// 扩展）由调用方经 `extension` 传入，返回值恒带该扩展名。
pub(super) fn safe_export_stem(name: &str, extension: &str, fallback: &str) -> String {
    let Some(name) = std::path::Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return fallback.to_string();
    };
    let stem = name
        .trim()
        .trim_end_matches(&format!(".{extension}"))
        .trim_end_matches(['.', ' ']);
    if stem.is_empty()
        || stem.len() > 120
        || stem
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
    {
        fallback.to_string()
    } else {
        format!("{stem}.{extension}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PINVOU3_HOME` 的进程级测试隔离守卫:保存旧值 → 切到 `temp_dir()` 下唯一目录 →
    /// Drop 时恢复旧值并删除目录。覆盖成功 / 失败 / panic 路径,避免硬编码 `/tmp`
    /// (Windows 不可用) 与测试间环境泄漏。
    struct PinvouHomeGuard {
        prev: Option<String>,
        dir: std::path::PathBuf,
    }

    impl PinvouHomeGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "pinvou3-{}-test-{}-{}",
                label,
                std::process::id(),
                crate::platform::paths::tests::unique_suffix()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let prev = std::env::var("PINVOU3_HOME").ok();
            // SAFETY: holding platform::paths::tests::ENV_LOCK; env writes serialized in-process.
            unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
            Self { prev, dir }
        }
    }

    impl Drop for PinvouHomeGuard {
        fn drop(&mut self) {
            match &self.prev {
                // SAFETY: holding platform::paths::tests::ENV_LOCK;
                // env writes serialized in-process.
                Some(v) => unsafe { std::env::set_var("PINVOU3_HOME", v) },
                // SAFETY: holding platform::paths::tests::ENV_LOCK;
                // env writes serialized in-process.
                None => unsafe { std::env::remove_var("PINVOU3_HOME") },
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 无入参且 store 无活跃会话 → Err("no active session")。
    /// 有入参 → Ok(入参)，忽略 store 活跃态。
    #[test]
    fn require_active_sid_resolves_explicit_then_active_then_err() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _home = PinvouHomeGuard::new("require-active-sid");
        let store = SessionStore::boot().expect("boot SessionStore");

        // 1) 入参为 Some：直接返回，不看 store。
        assert_eq!(
            require_active_sid(Some("explicit-1".into()), &store),
            Ok("explicit-1".to_string())
        );

        // 2) 入参为 None 且无活跃会话 → 报错（empty-store 分支）。
        assert_eq!(
            require_active_sid(None, &store),
            Err("no active session".to_string())
        );

        // 3) 入参为 None 且 store 有活跃会话 → 回退 active_id。
        store.set_active(Some("active-1".into()));
        assert_eq!(require_active_sid(None, &store), Ok("active-1".to_string()));

        // 4) 入参非空时即便 store 有活跃会话，也只用入参。
        assert_eq!(
            require_active_sid(Some("explicit-2".into()), &store),
            Ok("explicit-2".to_string())
        );
    }
}
