//! Opt-in prompt evaluation through Pinvou's product turn lifecycle.
//!
//! Run with an isolated PINVOU3_HOME and a JSON AgenticTaskRequest file.
//! `code_mode` and `workspace_roots` supply the same bridge inputs as the GUI;
//! the request, model selection, tools, submission and collection remain owned
//! by the existing product runtime. This host does not create browser windows.
//!
//! Isolation is validated against the default product home: a `PINVOU3_HOME`
//! that the product's own resolver resolves to `<real home>/.pinvou3` is
//! refused, because an evaluation against the live install would write
//! transcripts/state into (and read model configuration from) it.

use std::path::PathBuf;
use std::sync::Arc;

use pinvou3_lib::agentic_task::{AgenticTaskRequest, run_agentic_task};
use pinvou3_lib::headless_bridge::run_windowless_host;
use pinvou3_lib::platform::paths::{pinvou3_home, user_home_dir};

fn evaluation_options(
    value: &serde_json::Value,
) -> Result<(bool, Vec<PathBuf>), serde_json::Error> {
    let code_mode = value
        .get("code_mode")
        .map(|mode| serde_json::from_value(mode.clone()))
        .transpose()?
        .unwrap_or(false);
    let roots = value
        .get("workspace_roots")
        .map(|roots| serde_json::from_value(roots.clone()))
        .transpose()?
        .unwrap_or_default();
    Ok((code_mode, roots))
}

/// Whether the product's own resolver (`platform::paths::pinvou3_home`)
/// resolves the current environment to the default product home
/// (`<real home>/.pinvou3`): a non-UTF-8 `PINVOU3_HOME` is ignored by the
/// resolver itself (which then boots the default home), and UTF-8 values go
/// through the product's compatibility normalization, so this comparison is
/// exactly the boot decision. That decision is lexical, so alias spellings
/// that reach the default directory through `..`, symlinks, or a
/// case-insensitive volume are not detected here either — pass a genuinely
/// separate directory. Running live evaluations against the default
/// home would mutate the user's real install, so the entry refuses it up
/// front instead of relying on the caller.
fn resolves_to_default_product_home() -> bool {
    pinvou3_home() == user_home_dir().join(".pinvou3")
}

fn validate_isolated_product_home() -> Result<(), &'static str> {
    if std::env::var_os("PINVOU3_HOME").is_none_or(|value| value.is_empty()) {
        return Err("set an isolated PINVOU3_HOME before running live evaluations");
    }
    // Check the RESOLVED home, not just the raw env string: whitespace-only
    // values can normalize to empty and relative values stay relative, both
    // of which would bypass a raw non-empty check and land outside isolation.
    let resolved = pinvou3_home();
    if resolved.as_os_str().is_empty() || !resolved.is_absolute() {
        return Err("PINVOU3_HOME must resolve to an absolute isolated directory");
    }
    if resolves_to_default_product_home() {
        return Err(
            "PINVOU3_HOME points at the default product home; evaluations \
             must run against a truly isolated directory",
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    validate_isolated_product_home()?;
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: prompt_eval <request.json>; set an isolated PINVOU3_HOME")?;
    let value: serde_json::Value = serde_json::from_reader(std::fs::File::open(path)?)?;
    let (code_mode, roots) = evaluation_options(&value)?;
    let request: AgenticTaskRequest = serde_json::from_value(value)?;
    let report = run_windowless_host(move |mut pool, store| async move {
        let predicate: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(move |_| code_mode);
        pool.bridge.set_code_session_predicate(predicate.clone());
        store.set_code_session_predicate(predicate);
        pool.bridge
            .set_workspace_roots_resolver(Arc::new(move |_| roots.clone()));
        run_agentic_task(pool, store, request).await
    })?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        evaluation_options, resolves_to_default_product_home, validate_isolated_product_home,
    };
    use pinvou3_lib::platform::paths::user_home_dir;
    use serde_json::json;
    use std::ffi::{OsStr, OsString};
    use std::sync::{Mutex, PoisonError};

    // The default-home probe reads PINVOU3_HOME through the product resolver,
    // and env writes are process-global; the env-driving tests serialize on
    // this lock (same discipline as the contract suite's `env_lock`).
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Swaps `PINVOU3_HOME` for the lifetime of the guard and restores the
    /// previous value on drop, panic-safe.
    struct EnvGuard(Option<OsString>);

    impl EnvGuard {
        fn set(value: Option<&OsStr>) -> Self {
            let mut guard = Self(std::env::var_os("PINVOU3_HOME"));
            guard.replace(value);
            guard
        }

        fn replace(&mut self, value: Option<&OsStr>) {
            // SAFETY: the owning test holds ENV_LOCK, so env writes are
            // serialized in-process.
            match value {
                Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
                None => unsafe { std::env::remove_var("PINVOU3_HOME") },
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: ENV_LOCK is held by the owning test.
            match self.0.take() {
                Some(saved) => unsafe { std::env::set_var("PINVOU3_HOME", saved) },
                None => unsafe { std::env::remove_var("PINVOU3_HOME") },
            }
        }
    }

    #[test]
    fn options_keep_defaults_and_explicit_code_workspace() {
        let (code_mode, roots) = evaluation_options(&json!({})).unwrap();
        assert!(!code_mode);
        assert!(roots.is_empty());
        let (code_mode, roots) = evaluation_options(&json!({
            "code_mode": true, "workspace_roots": ["project"]
        }))
        .unwrap();
        assert!(code_mode);
        assert_eq!(roots, vec![std::path::PathBuf::from("project")]);
    }

    #[test]
    fn options_reject_malformed_mode_and_roots() {
        for value in [
            json!({"code_mode": "false"}),
            json!({"code_mode": null}),
            json!({"workspace_roots": "project"}),
            json!({"workspace_roots": [42]}),
        ] {
            assert!(evaluation_options(&value).is_err());
        }
    }

    /// The default home (explicit, trailing-slash spelling, or unset — the
    /// resolver's own fallback) must be detected; its subdirectories and any
    /// other path must not.
    #[test]
    fn default_home_is_detected_and_other_paths_pass() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut env = EnvGuard::set(None);
        assert!(
            resolves_to_default_product_home(),
            "an unset PINVOU3_HOME boots the default home (main refuses unset \
             up front with its own message)"
        );

        let default = user_home_dir().join(".pinvou3");
        env.replace(Some(default.as_os_str()));
        assert!(resolves_to_default_product_home());
        env.replace(Some(
            std::path::PathBuf::from(format!("{}/", default.display())).as_os_str(),
        ));
        assert!(resolves_to_default_product_home());
        env.replace(Some(default.join("eval").as_os_str()));
        assert!(
            !resolves_to_default_product_home(),
            "a subdirectory of the default home is a fresh tree and must pass"
        );
        env.replace(Some(OsStr::new("/tmp/prompt-eval-home")));
        assert!(!resolves_to_default_product_home());
    }

    #[test]
    fn whitespace_and_relative_home_values_are_rejected() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut env = EnvGuard::set(None);
        env.replace(Some(OsStr::new("   ")));
        assert!(
            validate_isolated_product_home().is_err(),
            "whitespace-only PINVOU3_HOME must not bypass isolation"
        );
        env.replace(Some(OsStr::new("relative/pinvou3-eval")));
        assert!(
            validate_isolated_product_home().is_err(),
            "relative PINVOU3_HOME must not bypass isolation"
        );
        env.replace(Some(std::env::temp_dir().as_os_str()));
        assert!(
            validate_isolated_product_home().is_ok(),
            "an absolute non-default home passes isolation"
        );
    }

    /// A non-UTF-8 `PINVOU3_HOME` cannot pass the product resolver's
    /// `env::var` read, which then boots the default home — the probe must
    /// classify that as the default home as well.
    #[test]
    #[cfg(unix)]
    fn non_utf8_home_boots_the_default_home_and_is_refused() {
        use std::os::unix::ffi::OsStrExt;

        let _lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut env = EnvGuard::set(None);
        env.replace(Some(OsStr::from_bytes(b"/tmp/prompt-eval-\xff")));
        assert!(resolves_to_default_product_home());
    }
}
