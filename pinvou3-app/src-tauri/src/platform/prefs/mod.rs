//! GUI 可调的用户偏好 + 开发者后门高级字段。
//!
//! 序列化到 `~/.pinvou3/settings.json`。前 3 个字段（theme / color_scheme / language）
//! 暴露在 Settings 面板里；`advanced` 是不进 UI 的开发者后门——可通过手改
//! `settings.json` 或对应的 `PINVOU3_*` 环境变量调整。

use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard};

use crate::core::mode_state::SerializableMode;
use crate::platform::credential_store::{
    CREDENTIAL_STORE_UNAVAILABLE_ERROR, CredentialEditAction, CredentialErrorKind,
    CredentialMigrationResult, CredentialReference, CredentialState, CredentialStore,
    SystemCredentialStore,
};

mod credential;
pub use credential::{
    CredentialRestore, CredentialRestoreFailure, PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE,
    PreviousCredential, capture_previous_credential, restore_credential_after_failed_commit,
};
mod search;
pub use search::{SearchCredential, SearchPrefs, SearchProvider};

/// The environment variable that overrides every saved model's API key:
/// while it is set to a non-empty value,
/// `refresh_credential_states_with_store` classifies all models as
/// [`CredentialState::EnvOverride`]. Defined once so the check and every
/// surface that names the variable (e.g. the CLI's
/// `models show --reveal-key` placeholder) cannot drift apart.
pub const MODEL_API_KEY_ENV_OVERRIDE: &str = "DEEPSEEK_API_KEY";

/// Stable, machine-readable classification of a REFUSED settings write.
///
/// The refusal sentences stay English prose — the CLI prints them verbatim
/// and the logs keep them — while the tri-lingual Settings UI must never
/// render that prose. This enum is the machine-readable twin: the GUI
/// command layer prefixes `[refusal:<code>]` to the command error string
/// (see `app::commands::settings`) and the frontend maps the code to
/// localized copy. The wire spellings are part of the contract — the
/// frontend dictionary keys on them exactly, so they must not be renamed
/// without updating `src/shared/i18n/{zh,en,ja}.js` in the same change.
///
/// Two standing contracts beyond renames: every wire spelling must stay
/// digit-free — the command layer's `redact_secret` blank-caps long
/// digit-bearing tokens, so a digit-bearing code would render as
/// `[refusal:[REDACTED]]` and the frontend parser would never match it
/// (the census in `pinvou3-app/tests/ui_language_coverage.test.mjs`
/// enforces this for future variants) — and new refusal surfaces should
/// extend this enum instead of minting new marker formats, so the
/// frontend keeps one parser and one dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRefusal {
    /// The existing settings file could not be read or parsed — including
    /// non-`NotFound` read I/O errors and decode/serialize failures — and
    /// the load's quarantine did NOT displace it (the file is valid JSON that
    /// this build cannot decode — a schema downgrade or unknown variant,
    /// `syntax_corrupt == false` — so quarantine is deliberately not
    /// attempted, or the settings lock was unavailable, the lock file could
    /// not be created, or the copy failed while the observed bytes stayed on
    /// disk), so the whole-document overwrite was refused. This is the refusal
    /// for THIS save. No permission change and no other write happens on this
    /// arm: the file is left byte-for-byte in place. When the quarantine DOES
    /// succeed, the file is moved aside by the verified copy + no-replace
    /// move-aside/inode-promotion primitive (`quarantine_secret_file`: the
    /// destination copy is created owner-only and the source is unlinked
    /// only after re-verifying it still holds the copied bytes) and THIS
    /// save gets [`SettingsRefusal::SettingsReadQuarantined`] instead — or
    /// [`SettingsRefusal::SettingsReadSourceReplaced`] when the live file
    /// was replaced inside the primitive's divergence window, or
    /// [`SettingsRefusal::SettingsReadSourceChanged`] when the live bytes
    /// diverged before any backup copy was created (round-44 review item 2).
    SettingsReadDegraded,
    /// The settings file could not be parsed and THIS load's quarantine
    /// already moved it aside, so the whole-document overwrite was refused.
    /// This is the refusal for the quarantine-performing save. Distinct from
    /// [`SettingsRefusal::SettingsReadDegraded`] because the remediation
    /// differs: the unparseable file is gone (preserved next to where it
    /// was), so "fix or remove settings.json" would be a lie — after the
    /// quarantine a later retry with `settings.json` absent is a clean
    /// first-run load, while a retry that attempts to edit a record still
    /// absent from the rebuilt defaults classifies as
    /// [`SettingsRefusal::RecordRemovedDuringEdit`] (the stock rebuilt
    /// `default` row is re-synthesized and editable).
    SettingsReadQuarantined,
    /// The settings file could not be parsed and THIS load's quarantine did
    /// NOT displace it because a concurrent writer had already replaced the
    /// live file with DIFFERENT bytes (an editor or sync client won the
    /// quarantine's divergence window). Distinct from
    /// [`SettingsRefusal::SettingsReadDegraded`] and
    /// [`SettingsRefusal::SettingsReadQuarantined`] because the remediation
    /// differs again (round-38 review P2): the live file may be VALID now,
    /// and the preserved quarantine copy holds only the older unparseable
    /// bytes — the generic degraded code's localized copy says "fix or
    /// remove settings.json", and following it here would discard the user's
    /// real settings — so the copy must send the user to reload and inspect
    /// the current file before deciding on any repair.
    SettingsReadSourceReplaced,
    /// The settings file could not be parsed when THIS load read it, but the
    /// live file's bytes diverged BEFORE any quarantine backup copy was
    /// created (round-44 review item 2: an editor or sync client finished
    /// writing valid settings between the read and the byte recheck — or
    /// between the recheck and the copy attempt — leaving the live file
    /// untouched with NO backup). Distinct from
    /// [`SettingsRefusal::SettingsReadSourceReplaced`] because NO backup
    /// exists on this path (so the copy must not promise one), and distinct
    /// from [`SettingsRefusal::SettingsReadDegraded`] because the live file
    /// may already be valid (so generic fix-or-remove advice would talk the
    /// user into deleting valid settings).
    SettingsReadSourceChanged,
    /// A record with the same canonical identity already exists.
    DuplicateModelIdentity,
    /// The previous credential could not be read from the credential store
    /// during capture (`store.get_authoritative`) before a non-empty-key write
    /// (`Replace`, or `KeepExisting` with a typed key on a fresh id — both write
    /// to the keyring, so both capture first, including fresh IDs `old: None`).
    /// A read failure refuses BEFORE any keyring write. `KeepExisting` on an
    /// existing record (`old.is_some()`) only copies the stored credential
    /// state and never captures or writes (a typed key is ignored).
    CredentialReadFailed,
    /// The OS keyring is unreachable, so the previous credential could not
    /// be verified, or the new secret could not be written, and the save
    /// was refused. The capture leg applies to any non-empty-key write:
    /// `Replace` (including fresh ids with an orphan prior) and
    /// `KeepExisting` with a typed key on a fresh id; it fires when
    /// `previous.is_some() || old.credential_ref.is_some()`. The write leg
    /// covers only `CredentialErrorKind::KeyringUnreachable` failures from
    /// `store.set` — file I/O, permission, format, or size failures classify
    /// as [`SettingsRefusal::CredentialWriteFailed`] instead.
    KeyringUnreachable,
    /// The credential store is unavailable, so the save was refused rather
    /// than sanitizing the only durable copy of a secret. Plaintext-key
    /// migration failures map by their `CredentialErrorKind` through the
    /// shared `From<CredentialErrorKind>` mapping: only kind
    /// `StoreUnavailable` (or no recorded kind) lands here, and an
    /// unsupported platform store maps to `StoreUnavailable` and therefore
    /// here too. Keyring outages map to
    /// [`SettingsRefusal::KeyringUnreachable`] and other write failures to
    /// [`SettingsRefusal::CredentialWriteFailed`].
    CredentialStoreUnavailable,
    /// Writing the credential to the store failed for a non-keyring-outage
    /// reason (file I/O such as ENOSPC/EACCES, insecure permissions,
    /// oversized/corrupt store file, or keyring size/format rejection).
    CredentialWriteFailed,
    /// Persisting `settings.json` failed (settings lock acquisition failure
    /// or `save_unlocked` disk write failure such as ENOSPC/EACCES).
    SettingsWriteFailed,
    /// Persisting `settings.json` failed in the interrupted-replacement
    /// layout: the live file is MISSING while the write's recovery
    /// candidates (the staged new content and/or a backup of the previous
    /// content, preserved next to where settings.json was) still exist and
    /// recovery is still required (`ReplaceState::RecoveryRequired`, see
    /// `platform::filesystem`). Distinct from
    /// [`SettingsRefusal::SettingsWriteFailed`] because the honest remediation
    /// differs: the saved configuration is NOT guaranteed unchanged here —
    /// "check permissions, then retry" would let a retry rebuild
    /// settings.json from defaults while the previous settings remain only
    /// in the preserved candidates. The copy must direct the user to restore
    /// the backup copy instead of retrying (round-1014 review P2). This code
    /// also wins over [`SettingsRefusal::CredentialRecoveryFailed`] on the
    /// save-failure arm: the credential mismatch warning must not mask the
    /// file-recovery guidance (round-1014 review P2, round two: the failed
    /// rollback additionally rides `TransactionError::secondary_refusal` as
    /// `CredentialRecoveryFailed`, so the command layer emits a second
    /// leading refusal tag and the UI renders both localized recovery steps;
    /// the credential clause also stays in the message for logs and the CLI).
    SettingsRecoveryRequired,
    /// The save was refused and restoring or deleting the previously stored
    /// credential (the commit-failure rollback) also failed. Settings and
    /// the credential store may be out of sync: the failed save's value may
    /// still be live in the store while the saved configuration was not
    /// updated. The refusal message carries the `; credential recovery
    /// failed: ...` clause with the underlying recovery error.
    CredentialRecoveryFailed,
    /// The record the editor had selected no longer exists.
    RecordRemovedDuringEdit,
    /// The converted stock record's normalized identity is already taken.
    ConvertedStockIdentityOccupied,
    /// The final normalized destination identity collides with another
    /// record.
    DestinationIdentityOccupied,
}

/// Shared credential-failure classification used by both non-migration
/// credential writes (`app::commands::settings`) and plaintext migration
/// failures (`migration_failure_refusal`): genuine keyring outages ->
/// [`SettingsRefusal::KeyringUnreachable`], store-unavailable/platform-
/// unsupported -> [`SettingsRefusal::CredentialStoreUnavailable`], other
/// file/format/size write failures -> [`SettingsRefusal::CredentialWriteFailed`].
impl From<CredentialErrorKind> for SettingsRefusal {
    fn from(kind: CredentialErrorKind) -> Self {
        match kind {
            CredentialErrorKind::KeyringUnreachable => Self::KeyringUnreachable,
            CredentialErrorKind::StoreUnavailable => Self::CredentialStoreUnavailable,
            CredentialErrorKind::Other => Self::CredentialWriteFailed,
        }
    }
}

/// Map a plaintext-migration failure kind to its refusal family through the
/// shared [`From<CredentialErrorKind>`] mapping; no recorded kind
/// conservatively falls back to `CredentialStoreUnavailable`.
fn migration_failure_refusal(kind: Option<CredentialErrorKind>) -> SettingsRefusal {
    kind.map(SettingsRefusal::from)
        .unwrap_or(SettingsRefusal::CredentialStoreUnavailable)
}

impl SettingsRefusal {
    /// The wire spelling carried by the `[refusal:<code>]` token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SettingsReadDegraded => "settings_read_degraded",
            Self::SettingsReadQuarantined => "settings_read_quarantined",
            Self::SettingsReadSourceReplaced => "settings_read_source_replaced",
            Self::SettingsReadSourceChanged => "settings_read_source_changed",
            Self::DuplicateModelIdentity => "duplicate_identity",
            Self::CredentialReadFailed => "credential_read_failed",
            Self::KeyringUnreachable => "keyring_unreachable",
            Self::CredentialStoreUnavailable => "credential_store_unavailable",
            Self::CredentialWriteFailed => "credential_write_failed",
            Self::SettingsWriteFailed => "settings_write_failed",
            Self::SettingsRecoveryRequired => "settings_recovery_required",
            Self::CredentialRecoveryFailed => "credential_recovery_failed",
            Self::RecordRemovedDuringEdit => "record_removed_during_edit",
            Self::ConvertedStockIdentityOccupied => "converted_stock_identity_occupied",
            Self::DestinationIdentityOccupied => "destination_identity_occupied",
        }
    }
}

/// A failed settings transaction: `message` is byte-identical to the string
/// the unclassified entry points return (CLI and logs keep printing it),
/// `refusal` names the wrapper's own classification when present: the read-gate
/// codes (`SettingsReadDegraded` / `SettingsReadQuarantined` /
/// `SettingsReadSourceReplaced` / `SettingsReadSourceChanged`), plaintext
/// migration failure codes (by `CredentialErrorKind` through
/// `From<CredentialErrorKind>`: keyring-unreachable, store-unavailable, or
/// write-failed), settings lock acquisition failure, `save_unlocked` commit
/// failures (`SettingsWriteFailed`, or `SettingsRecoveryRequired` when the
/// interrupted-replacement layout left the live file missing — that code
/// also wins over the rollback failure on this arm, see the save-failure
/// classification below), and failed credential rollback on either
/// the mutate-error or `save_unlocked`-failure path
/// (`CredentialRecoveryFailed`, which overrides the generic
/// `SettingsWriteFailed` and carries the `; credential recovery failed: ...`
/// clause). Closure-level classifications never appear here; the GUI command
/// layer classifies its closure arms through its own side-channel.
///
/// `secondary_refusal` (round-1014 review P2, round two) carries a SECOND
/// independent refusal condition on the same failed transaction: the
/// interrupted-replacement arm can co-occur with a failed credential
/// rollback, and restoring the old file still leaves the independent store
/// at the rejected new value. `refusal` keeps the FIRST (file-recovery)
/// classification — first-token-wins on the wire — while the failed rollback
/// rides here as `CredentialRecoveryFailed`; the GUI command layer emits both
/// leading `[refusal:...]` tags so the UI can render both localized recovery
/// steps. `None` on every other arm.
#[derive(Debug, Clone)]
pub struct TransactionError {
    pub message: String,
    pub refusal: Option<SettingsRefusal>,
    pub secondary_refusal: Option<SettingsRefusal>,
}

/// 密封的凭据状态机字段访问:`SavedModel` 与 `SearchCredential` 的凭据字段
/// 同构(`api_key` / `credential_ref` / `credential_state` / `has_secret` /
/// `credential_action`),字段访问由各结构体提供,状态迁移逻辑见
/// [`CredentialStateOps`]——只保留一份实现。私有 `Sealed` 限定实现者,
/// prefs 模块树之外无法进入该状态机。
pub trait CredentialStateAccess: sealed::Sealed {
    fn api_key_mut(&mut self) -> &mut String;
    fn credential_ref_mut(&mut self) -> &mut Option<CredentialReference>;
    fn credential_state_mut(&mut self) -> &mut CredentialState;
    fn has_secret_mut(&mut self) -> &mut bool;
    fn credential_action_mut(&mut self) -> &mut Option<CredentialEditAction>;
}

/// 凭据状态迁移操作,对所有 [`CredentialStateAccess`] 实现统一提供
/// (原 `SavedModel` / `SearchCredential` 各一份的同构方法收编于此)。
pub trait CredentialStateOps: CredentialStateAccess {
    fn clear_plaintext_key(&mut self) {
        self.api_key_mut().clear();
        *self.credential_action_mut() = None;
    }

    fn mark_configured(&mut self, reference: CredentialReference) {
        *self.credential_ref_mut() = Some(reference);
        *self.credential_state_mut() = CredentialState::Configured;
        *self.has_secret_mut() = true;
        self.clear_plaintext_key();
    }

    fn mark_missing(&mut self) {
        *self.credential_ref_mut() = None;
        *self.credential_state_mut() = CredentialState::Missing;
        *self.has_secret_mut() = false;
        self.clear_plaintext_key();
    }

    fn mark_unavailable(&mut self) {
        *self.credential_state_mut() = CredentialState::Unavailable;
        *self.has_secret_mut() = self.credential_ref_mut().is_some();
        self.clear_plaintext_key();
    }
}

impl<T: CredentialStateAccess> CredentialStateOps for T {}

mod sealed {
    /// 实现者限定:仅 prefs 模块树内的凭据载体(`SavedModel` / `SearchCredential`)。
    pub trait Sealed {}
}

/// `settings.json` 的进程内统一读写锁。
///
/// Tauri 命令会在不同异步任务中并发执行；如果各自执行 `load -> 修改 -> save`，
/// 后完成的旧快照会覆盖先完成的新值。所有偏好读写和字段级事务都必须经过此锁。
static USER_PREFS_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
static FAIL_SETTINGS_SAVES_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test valve for the interrupted-replacement layout: `save_unlocked`
/// fails with the exact `io::Error` shape `atomic_write` produces when the
/// Windows replacement ends in `ReplaceState::RecoveryRequired` (live file
/// missing, recovery candidates preserved). Platform-independent, so the
/// `settings_recovery_required` classification is testable on every OS.
#[cfg(test)]
static FAIL_SETTINGS_SAVES_RECOVERY_REQUIRED_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) struct SettingsSaveFailureGuard;

#[cfg(test)]
impl Drop for SettingsSaveFailureGuard {
    fn drop(&mut self) {
        FAIL_SETTINGS_SAVES_FOR_TEST.store(false, std::sync::atomic::Ordering::SeqCst);
        FAIL_SETTINGS_SAVES_RECOVERY_REQUIRED_FOR_TEST
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) fn fail_settings_saves_for_test() -> SettingsSaveFailureGuard {
    FAIL_SETTINGS_SAVES_FOR_TEST.store(true, std::sync::atomic::Ordering::SeqCst);
    SettingsSaveFailureGuard
}

/// Arms the recovery-shaped save failure (see
/// [`FAIL_SETTINGS_SAVES_RECOVERY_REQUIRED_FOR_TEST`]); takes precedence
/// over [`fail_settings_saves_for_test`] while armed. The same guard type
/// clears both valves, so either arming helper restores cleanliness.
#[cfg(test)]
pub(crate) fn fail_settings_saves_recovery_required_for_test() -> SettingsSaveFailureGuard {
    FAIL_SETTINGS_SAVES_RECOVERY_REQUIRED_FOR_TEST.store(true, std::sync::atomic::Ordering::SeqCst);
    SettingsSaveFailureGuard
}

fn lock_user_prefs() -> MutexGuard<'static, ()> {
    USER_PREFS_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `settings.json` 读-改-写事务的跨进程写者锁（见
/// [`UserPrefs::update_transaction`]）。
///
/// 锁文件是 settings.json 的兄弟文件：每个 PINVOU3_HOME 一把，GUI 与 CLI
/// 天然竞争同一把。只用 OS 锁裁决，锁文件本身永不删除——崩溃进程残留的
/// 空文件不会阻塞下一个写者。用阻塞 `lock()`
/// （Unix flock / Windows LockFileEx，与 organize/install 锁同一类原语）
/// 而不是 try+busy：设置写入是真正的事务、不能静默跳过，偶发排队比把
/// 并发写报成失败更可用。无需显式 `unlock()`：OS 咨询锁绑定在文件描述符
/// 上，句柄 drop（关闭）时由内核释放。
fn lock_settings_file() -> std::io::Result<std::fs::File> {
    let file = open_settings_lock_file()?;
    file.lock()?;
    Ok(file)
}

/// The `settings.json.lock` sibling file, opened read+write, created but
/// never truncated (the lock file itself is never deleted — see
/// `lock_settings_file`). Shared by both lock acquirers below.
///
/// 0600 posture (mirrors the CLI's `open_family_lock_file`): the lock file
/// is never deleted, so a file created at the umask default (0644) stays
/// world-readable forever, and flock needs only READ permission — on a
/// shared/group home any low-privilege account could then hold the settings
/// write lock and wedge every GUI/CLI settings writer behind it. A FRESH
/// create is therefore private from the first instant (`.mode(0o600)`; the
/// umask can only strip bits owner-only mode does not have), and every open
/// best-effort re-tightens to 0600 so a pre-existing 0644 file from an
/// older build heals the next time a lock is taken.
fn open_settings_lock_file() -> std::io::Result<std::fs::File> {
    let path = super::paths::settings_path().with_file_name("settings.json.lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let opened = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
    };
    #[cfg(not(unix))]
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path);
    let file = opened?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Best-effort: the open above already created a fresh file private
        // and the lock stays usable either way (flock needs no write
        // permission), so a failing tighten is not worth failing settings
        // I/O over.
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

/// [`load()`](UserPrefs::load) 的时间上限版设置文件锁：规范化持久化是一个
/// 幂等的优化写（下次 load 会重跑迁移），所以锁被占住时跳过持久化，而不是
/// 像 [`update_transaction`](UserPrefs::update_transaction) 那样无限阻塞——
/// 持锁方是毫秒级临界区，正常竞争在数十毫秒内拿到；超时说明对端被挂起
/// （SIGSTOP/ wedged），此时静默跳过比整文档旧快照写回更安全。
const NORMALIZATION_PERSIST_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn try_lock_settings_file_bounded() -> std::io::Result<Option<std::fs::File>> {
    let file = open_settings_lock_file()?;
    let deadline = std::time::Instant::now() + NORMALIZATION_PERSIST_LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Round-43 review: whether settings.json on disk still holds the bytes the
/// current load started from. The normalization persist is only safe when a
/// concurrent `update_transaction` did not commit entirely inside this
/// load's read→lock window — a whole-document stale-snapshot write would
/// revert that commit. An unreadable/absent file counts as changed (skip)
/// unless the load itself saw no file either: writing defaults-shaped
/// normalized content into a home whose settings.json vanished since load
/// loses nothing.
fn disk_still_holds_the_loaded_snapshot(
    path: &std::path::Path,
    raw_at_load: &Option<String>,
) -> bool {
    let disk_now = std::fs::read_to_string(path).ok();
    match (raw_at_load, disk_now) {
        (Some(loaded), Some(disk)) => loaded == &disk,
        (None, None) => true,
        _ => false,
    }
}

/// Byte-level twin of [`disk_still_holds_the_loaded_snapshot`] for the
/// quarantine path: a corrupt settings.json may be invalid UTF-8, so the
/// re-verification must compare raw bytes rather than decoded text.
fn disk_still_holds_the_loaded_bytes(path: &std::path::Path, loaded: &[u8]) -> bool {
    std::fs::read(path).ok().as_deref() == Some(loaded)
}

/// Boot-bootstrap write (the GUI's `!exists → save()` default snapshot).
/// The exists-check and the write are one step under the same cross-process
/// flock as `update_transaction` (round-41 review): a CLI settings write
/// landing between the check and the save used to be overwritten by the
/// defaults snapshot — the exact whole-file last-writer-wins shape the
/// flock closed for transactions. Failure keeps the old silent-degrade
/// contract (boot must not fail over boot defaults). Round-42 review: the
/// acquire is the BOUNDED try-lock like every other boot-adjacent consumer
/// — the plain blocking lock let a wedged CLI holder (a SIGSTOP'd writer,
/// a keychain prompt under `update_transaction`) stall the GUI's window
/// indefinitely, where the defaults write is idempotent and simply retries
/// next boot.
pub(crate) fn save_boot_defaults_if_absent(prefs: &UserPrefs) {
    let Ok(Some(_file_lock)) = try_lock_settings_file_bounded() else {
        return;
    };
    if super::paths::settings_path().exists() {
        return;
    }
    let _ = prefs.save_unlocked();
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
pub enum Theme {
    #[default]
    Genesis,
    LiquidLight,
    LiquidDark,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ColorScheme {
    Light,
    Dark,
    #[default]
    System,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum Language {
    #[serde(rename = "zh-Hans")]
    #[default]
    ZhHans,
    #[serde(rename = "en")]
    En,
    /// 日语。底座 prompts.rs 的 translation_target_language_for_tag 已认识 "ja"，
    /// LLM 回复语言链路零改动。
    #[serde(rename = "ja")]
    Ja,
}
impl Language {
    fn from_system_locale(locale: Option<&str>) -> Self {
        let Some(locale) = locale.map(str::trim).filter(|locale| !locale.is_empty()) else {
            return Language::En;
        };
        let primary = locale
            .split(['-', '_', '.', '@', ':'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match primary.as_str() {
            "zh" => Language::ZhHans,
            "ja" => Language::Ja,
            "en" => Language::En,
            // 品悟当前只提供中、英、日；其它系统语言使用英文，而不是误显示中文。
            _ => Language::En,
        }
    }

    pub fn locale_tag(self) -> &'static str {
        match self {
            Language::ZhHans => "zh-Hans",
            Language::En => "en",
            Language::Ja => "ja",
        }
    }

    pub fn supports_memory(self) -> bool {
        matches!(self, Language::ZhHans)
    }

    /// present_artifact 的 `title` 该用什么语言(instructions.md 的 {{PINVOU3_TITLE_LANG}})。
    /// 原文写死"中文 title",英文 UI 下模型走到调 present_artifact 就生成中文标题、并把后续
    /// 描述/总结也带回中文(tool-call 现场的具体指令压过通用语言规则)→ 改成跟 locale。
    pub fn title_language_name(self) -> &'static str {
        match self {
            Language::ZhHans => "简体中文",
            Language::En => "English",
            Language::Ja => "日本語",
        }
    }

    /// macOS Speech 框架（`SFSpeechRecognizer`）识别用的 locale 标识（BCP 47）。
    ///
    /// **UI 语言 = 语音识别语言**：保持一致,避免「中文 UI 但用系统默认 locale
    /// （可能是 en-US）识别」→ 中文语音被当英文解析、产出无意义英文字母的错配。
    /// 选 `zh-CN` 而非 `zh-Hans-CN`：Speech 框架对 `zh-CN` 的识别模型质量与
    /// on-device 支持最好。映射可单测,无设备依赖。
    pub fn speech_recognition_locale(self) -> &'static str {
        match self {
            Language::ZhHans => "zh-CN",
            Language::En => "en-US",
            Language::Ja => "ja-JP",
        }
    }

    /// pinvou3 补丁:底座 `locale_reinforcement_preamble` 对 `en` 返回 `None`
    /// (英文是模型默认语言,底座认为无需强化)。但 pinvou3 的 system prompt 主体
    /// (instructions.md)整份是中文,会把模型的回复语言拽回中文 —— 故英文 UI 下
    /// 仍中文回复。zh-Hans / ja 已由底座 bookend(见 `bridge::bundle` 的
    /// `set_locale_preamble_*_override`)覆盖,这里只补底座留空的 locale,返回
    /// `None` 的不再重复注入。文案采 mirror 语义,与 zh-Hans preamble 对称。
    pub fn extra_language_directive(self) -> Option<&'static str> {
        match self {
            Language::En => Some(
                "## Language\n\n\
                 Respond in English by default, and mirror the language of the \
                 user's latest message. Keep code, file paths, tool names, \
                 environment variables, command-line flags, and URLs \
                 verbatim — only natural-language prose follows the language \
                 rule.",
            ),
            // 底座已注入对应 bookend,避免重复。
            Language::ZhHans | Language::Ja => None,
        }
    }
}

pub(crate) mod model;
pub use model::{
    MODEL_PROVIDER_KIND_CODING_PLAN, MODEL_PROVIDER_KIND_CUSTOM, MODEL_PROVIDER_KIND_OFFICIAL_API,
    ModelPreset,
};
// pub(crate) 再导出（bridge 消费）：谓词本体 pub(crate)，挂进上面的 pub use
// 会 E0364；此行同时把名字导入本模块作用域（effective_route 消费）。
use model::{
    IdentityKey, canonical_route_key, identify_coding_plan_endpoint, migrated_minimax_base_url,
    same_identity_slot, strip_chat_completions_suffix, vendor_first_route_key,
};
pub(crate) use model::{
    is_official_deepseek_base_url, is_official_openai_base_url, openai_responses_wire_model,
};

/// 用户对某条 [`SavedModel`] 图片输入能力的显式覆盖(模型设置页「图片输入能力」,
/// 设计 §6.3/§7.3)。`Pinvou` = 走能力解析链(内置已验证表→Unknown);
/// `Enabled`/`Disabled` 直接钉死,供本地自定义模型人工确认用。
///
/// 反序列化手写兜底:未知档位值落 `Pinvou` 而非报错。没有这一层,单个未知值
/// (未来版本新增枚举后降级运行/手工编辑)会让整份 `UserPrefs` 反序列化失败,
/// `load` 整体回退默认值,此后任意一次设置写入都会把用户的全部模型条目与
/// 凭据引用不可逆覆盖。落 `Pinvou` 后写回即规范化为 `"pinvou"`。不能改用
/// `#[serde(other)]`:它要求挂在最后一个变体上,而"未知=Disabled"语义危险,
/// 新增兜底变体又会破坏穷举 match 且无法序列化。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageCapabilityOverride {
    /// pinvou 决策(默认):按内置已验证能力表判断,不探测(原「自动判断」语义)。
    /// 旧 settings.json 无该字段、或残留已下线的 `"auto"`(保存时检测)档,
    /// 反序列化即落这里,无感迁移。
    #[default]
    Pinvou,
    /// 用户确认该模型支持图片输入(「能」)。
    Enabled,
    /// 用户确认该模型不支持图片输入(「不能」)。
    Disabled,
}

impl<'de> Deserialize<'de> for ImageCapabilityOverride {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = ImageCapabilityOverride;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("image capability override (pinvou/enabled/disabled)")
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value {
                    // "auto" 是已下线的「保存时检测」档,残留值按 pinvou 决策迁移。
                    "pinvou" | "auto" => Ok(ImageCapabilityOverride::Pinvou),
                    "enabled" => Ok(ImageCapabilityOverride::Enabled),
                    "disabled" => Ok(ImageCapabilityOverride::Disabled),
                    // 未知值兜底:见枚举头注释。走 Pinvou 而非 Disabled——
                    // "判不出"绝不能冒充"确认不支持"。
                    _ => Ok(ImageCapabilityOverride::Pinvou),
                }
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

/// `auth_mode` 手改容错:非字符串 JSON 值(数字/布尔/数组/对象/null)一律按
/// 未声明(None)处理,而不是让整份 settings.json 解析失败——解析失败会退化到
/// 默认快照,下一次 `update_transaction` 落盘时会把默认快照+本次改动写回磁盘,
/// 抹掉全部已存模型/偏好。字符串值(含空串、大小写、空白)仍交给
/// `normalize_provider_metadata` 归一;缺字段走 `#[serde(default)]`。
fn deserialize_auth_mode_lenient<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => Some(text),
        _ => None,
    })
}

/// 一条用户保存的模型配置:GUI「模型列表」的一项,也是热切换的最小单位。
/// `id` 稳定(前端生成),被 `active_model_id` / session `model_id` 引用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedModel {
    pub id: String,
    /// 用户起的显示名("本地 Qwen"/"DeepSeek 线上")。
    pub name: String,
    /// Optional user-facing label for cloud model selectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// 决定 provider 路由 + 模板,复用现有预设枚举。
    pub preset: ModelPreset,
    /// 该具体部署允许的 context window；与发给服务端的 `model` wire name 解耦。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    /// Pinvou 对该 route 声明的单轮 output 上限；最终仍受进程级请求上限约束。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// 用户选择的思考深度档位（透传底座 reasoning_effort：off/low/medium/high/max）。
    /// None = not explicitly set; the provider default applies (the local
    /// default is the lowest thinking tier: vllm→low, probed ollama→high —
    /// real-machine testing shows local models cannot reliably turn thinking
    /// off; everything else→high).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub model: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_mode: Option<String>,
    /// 用户对端点鉴权的显式声明（设置页「此端点无需鉴权」开关）：`Some("none")`
    /// = 该端点不需要任何上游鉴权（自建网关/免鉴权服务）。落盘前经
    /// `normalize_provider_metadata` 归一：仅保留底座
    /// `auth_mode_disables_api_key` 认可的 no-auth 同义词并统一为 `"none"`，
    /// 其余值（含空串）清空。None = 默认按 provider/端点规则决定是否要 Key。
    /// 非字符串 JSON 值按未声明处理（见 `deserialize_auth_mode_lenient`），
    /// 不让整份文档解析失败。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_auth_mode_lenient"
    )]
    pub auth_mode: Option<String>,
    /// 图片输入能力覆盖(设计 §6.3):Pinvou 走能力解析链;Enabled/Disabled 强制。
    #[serde(default)]
    pub image_capability_override: ImageCapabilityOverride,
    /// 视觉兜底模型引用(设计 §9.3):指向另一条 SavedModel 的 `id`,复用其
    /// endpoint 与 `credential_ref`,不保存第二份明文密钥。None = 未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_model_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<CredentialReference>,
    #[serde(default)]
    pub credential_state: CredentialState,
    #[serde(default)]
    pub has_secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_action: Option<CredentialEditAction>,
    /// 首运行合成来源（round-36 review zhuowp P2-1）：`migrate_models` 在
    /// 全新安装合成的 stock 行置 true。持久化文件里的行没有该标记——
    /// 无凭据签名（id "default" + Missing）不构成合成证据：用户在 stock
    /// 行上编辑过的名称/限额是权威数据，add 命中它按占用冲突处理而非
    /// 替换。serde 默认 false 且 false 不落盘，存量文件零扰动。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_run_synthesized: bool,
}

/// Frozen snapshot of the pre-#622 route predicates for the one-time
/// machine-written-thinking-off migration. These only have to classify
/// records written by pre-#622 builds, so they deliberately mirror
/// `bridge::base_url_uses_local_or_private` /
/// `bridge::is_official_deepseek_base_url` as of #622 and are allowed to
/// drift afterwards: this is a historical classifier, not live routing. The
/// contract test `prefs_legacy_local_route_snapshot_matches_bridge_predicate`
/// (bridge tests) pins today's equality so a future change to the bridge
/// functions forces a conscious snapshot decision.
pub(crate) fn legacy_official_deepseek_base_url(base_url: &str) -> bool {
    let normalized = base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/beta")
        .trim_end_matches("/v1")
        .to_ascii_lowercase();
    normalized == "https://api.deepseek.com"
}

/// K3.1 family spellings on the official Kimi routes (moonshot platform
/// `https://api.moonshot.ai|cn/v1` and Kimi Code
/// `https://api.kimi.com/coding/v1`), case-insensitive on the model string
/// and bracket-tolerant on the documented `[1m]` 1M declaration suffix
/// (2026-11-04 review round 4). The contract attaches when the record
/// carries a kimi/moonshot vendor
/// stamp (the catalog rows stamp "kimi"; test/loopback fixtures ride the
/// same stamp) OR the base URL resolves to the vendor's own official route
/// (legacy migrated records may carry an empty vendor or the `moonshot`
/// alias on those endpoints — 2026-11-04 review round 3). Records with no
/// stamp on a non-official base are custom relay endpoints and keep their
/// existing contract (effort passthrough). Also consumed by the bridge's
/// effort resolution (the send-path default arm must resolve K3.1 to None —
/// see `request_reasoning_effort_for_provider`) and mirrored by the
/// frontend `isMoonshotK31ModelName` + `moonshotK31ContractAttaches`.
pub(crate) fn is_moonshot_k31_route(vendor: &Option<String>, base_url: &str, model: &str) -> bool {
    let vendor_stamped = vendor.as_deref().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "kimi" | "moonshot"
        )
    });
    if !vendor_stamped && !is_official_kimi_route_base_url(base_url) {
        return false;
    }
    // The `[1m]` declaration forms (k3.1-pro[1m] is the documented Kimi Code
    // Claude Code declaration and the ACP catalog's Kimi Code models1m
    // suggestion; kimi-k3.1-pro[1m] is its prefixed-platform composite — no
    // platform page declares that spelling, re-verified 2026-11-05) are the
    // same K3.1 models — strip the suffix before the exact match so the
    // contract covers them too (2026-11-04 review round 4: the bare-only
    // match let a stored "off" on a bracket spelling wire the
    // vendor-rejected disable shape). Only the 1M declaration suffix is
    // tolerated; anything else
    // (versions, quantization tags) stays outside the exact-match contract.
    // Bracket forms of NON-K3.1 ids (k3[1m] / kimi-k3[1m]) strip to non-K3.1
    // spellings and keep their own contracts, as before.
    let normalized = model.trim().to_ascii_lowercase();
    let bare = normalized
        .strip_suffix("[1m]")
        .unwrap_or(normalized.as_str());
    matches!(
        bare,
        "kimi-k3.1-pro" | "kimi-k3.1-pro-highspeed" | "k3.1-pro" | "k3.1-pro-highspeed"
    )
}

/// The vendor's own K3-family endpoints — the foundation's exact-route
/// gates for the Moonshot/Kimi family, arm for arm:
/// `is_exact_moonshot_platform_route` (the two platform hosts at
/// path-bearing `/v1` PLUS the bare-host arms) and
/// `is_exact_kimi_code_route` (Kimi Code `api.kimi.com/coding/v1`,
/// including the official overseas alias `api.kimi.ai/coding/v1`). Scheme
/// and authority compare ASCII case-insensitively, the PATH compares
/// case-sensitively — a differently-cased path is a neighboring route, not
/// the official endpoint — and ALL trailing slashes are insignificant (the
/// transport trims them all before dialing). The bare official moonshot
/// hosts (`https://api.moonshot.ai` / `https://api.moonshot.cn`, no path)
/// are first-party like the foundation's `is_bare_https_authority` arms:
/// the client normalizes a version-less base URL by appending `/v1`, so a
/// bare-host record — however many trailing slashes — dials the same
/// documented endpoint as its `/v1` spelling and must not escape the K3.1
/// contract (a stored `reasoning_effort = "off"` on it used to reach the
/// wire as the vendor-rejected disable shape). Explicit ports, other
/// paths, HTTP downgrades, and the bare Kimi Code hosts (the foundation
/// grants no bare arms there) stay fail-closed.
///
/// Frontend relation: since round-10 (982 P2-5) the tier gate
/// `isOfficialKimiRouteBaseUrl` — the attachment arm
/// `moonshotK31ContractAttaches` consumes — mirrors ALL of this gate's
/// arms, bare hosts included, through its own `is_bare_https_authority`
/// twin: a bare-host K3.1 record attaches the contract in the UI exactly
/// where the backend drops the stored `off` (before, the JS twins matched
/// the path-bearing spellings only — a subset that left a bare-host record
/// with a visible effort control whose stored value the backend would
/// silently drop). `isExactMoonshotPlatformBaseUrl` — the per-host/model
/// K3 tiered ladder's twin — mirrors the foundation's platform route the
/// same way (the K3 shaper consumes `is_exact_moonshot_platform_route`,
/// bare arms included); `isExactKimiCodeBaseUrl` has no bare arms because
/// the foundation grants none there. The mechanical arm pin in
/// model_catalog_grouping.test.js compares the full URL set, bare arms
/// included. Round-11 finding 10: the
/// former whole-URL ASCII lowercase claimed to mirror the frontend while
/// the frontend and the foundation both keep path case — `/CODING/V1`
/// attached the K3 contract here and nowhere else.
fn is_official_kimi_route_base_url(base_url: &str) -> bool {
    is_exact_https_route_base_url(base_url, "api.moonshot.ai", "v1")
        || is_exact_https_route_base_url(base_url, "api.moonshot.cn", "v1")
        || is_bare_https_authority_base_url(base_url, "api.moonshot.ai")
        || is_bare_https_authority_base_url(base_url, "api.moonshot.cn")
        || is_exact_https_route_base_url(base_url, "api.kimi.com", "coding/v1")
        || is_exact_https_route_base_url(base_url, "api.kimi.ai", "coding/v1")
}

/// The foundation `is_exact_https_route` comparison (CodeWhale
/// crates/config/src/provider.rs), dependency-free like the review module's
/// twin: scheme + authority ASCII case-insensitive, path case-sensitive,
/// all trailing slashes insignificant.
pub(crate) fn is_exact_https_route_base_url(
    base_url: &str,
    expected_authority: &str,
    expected_path: &str,
) -> bool {
    let trimmed = base_url.trim().trim_end_matches('/');
    let Some((scheme, authority_and_path)) = trimmed.split_once("://") else {
        return false;
    };
    let Some((authority, path)) = authority_and_path.split_once('/') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("https")
        && authority.eq_ignore_ascii_case(expected_authority)
        && path == expected_path
}

/// The foundation `is_bare_https_authority` comparison (CodeWhale
/// crates/config/src/provider.rs), dependency-free like the exact-route
/// twin above: leading/trailing whitespace trimmed, ALL trailing slashes
/// trimmed, then scheme + authority compared whole with ASCII case folded
/// — no path and no port strip, so an explicit `:443` spelling or any
/// path-bearing neighbor stays fail-closed.
pub(crate) fn is_bare_https_authority_base_url(base_url: &str, expected_authority: &str) -> bool {
    let normalized = base_url.trim().trim_end_matches('/');
    let Some((scheme, authority)) = normalized.split_once("://") else {
        return false;
    };
    scheme.eq_ignore_ascii_case("https") && authority.eq_ignore_ascii_case(expected_authority)
}

pub(crate) fn legacy_local_route_base_url(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            let host = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.');
            if host.eq_ignore_ascii_case("localhost") {
                return true;
            }
            if host.eq_ignore_ascii_case("host.docker.internal")
                || host.eq_ignore_ascii_case("host.lima.internal")
                || host.eq_ignore_ascii_case("host.orbstack.internal")
                || host.ends_with(".docker.internal")
            {
                return true;
            }
            let Ok(address) = host.parse::<std::net::IpAddr>() else {
                return false;
            };
            if address.is_loopback() {
                return true;
            }
            match address {
                std::net::IpAddr::V4(v4) => v4.is_private(),
                std::net::IpAddr::V6(_) => false,
            }
        })
}

impl SavedModel {
    /// 生效路由=身份的协议维（review P2 r10）：endpoint_mode 显式时取之
    /// （trim+小写）；否则按 preset 推导——`openai_responses` 跑 Responses
    /// 线（openai_responses_wire_model），Anthropic preset 跑 Messages 原生
    /// 线（bridge 派发到内建 anthropic provider），其余 preset（含 custom
    /// `openai_compatible`）跑 Chat Completions 线。目录里自定义选择的
    /// endpoint_mode 都为空，线由 preset 决定——不按 preset 推导的话，
    /// 同一网关 URL+模型的 Chat 与 Responses 两条合法配置会被身份折叠成
    /// 一条，Messages 与 Chat 同理（review P2：两种协议对同一
    /// (model, base_url) 是两条合法配置，身份必须区分实际生效协议）。
    ///
    /// Round-16（zhuowp P2）：OpenAI 官方目录条目不是 Chat 配置。引擎对
    /// `preset = Openai`（或 vendor 记 openai 的记录）× Responses 线模型 ×
    /// 官方主机实际改派 Responses 线（bridge `uses_responses_wire` 的
    /// is_openai_route 三事实折叠），身份必须同折——否则官方
    /// `gpt-6.1-sol` 条目与经自定义 Responses 表单落库的同目的地记录各存
    /// 一行。非 GPT id、非官方主机保持 Chat 线；显式 endpoint_mode 仍优先
    /// 于推导臂。已识别的显式声明经 canonical_route_key 映射到实际 provider
    /// 线；未知声明为兼容旧配置继续走下方推导臂，不会把 Responses 配置
    /// 静默降为 Chat。两谓词迁自 bridge.rs（单一定义，见 model.rs）。
    /// 与前端 effectiveRouteKey / savedModelEffectiveRoute 同一契约。
    pub fn effective_route(&self) -> String {
        // 官方 DeepSeek 端点的 provider 优先级（zhuowp 03:29Z P2 +
        // JensenChen28 03:47Z P2 独立印证）：`bridge::provider` 的第一臂在
        // 读任何 vendor 元数据之前直接命中官方 DeepSeek base（provider 恒
        // 为 deepseek），Responses 重映射在该端点同样被压制——带
        // `vendor = claude` 的 openai_compatible 记录与 Deepseek preset
        // 记录实际都跑 DeepSeek Chat 线。身份必须同折到 Chat 空键，否则
        // 同一运行时路由以两条可选项入库（目录重复行）。该臂先于显式
        // endpoint_mode：dispatch 在此端点不读 mode，线是 deepseek 引擎的
        // Chat 线。
        if is_official_deepseek_base_url(&self.base_url) {
            return String::new();
        }
        if let Some(mode) = self.endpoint_mode.as_deref() {
            let mode = mode.trim();
            if !mode.is_empty() {
                // Round-16b follow-up (Jensen+zhuowp P2): the explicit mode
                // keeps its WIRE authority but not a private identity
                // spelling — the Chat family's explicit spellings fold to
                // the key of the wire the record actually selects, resolved
                // VENDOR-BEFORE-PRESET exactly like the dispatch
                // (Jensen 15:16Z P2): only the `anthropic`|`claude` vendor
                // arm and the vendor-less Anthropic preset arm are Messages
                // routes; every other mapped vendor (including `openai` on
                // an Anthropic-preset record) rides Chat. Without the vendor
                // precedence the fold false-merges both directions.
                if let Some(route) =
                    canonical_route_key(&mode.to_lowercase(), self.preset, self.vendor.as_deref())
                {
                    return route;
                }
            }
        }
        // 隐式臂镜像 engine_route_provider 的真实合成（round-19
        // JensenChen28 两条 P2）：uses_responses_wire 先于 provider——
        // ① OpenaiResponses preset 的 Responses 门先于一切 vendor 解析
        // （bridge.rs:1433，vendor=claude 也改派 Responses 线）；
        // ② 官方目录改派的 openai 参与者是字面量 openai 戳或 Openai
        // preset（qwen/gemini 等别名映射不是该门的参与者，bridge.rs:1436
        // -1439）；随后才是 provider 的 vendor-first 折叠——识别 vendor
        // 先于 preset（显式 `chat` 臂与省略 mode 的同记录收敛为同一身份，
        // 识别集外的戳保持 preset 回退）。
        if self.preset == ModelPreset::OpenaiResponses {
            return "openai_responses".to_string();
        }
        let is_openai_route = self.preset == ModelPreset::Openai
            || self
                .vendor
                .as_deref()
                .is_some_and(|vendor| vendor.trim().eq_ignore_ascii_case("openai"));
        if is_openai_route
            && openai_responses_wire_model(&self.model)
            && is_official_openai_base_url(&self.base_url)
        {
            return "openai_responses".to_string();
        }
        // The vendor-before-preset tail is the SAME ladder the explicit
        // mode arm applies through `canonical_route_key` - one definition
        // (model.rs `vendor_first_route_key`) so the two arms cannot drift.
        vendor_first_route_key(self.preset, self.vendor.as_deref())
    }

    /// Operator-owned endpoint: locally self-hosted (LocalVllm) or a
    /// user-entered OpenAI-compatible / custom endpoint. The output ceiling
    /// of these endpoints is the deployer's own responsibility; the host
    /// declares the route output fact by window tier on their behalf (see
    /// `bridge::route_limits_for_model`). `coding_plan` is the official
    /// managed entry point and does not count as operator-owned even when it
    /// rides on the `OpenaiCompatible` preset — it must stay base
    /// fail-closed, with no declaration on its behalf.
    pub fn is_operator_owned_endpoint(&self) -> bool {
        (self.preset == ModelPreset::LocalVllm
            || self.preset == ModelPreset::OpenaiCompatible
            || self.provider_kind.as_deref() == Some("custom"))
            && self.provider_kind.as_deref() != Some("coding_plan")
    }

    /// Whether this record explicitly declares the endpoint keyless
    /// (`auth_mode = "none"` family, single source of truth
    /// `codewhale_config::auth_mode_disables_api_key`). Probe surfaces
    /// (app ladder, CLI `models test`) consult this so a residual stored
    /// credential never rides a probe against a declared-keyless endpoint.
    /// Scope, stated precisely (round-51 review): the read-side keyless
    /// guards cover PROBES and REQUESTS — an explicit user reveal
    /// (`pinvou models show --reveal-key`, the GUI reveal command) still
    /// reads and returns a retained secret on purpose; do not cite this
    /// gate as keeping the record credential-free for reveal paths.
    pub fn declares_keyless_auth(&self) -> bool {
        codewhale_config::auth_mode_disables_api_key(self.auth_mode.as_deref())
    }

    /// Plaintext-migration helper for a record that DECLARES keyless auth:
    /// drop the plaintext residue and configured bookkeeping WITHOUT
    /// clearing an existing tracked `credential_ref`. Keeping the reference
    /// lets the explicit clear lane still find and delete the retained
    /// keyring entry (and report `cleared` instead of `unchanged`); the
    /// read-side keyless guards keep the record credential-free meanwhile
    /// (probes and requests only — an explicit `--reveal-key` / GUI reveal
    /// still reads the retained entry; deliberate, see
    /// `declares_keyless_auth`'s scope note).
    fn mark_keyless_residue_missing(&mut self) {
        self.credential_state = CredentialState::Missing;
        self.has_secret = false;
        self.clear_plaintext_key();
    }

    /// ONE definition of "these two records occupy the same identity slot"
    /// for the record-shaped gates (`upsert_model`, `identity_occupied`,
    /// `destination_conflicts`); the primitive rule lives in
    /// `model::same_identity_slot` and is shared with the record-less
    /// `resolve_model_identity`. The routes ride the predicate's deferred
    /// arguments, so an unrelated row pays only the cheap id gate - never
    /// this record's or the row's effective route.
    fn same_identity_slot_as(&self, other: &SavedModel) -> bool {
        same_identity_slot(
            &IdentityKey {
                model: &self.model,
                preset: self.preset,
                base_url: &self.base_url,
            },
            &IdentityKey {
                model: &other.model,
                preset: other.preset,
                base_url: &other.base_url,
            },
            || self.effective_route(),
            || other.effective_route(),
        )
    }

    /// ONE definition of the record normalizer trio, in the order every
    /// caller that normalizes a record uses: alias -> provider metadata ->
    /// route limits. The order is part of the contract:
    /// `normalize_provider_metadata` rewrites `base_url`/`vendor` before
    /// `normalize_route_limits` reads them (the K3.1 contract attaches
    /// through the vendor stamp / official base URL). The freshly
    /// synthesized migration row in `migrate_models` deliberately runs the
    /// trio in the other order and is NOT routed through here.
    fn normalize_record(&mut self) {
        self.normalize_alias();
        self.normalize_provider_metadata();
        self.normalize_route_limits();
    }

    fn normalize_alias(&mut self) {
        if self.preset == ModelPreset::LocalVllm {
            self.alias = None;
            return;
        }
        self.alias = self
            .alias
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }

    /// Whether this record's stored `reasoning_effort:"off"` may be a
    /// machine-written pre-#622 local default rather than an explicit user
    /// choice (see `UserPrefs::migrate_legacy_local_thinking_default`).
    /// Deliberately conservative — wrongly keeping a legacy `off` only
    /// preserves the old behavior, while wrongly stripping would take away
    /// a real choice — so anything the old form would have resolved to a
    /// non-local provider keeps its `off`:
    /// - official DeepSeek base URLs won provider resolution even for local
    ///   presets (old default `high`);
    /// - known-vendor or coding-plan records resolved through the vendor
    ///   table (old default `high`/null); unknown free-text vendors keep
    ///   their `off` too — the old form fell through to the local check
    ///   for those, but saved vendor values only come from catalog groups,
    ///   and keeping a machine-written `off` merely preserves the old
    ///   behavior;
    /// - public OpenAI-compatible endpoints had no tier control at all.
    pub(crate) fn legacy_machine_written_local_thinking_off(&self) -> bool {
        if self.reasoning_effort.as_deref() != Some("off") {
            return false;
        }
        if legacy_official_deepseek_base_url(&self.base_url) {
            return false;
        }
        if self.preset == ModelPreset::LocalVllm {
            // `local_vllm` resolved to the vLLM wire before any vendor
            // check, so the old settings page machine-wrote `off` for
            // every one of these records.
            return true;
        }
        self.preset == ModelPreset::OpenaiCompatible
            && self.provider_kind.as_deref() != Some(MODEL_PROVIDER_KIND_CODING_PLAN)
            && self
                .vendor
                .as_deref()
                .map_or(true, |vendor| vendor.trim().is_empty())
            && legacy_local_route_base_url(&self.base_url)
    }

    fn normalize_route_limits(&mut self) {
        self.context_window_tokens = self.context_window_tokens.filter(|tokens| *tokens > 0);
        self.max_output_tokens = self.max_output_tokens.filter(|tokens| *tokens > 0);
        if self.preset == ModelPreset::LocalVllm {
            if self.context_window_tokens.is_none() && self.model == "qwen36_35b_256k" {
                self.context_window_tokens = Some(262_144);
            }
            // The output cap is no longer forced to 24K for the LocalVllm
            // preset: when not explicitly configured it takes the same path
            // as custom OpenAI-compatible endpoints and is declared uniformly
            // by window tier in route_limits_for_model (>=500K→131072 /
            // >=250K→65536 / otherwise min(window/4, 32768)). Older versions
            // machine-wrote the 24K into existing configs (forced here +
            // prefilled in the settings page, then saved), making it
            // indistinguishable on disk from explicit user input; a local
            // model whose value is exactly 24576 is normalized away as
            // "legacy unset" so the window tiers also apply to upgraded
            // users (the persistence gate writes this normalization back to
            // disk on load). Trade-off: from now on explicitly configuring
            // 24576 on a local model is also treated as unset — 24576 is
            // thereby kept as a legacy sentinel value, in the same family as
            // the <=0 filter above. 24576 on non-LocalVllm endpoints is
            // always explicit input and is not migrated.
            if self.max_output_tokens == Some(24_576) {
                self.max_output_tokens = None;
            }
        }
        // reasoning_effort 归一为底座 `ReasoningEffort::parse_strict` 认识的规范档位
        // （off/low/medium/high/auto/max）。别名（disabled/minimum/light/ultra 等）
        // 规范化为对应档位，避免底座 wire 层 `apply_reasoning_effort` 只认规范档位
        // + 少数别名，把 `minimum`/`light`/`ultra`/`maximum` 等静默丢弃；非法值置
        // None 走 provider 默认，避免被底座 `from_setting` 静默回退成 Max。
        if let Some(effort) = self.reasoning_effort.as_deref() {
            self.reasoning_effort = match effort.trim().to_ascii_lowercase().as_str() {
                "off" | "disabled" | "none" | "false" => Some("off".to_string()),
                "low" | "minimum" | "minimal" | "light" => Some("low".to_string()),
                "medium" | "mid" => Some("medium".to_string()),
                "high" => Some("high".to_string()),
                "auto" | "automatic" => Some("auto".to_string()),
                "max" | "maximum" | "xhigh" | "ultra" | "ultracode" => Some("max".to_string()),
                _ => None,
            };
        }
        // Kimi K3.1 spellings (kimi-k3.1-pro[-highspeed] / k3.1-pro[-highspeed]):
        // the vendor contract is always-reasoning — depth via top-level
        // reasoning_effort low/high/max, and `thinking:{type:"disabled"}` is
        // rejected with an error (models-overview: "参数约束也与 kimi-k3 完全
        // 一致"). The base's exact-K3 route shapers only learn bare k3
        // spellings, so ANY stored effort for these models — notably an
        // "off" saved through the generic off/high switch the catalog used
        // to offer — reaches the generic Moonshot arm and wires an illegal
        // disable shape. Drop the field: the documented omission is valid
        // and resolves to the vendor default (endpoint-specific — the Kimi
        // Code models table documents omitted K3.1 effort as `high` on the
        // coding-plan lane; the models-overview `max` wording is the
        // platform-API surface). Downgrade note: this drop is one-way —
        // configs saved by this build no longer carry K3.1 effort, and an
        // older build reading them sees the field absent and re-applies
        // its own ladder/default; the previously chosen tier is not
        // recoverable (nothing corrupts). The contract attaches
        // via the kimi/moonshot vendor stamp or the vendor's own official
        // route (legacy migrated records may carry an empty vendor or the
        // moonshot alias there); unstamped custom relay endpoints keep
        // their existing contract. Mirrors the frontend tiers exit
        // (isMoonshotK31ModelName) added in the same pass.
        if self.reasoning_effort.is_some()
            && is_moonshot_k31_route(&self.vendor, &self.base_url, &self.model)
        {
            self.reasoning_effort = None;
        }
    }

    fn normalize_provider_metadata(&mut self) {
        self.base_url = strip_chat_completions_suffix(&self.base_url);
        // auth_mode 归一:仅保留底座 `auth_mode_disables_api_key` 认可的
        // no-auth 同义词并统一为 "none";其余值(含空串/未知档位)清空,
        // 防止手改 settings.json 写入底座不认识的档位后行为不可预期。
        // 判定直接复用底座谓词(底座谓词内部做 trim/小写归一),同义词表
        // 保持单一来源,不会与引擎侧判定漂移(见 bridge::model_declares_no_auth)。
        self.auth_mode = self
            .auth_mode
            .take()
            .filter(|value| codewhale_config::auth_mode_disables_api_key(Some(value.as_str())))
            .map(|_| "none".to_string());
        // 本地档与托管档同理:设置页对 local_vllm 不渲染免鉴权开关(本地端点的
        // 无凭据豁免已按 provider/环回规则内置),手改的声明同样不可在 UI 关闭
        // (会让 api_key() 短路掉 LOCAL_VLLM_API_KEY 占位,鉴权 vLLM 逐轮 401),
        // load 时一并清空;表单保存路径本就写 null。
        if self.preset == ModelPreset::LocalVllm {
            self.auth_mode = None;
        }
        // MiniMax 旧域名 api.minimax.chat 已废弃,官方国内端点为 api.minimaxi.com;
        // 存量配置在 load 时一次性改写,避免继续打已下线域名。
        if let Some(migrated) = migrated_minimax_base_url(&self.base_url) {
            self.base_url = migrated;
        }
        if let Some((vendor, canonical_base_url)) = identify_coding_plan_endpoint(&self.base_url) {
            self.provider_kind = Some(MODEL_PROVIDER_KIND_CODING_PLAN.to_string());
            self.vendor = Some(vendor.to_string());
            self.base_url = canonical_base_url.to_string();
            if self.endpoint_mode.as_deref() == Some("full_chat_completions") {
                self.endpoint_mode = None;
            }
            // 托管入口的鉴权由平台管理,不接收免鉴权声明:清空手改/残留的
            // auth_mode,避免托管条目带着声明走进引擎后逐轮 401 且无法在
            // UI 关闭(设置页对 coding_plan 不渲染免鉴权开关)。
            self.auth_mode = None;
            return;
        }
        if self.provider_kind.as_deref() == Some(MODEL_PROVIDER_KIND_CODING_PLAN) {
            // 「coding_plan」戳但 URL 不是托管入口:降级为按 preset 重推的
            // custom/official 记录(上方托管分支未命中)。此时 kind 被清、
            // UI 重新按 URL 派生 isCodingPlan=false,免鉴权开关恢复渲染 ——
            // 声明与分类重新自洽,无需像托管命中那样清 auth_mode(真正不可
            // 关闭的死局只存在于托管入口,那里已在上方强制清空)。
            self.provider_kind = None;
        }
        if self.provider_kind.is_none() {
            self.provider_kind = Some(
                if matches!(
                    self.preset,
                    ModelPreset::OpenaiCompatible | ModelPreset::OpenaiResponses
                ) {
                    MODEL_PROVIDER_KIND_CUSTOM
                } else {
                    MODEL_PROVIDER_KIND_OFFICIAL_API
                }
                .to_string(),
            );
        }
        if self
            .vendor
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            self.vendor = None;
        }
        if self
            .endpoint_mode
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            self.endpoint_mode = None;
        }
    }

    pub fn credential_reference(&self) -> CredentialReference {
        self.credential_ref
            .clone()
            .unwrap_or_else(|| CredentialReference::for_model(&self.id))
    }

    /// The stored pointer this model may follow: only a non-empty-account,
    /// expected-version reference in the model API key service namespace. A
    /// foreign-service pointer (hand-edited settings naming a
    /// search/connector/ACP slot) is ignored for reads, overwrites and deletes.
    /// `UserPrefs` normalization moves non-owner duplicates of a custom account
    /// and claimants of another row's canonical slot to this model's canonical
    /// reference (the deterministic first owner is never rewritten). Hand-edited
    /// permutations of two distinct custom slots cannot be disambiguated
    /// statelessly and are not claimed to be caught here.
    pub fn validated_credential_reference(&self) -> Option<CredentialReference> {
        let expected = CredentialReference::for_model(&self.id);
        self.credential_ref
            .as_ref()
            .filter(|reference| {
                reference.service == expected.service
                    && reference.version == expected.version
                    && !reference.account.is_empty()
            })
            .cloned()
    }
}

impl sealed::Sealed for SavedModel {}

impl CredentialStateAccess for SavedModel {
    fn api_key_mut(&mut self) -> &mut String {
        &mut self.api_key
    }
    fn credential_ref_mut(&mut self) -> &mut Option<CredentialReference> {
        &mut self.credential_ref
    }
    fn credential_state_mut(&mut self) -> &mut CredentialState {
        &mut self.credential_state
    }
    fn has_secret_mut(&mut self) -> &mut bool {
        &mut self.has_secret
    }
    fn credential_action_mut(&mut self) -> &mut Option<CredentialEditAction> {
        &mut self.credential_action
    }
}

/// 开发者后门字段。GUI 永远不暴露这些，靠手改 settings.json 或 env 调。
/// `None` 走 bridge 里的默认值；env 优先级高于 settings.json。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedPrefs {
    pub allow_shell: Option<bool>,
    pub model_preset: Option<ModelPreset>,
    pub max_output_tokens: Option<u32>,
    /// Max subagents. Note: with swarm mode on (the multi-agent switch), this
    /// is overridden by the foundation hard ceilings (128 pins both the
    /// engine's max_subagents and launch_concurrency; 1024 pins
    /// max_admitted_subagents), an explicit 0 included — 0 was never a runtime
    /// "disable" (the base itself clamps to at least 1).
    pub max_subagents: Option<usize>,
    pub max_steps: Option<u32>,
    /// 自定义模型 ID（CustomLocal / Remote* 生效）
    pub custom_model_name: Option<String>,
    /// 自定义 API base URL（CustomLocal / Remote* 生效）
    pub custom_base_url: Option<String>,
    /// 自定义 API key（CustomLocal / Remote* 生效）
    #[serde(default, skip_serializing)]
    pub custom_api_key: Option<String>,
    /// 「添加模型」方案:已保存模型列表(GUI 增删改)。空 = 触发迁移兜底
    /// (见 `UserPrefs::migrate_models`),把旧 model_preset+custom_* 合成一条。
    #[serde(default)]
    pub saved_models: Vec<SavedModel>,
    /// 全局默认/当前激活模型 id(新建会话继承它)。None = 回退列表首条。
    #[serde(default)]
    pub active_model_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPrefs {
    pub enabled: bool,
    pub task_completed: bool,
    /// System notification when the model parks on `request_user_input`
    /// waiting for the user's reply.
    pub needs_input: bool,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        // Linux desktop notification portals vary widely by distro/session.
        // Keep desktop notifications opt-in there, while preserving the
        // previous default on Windows/macOS.
        let enabled = !cfg!(target_os = "linux");
        Self {
            enabled,
            task_completed: enabled,
            needs_input: enabled,
        }
    }
}

/// 桌宠偏好。只存开关——窗口位置在 `~/.pinvou3/pet_window.json`(pet_window.rs 私有
/// 管理)。位置刻意不进 settings.json；开关由字段级事务写入，窗口状态不参与通用设置保存。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PetPrefs {
    pub enabled: bool,
}

/// serde default for [`ComputerUsePrefs::prefer_virtual_display`] and
/// [`CodePermissionPrefs::ask_on_guardrail_default`]: true — the isolated
/// virtual display is preferred by default ("whenever possible",
/// user-confirmed scope decision, opting OUT is the explicit user action),
/// and the guardrail ask defaults to on (opting OUT is the explicit user
/// action).
fn default_true() -> bool {
    true
}

/// Computer Use preferences. The master switch is stored: off by default; only after
/// the user explicitly enables it can the model see the `computer_use` tool. The switch is
/// written by the dedicated `computer_use_set_enabled` command via a field-level
/// transaction (same as PetPrefs, not part of the generic settings patch), and replayed at
/// startup by lib.rs into `ComputerUseShared`'s AtomicBool; session grants are never
/// persisted (they live only in memory).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUsePrefs {
    pub enabled: bool,
    /// Prefer the isolated virtual display ("whenever possible"); the user
    /// can turn it off in settings. Defaults to TRUE via `default_true` (both
    /// the serde field default for legacy settings.json without the key and
    /// the manual `Default` impl below). Written by the dedicated
    /// `computer_use_set_virtual_display_preference` command via a field-level
    /// transaction and replayed at startup into `ComputerUseShared`.
    #[serde(default = "default_true")]
    pub prefer_virtual_display: bool,
}

impl Default for ComputerUsePrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            prefer_virtual_display: true,
        }
    }
}

/// 侧栏任务列表偏好。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarPrefs {
    /// 任务列表按日期分组折叠(今天默认展开);false = 平铺列表。
    pub date_grouping: bool,
}

impl Default for SidebarPrefs {
    fn default() -> Self {
        Self {
            date_grouping: true,
        }
    }
}

/// Chat output preferences.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatPrefs {
    /// Fade-in animation for streaming assistant responses; false = new
    /// text appears instantly.
    pub streaming_animation: bool,
}

impl Default for ChatPrefs {
    fn default() -> Self {
        Self {
            streaming_animation: true,
        }
    }
}

/// Global memory of pinvou's native code-session permission mode. Product
/// semantics (settled in review):
/// - when code mode has never been used, a new code session defaults to Plan
///   (read-only);
/// - a new code session's default mode = the code lane's global last_mode;
/// - last_mode is written only by an explicit draft-state switch on the code
///   page (a switch inside an already-materialized session writes only that
///   session's own record and never leaks into globals — the two-lane
///   semantics settled in review);
/// - the first switch to yolo shows a one-shot confirmation card; once
///   confirmed it is remembered globally and later switches do not prompt.
///
/// Not exposed in the settings UI; writes go through field-level
/// transactions (same as PetPrefs); per-session mode is stored separately in
/// `sessions/_session_mode_states.json` (see `features::sessions`).
/// Legacy-vocabulary guard for the lane-default mode fields: an unknown
/// mode string (a variant written by a NEWER binary, or a hand-edited file)
/// must degrade to "never chosen" instead of failing the whole settings.json
/// parse — a parse failure falls back to system-locale defaults for every
/// unrelated preference, and the next settings save then durably rewrites
/// them. Known variants parse normally; anything else reads as None.
/// The degradation logs (round-5 review minor): a silent skip would make the
/// reset default undiagnosable — the load-side discipline every other
/// loader in this file follows.
fn deserialize_lenient_mode<'de, D>(deserializer: D) -> Result<Option<SerializableMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<SerializableMode>::deserialize(deserializer) {
        Ok(mode) => Ok(mode),
        Err(_) => {
            eprintln!(
                "[prefs] unknown lane-default mode value degraded to \"never chosen\" (newer binary or hand-edited settings.json)"
            );
            Ok(None)
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct CodePermissionPrefs {
    /// The code lane's global default mode (written on an explicit
    /// draft-state switch). None = code mode has never been used.
    /// Tri-mode (M2): an explicit Auto choice is deliberately NOT written
    /// here — a pre-tri-mode binary hits an unknown enum variant and its
    /// whole-settings parse falls back to defaults (the next save then
    /// durably rewrites them). Auto rides [`Self::last_mode_auto`] instead;
    /// this field only ever carries the legacy Plan/Yolo vocabulary.
    #[serde(default, deserialize_with = "deserialize_lenient_mode")]
    pub last_mode: Option<SerializableMode>,
    /// Tri-mode companion for [`Self::last_mode`]: the code lane's global
    /// default is explicitly Auto. Old binaries drop the unknown bool and
    /// resolve `last_mode` (None → Plan) for the run — a one-time, safe
    /// (stricter) staleness, not data loss. New binaries read this flag as
    /// `Auto` and it wins over a stale `design` fold.
    #[serde(default)]
    pub last_mode_auto: bool,
    /// One-shot yolo confirmation ("full read/write of the project directory,
    /// shell execution allowed, no step-by-step approval") flag.
    pub yolo_confirmed: bool,
    /// Tri-mode safety: the global "ask on guardrail hit" default new
    /// sessions seed their per-session `ask_on_guardrail` from (sessions
    /// absent from `_ask_on_guardrail.json` follow it). Default ON — the
    /// safe posture is a card on a guardrail hit; turning it off is the
    /// explicit "silent hard-deny" choice. Both default paths must agree on
    /// true (serde field default for old settings.json AND
    /// `Default::default()` for fresh installs / the container spread in
    /// `defaults_for_system_locale`), hence the manual `Default` impl — a
    /// derived one would materialize `false` on the fresh-install path and
    /// silently disarm every new session's guardrail cards.
    #[serde(default = "default_true")]
    pub ask_on_guardrail_default: bool,
}

impl Default for CodePermissionPrefs {
    fn default() -> Self {
        Self {
            last_mode: None,
            last_mode_auto: false,
            yolo_confirmed: false,
            ask_on_guardrail_default: default_true(),
        }
    }
}

/// The work lane's global default mode.
/// Parallel to the code lane (`code_permission.last_mode`) — each workspace
/// lane keeps an independent global default; written only by an explicit
/// draft-state switch in the matching lane, never touched by switches inside
/// already-materialized sessions.
/// None = the lane was never explicitly chosen → the unbound-plain default
/// (tri-mode: Auto; the backend resolves it in
/// `features::sessions::mode_state::SessionStore::resolved_default_mode`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeDefaultPrefs {
    /// Tri-mode (M2): an explicit Auto choice rides [`Self::work_auto`] —
    /// this legacy field only ever carries Plan/Yolo, so pre-tri-mode
    /// binaries keep parsing the file (see `deserialize_lenient_mode` for
    /// the hand-edited/newer-file guard). The boot-time `design` fold only
    /// fires when this field is None; the `get_mode_defaults` view lets
    /// [`Self::work_auto`] win over a stale fold.
    #[serde(default, deserialize_with = "deserialize_lenient_mode")]
    pub work: Option<SerializableMode>,
    /// Tri-mode companion for [`Self::work`]: the work lane's global default
    /// is explicitly Auto. Old binaries drop the unknown bool; new binaries
    /// read it as Auto (frontend applies it to sessions at materialization).
    #[serde(default)]
    pub work_auto: bool,
    /// Kept only for backward-compatible reads of legacy settings.json (the
    /// design lane was merged into work): at startup, if work is empty this
    /// field backfills the work in-memory mirror (read fold, see
    /// `features/sessions/store.rs::from_paths`); it never receives a
    /// semantic value. An explicit Work-lane default write retires it
    /// (`apply_lane_mode_default` clears this field) so an explicit clear is
    /// not folded back on the next boot (round-51 review).
    /// Must round-trip verbatim through whole-preferences writes (no
    /// skip_serializing): the fold is not written back to disk, so if an
    /// unrelated preferences write dropped this field, one write plus a
    /// restart before the user explicitly sets work would leave the fold
    /// without a source and silently lose the explicitly chosen default.
    #[serde(default, deserialize_with = "deserialize_lenient_mode")]
    pub design: Option<SerializableMode>,
}

/// Default accelerator of the system-wide bring-to-front shortcut
/// (`CmdOrCtrl` = Ctrl on Windows/Linux, Cmd on macOS — an alias accepted by
/// the `tauri-plugin-global-shortcut` parser). Single source of truth: the
/// prefs default fn below and `features::global_shortcut` (whose
/// normalization tests pin the agreement) both read it from here, keeping
/// platform/prefs independent of features.
pub(crate) const DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR: &str = "CmdOrCtrl+Alt+P";

/// serde default for [`UserPrefs::global_shortcut_accelerator`].
fn default_global_shortcut_accelerator() -> String {
    DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR.to_string()
}

/// 用户偏好。`settings.json` 顶层结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPrefs {
    /// Native model-call recovery limits; old settings retain bounded defaults.
    pub model_rate_limit_retry: deepseek_tui::config::RateLimitRetryPolicy,
    pub theme: Theme,
    /// Color-scheme preference: `system` follows the OS (decided by the
    /// frontend, light when undeterminable), light/dark are explicit picks.
    /// Introduced later than `theme`; when missing from old settings, `load`
    /// derives it from `theme`, while fresh installs keep the `system` default.
    pub color_scheme: ColorScheme,
    pub language: Language,
    pub memory_enabled: bool,
    pub search: SearchPrefs,
    pub notifications: NotificationPrefs,
    pub pet: PetPrefs,
    pub sidebar: SidebarPrefs,
    /// Chat output behavior switches (see [`ChatPrefs`]). Absent on settings
    /// written before this field existed; the struct-level `#[serde(default)]`
    /// backfills the default-on value, and old builds ignore the unknown key.
    pub chat: ChatPrefs,
    pub code_permission: CodePermissionPrefs,
    pub mode_defaults: ModeDefaultPrefs,
    /// Global Alt voice shortcut switch (native keyboard hook, currently
    /// effective on Windows only; other platforms keep the in-window Alt
    /// fallback path). Off by default; the user must opt in. The authoritative
    /// persistence lives in settings.json (frontend localStorage is only a
    /// mirror): `set_voice_shortcut_enabled` writes through a field-level
    /// transaction, and at startup lib.rs setup replays it into the native
    /// hook's AtomicBool — preventing the setting from being lost when WebView
    /// storage is cleared, and races where a later multi-window mount invoke
    /// overwrites an earlier one.
    pub voice_shortcut_enabled: bool,
    /// System-wide bring-to-front shortcut switch (registered through the
    /// `tauri-plugin-global-shortcut` plugin; pressing it presents the main
    /// window while Pinvou runs in the background). OFF by default — an
    /// opt-in like `voice_shortcut_enabled`, so no silent system-wide combo
    /// grab is imposed on the whole existing user base at upgrade; the
    /// container-level `#[serde(default)]` yields this `false`, so the field
    /// needs no per-field serde default fn. The authoritative persistence
    /// lives in settings.json: `set_global_shortcut_config` writes both
    /// fields through a field-level transaction, and lib.rs setup replays
    /// them into the plugin at startup (parse/conflict failures log and
    /// continue). Only offered where the session supports system-wide
    /// shortcuts (`platform::capabilities` `global_shortcuts_available`:
    /// Windows/macOS and X11 on Linux; Wayland keeps the feature off).
    pub global_shortcut_enabled: bool,
    /// Accelerator of the bring-to-front shortcut, stored in the plugin's
    /// canonical display form (e.g. `"control+alt+KeyP"`) so comparisons and
    /// re-registration do not depend on the input alias (`CmdOrCtrl`,
    /// casing, spacing). The default keeps the user-facing alias form
    /// (`DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR`, module-level const); it is
    /// normalized to the canonical form on the first apply.
    #[serde(default = "default_global_shortcut_accelerator")]
    pub global_shortcut_accelerator: String,
    pub computer_use: ComputerUsePrefs,
    /// One-time migration marker (#622): pre-#622 settings pages prefilled
    /// the local thinking default `off` into the form and the save handler
    /// wrote it back unconditionally, so form-saved local records carry a
    /// `reasoning_effort:"off"` no user chose (see
    /// `UserPrefs::migrate_legacy_local_thinking_default`). The first
    /// post-#622 load strips those and sets this flag so an `off` saved
    /// after the upgrade is never re-stripped. Skipped while false so
    /// pre-#622 files and fresh installs carry no marker noise; note a
    /// downgrade-then-re-upgrade drops the flag (old builds ignore unknown
    /// fields), which re-strips once — the same accepted family as the
    /// marker-free 24576 sentinel below.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_thinking_default_migrated: bool,
    pub advanced: AdvancedPrefs,
    /// Ids of builtin-plugin features the user has turned off
    /// (docs/builtin-toolset-contract.md §3.3; the feature registry and the
    /// union removal semantics live in `features::marketplace::builtin`).
    /// Empty by default = everything enabled.
    pub disabled_builtin_features: Vec<String>,
}

struct ParsedSettings {
    prefs: UserPrefs,
    allow_normalization_persist: bool,
    /// 读取降级(r13 复审 P2):文件存在但不可解析——settings.json 损坏时
    /// 回退默认值,但这次「成功读取」不是权威观察。由 load 的 provenance
    /// 向上传递,list_models 据此给前端打 fallback 标记。
    degraded: bool,
    /// Syntax-level corruption (not valid JSON) — distinct from `degraded`:
    /// valid JSON that this build cannot decode is a downgrade install, and
    /// quarantining it would wipe user settings on version rollback. Only when
    /// this flag is true may `load` move the file aside.
    syntax_corrupt: bool,
    /// Set when `color_scheme` was just derived from `theme` because the old
    /// settings lacked the key (see the parse comment). Counted into the
    /// normalization persist gate so the derived value lands on disk at the
    /// first load and the file becomes self-describing.
    color_scheme_derived: bool,
}

fn should_persist_normalization(allow_persist: bool, requested: bool, changed: bool) -> bool {
    requested && changed && allow_persist
}

/// Structured outcome of the non-persisting validation read.
#[derive(Debug)]
pub enum SettingsValidationLoad {
    /// `settings.json` returned `ErrorKind::NotFound` on open/read.
    Missing,
    /// `settings.json` was read and decoded cleanly (normalized in memory).
    Loaded(Box<UserPrefs>),
    /// `std::fs::read` failed with a non-`NotFound` IO error (transient or
    /// permission/sharing failure); callers may retry rather than quarantine.
    IoError(std::io::Error),
    /// Bytes were read but are non-UTF-8, syntactically invalid JSON, or a
    /// schema/variant decode failure.
    Degraded,
}

/// Shared read-only scheduled/settings gate verdict, public so both the GUI
/// (`features::scheduled`) and external `pinvou-cli` binaries consume the
/// identical decision and refusal copy.
#[derive(Debug)]
pub enum ScheduledPrefsGate {
    /// settings.json parsed cleanly or is absent with no quarantine evidence;
    /// carries the in-memory snapshot (synthesized defaults on clean Missing).
    Healthy(Box<UserPrefs>),
    /// settings.json is present but unparseable/undecodable by this build.
    Degraded,
    /// settings.json could not be read due to a transient/permission I/O error;
    /// the file itself was never observed to be corrupt or quarantined.
    IoUnreadable,
    /// settings.json is absent AND regular `settings.json.corrupt-*` evidence
    /// files exist beside it: a prior quarantine has not been recreated yet.
    QuarantinedAbsent,
    /// settings.json is absent, but the settings directory could not be
    /// enumerated (or an evidence entry's type could not be settled), so
    /// prior quarantine evidence cannot be ruled out. Synthesized defaults
    /// would guess a clean first install the probe never observed.
    QuarantineEvidenceUnknown,
}

impl ScheduledPrefsGate {
    /// Cause-specific refusal text for a rejected operation. `action` is
    /// the clause naming what was refused and its consequence (no trailing
    /// punctuation). Every non-`Healthy` branch keeps the `"settings read
    /// degraded"` marker used by error-classification pins. Only `Degraded`
    /// suggests fixing/removing `settings.json`; `IoUnreadable` (a retryable I/O
    /// fault on a possibly healthy file) never advises removal,
    /// `QuarantinedAbsent` points at save/restart because removal cannot heal
    /// an already-absent file, and `QuarantineEvidenceUnknown` asks for the
    /// directory's read access to be restored (the evidence question, not the
    /// file, is what blocks).
    pub fn refusal_message(&self, action: &str) -> Option<String> {
        match self {
            Self::Healthy(_) => None,
            Self::Degraded => Some(format!(
                "settings read degraded: the existing settings file could not be read or parsed; \
                 {action} (fix or remove settings.json, then retry)"
            )),
            Self::IoUnreadable => Some(format!(
                "settings read degraded: settings.json is temporarily unreadable due to an I/O \
                 error; {action} (retry shortly once file access recovers; keep settings.json \
                 in place)"
            )),
            Self::QuarantinedAbsent => Some(format!(
                "settings read degraded: settings.json was quarantined to a backup copy and has not \
                 been recreated; {action} (save settings or restart the app to write a fresh \
                 settings.json, then retry)"
            )),
            Self::QuarantineEvidenceUnknown => Some(format!(
                "settings read degraded: settings.json is absent and the settings directory could \
                 not be enumerated, so a prior quarantine copy could not be ruled out; {action} \
                 (restore read access to the settings directory, then retry — do not treat this \
                 as a fresh install)"
            )),
        }
    }
}

/// Outcome of the quarantine-evidence probe beside an absent settings.json
/// (round-32 982 P2): "no evidence" is only claimable when the directory was
/// fully enumerated — a directory that permits lookup (`+x`) but not
/// enumeration (`-r`), an entry whose metadata cannot be settled, or a
/// mid-iteration failure leaves the question open, and treating that open
/// question as a clean first install would admit synthesized defaults for a
/// user whose settings.json was quarantined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QuarantineEvidenceProbe {
    /// A regular `settings.json.corrupt-*` entry exists beside the absent
    /// settings file: the absence follows a quarantine.
    Present,
    /// The parent was enumerated end to end and no evidence entry exists.
    Absent,
    /// Evidence could not be ruled out: the enumeration failed, an entry
    /// iterator errored, or a prefix-matching entry's file type could not be
    /// settled (the entry may be the evidence file).
    Indeterminate,
}

/// Evidence probe shared by the scheduled/settings gate: counts only regular
/// files named `<settings-name>.corrupt-*` (a directory with that name never
/// latches the refusal) and propagates every unresolvable observation as
/// [`QuarantineEvidenceProbe::Indeterminate`] instead of collapsing it into
/// "absent".
pub(crate) fn scheduled_quarantine_evidence_probe() -> QuarantineEvidenceProbe {
    let settings = super::paths::settings_path();
    let prefix = format!(
        "{}.corrupt-",
        settings
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
    );
    let Some(parent) = settings.parent() else {
        // No parent directory to hold evidence: absence is settled.
        return QuarantineEvidenceProbe::Absent;
    };
    let entries = match std::fs::read_dir(parent) {
        // A MISSING parent directory provably holds no evidence: absence is
        // settled. First-run homes have no `~/.pinvou3` yet — that is a clean
        // install, not an unresolvable question (mapping it to Indeterminate
        // would refuse every first-run gate).
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return QuarantineEvidenceProbe::Absent;
        }
        // Lookup-permitted-but-enumeration-denied parents (mode `--x`), or
        // any other directory-open failure on an existing directory, leave
        // the evidence question open.
        Err(_) => return QuarantineEvidenceProbe::Indeterminate,
        Ok(entries) => entries,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            // A mid-iteration error means the remaining entries (any of which
            // may be the evidence file) were never observed.
            Err(_) => return QuarantineEvidenceProbe::Indeterminate,
        };
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_file() => return QuarantineEvidenceProbe::Present,
            // A directory (or other non-file) with the evidence name is not
            // evidence — the historical contract — but an entry whose type
            // cannot be settled may be the evidence file.
            Ok(_) => {}
            Err(_) => return QuarantineEvidenceProbe::Indeterminate,
        }
    }
    QuarantineEvidenceProbe::Absent
}

/// Boolean view of [`scheduled_quarantine_evidence_probe`] for the
/// post-quarantine-absence gates that only need "may this absence follow a
/// quarantine": an indeterminate probe (enumeration/entry/file-type failure)
/// must NOT read as a settled clean first install, so it maps to `true` —
/// the fail-closed direction (the full tri-state, with cause-specific copy,
/// lives in [`scheduled_prefs_gate`]).
pub(crate) fn scheduled_quarantine_evidence_present() -> bool {
    !matches!(
        scheduled_quarantine_evidence_probe(),
        QuarantineEvidenceProbe::Absent
    )
}

/// Where the unparseable bytes ended up after a quarantine attempt
/// (round-32 982 P2). The shared primitive reports success for BOTH of its
/// recovery shapes, but only the displaced shape makes the transaction's
/// "retry and it will apply" promise true: the copy-only recovery keeps the
/// original (foreign-owned) file live at the path, so every retry re-reads
/// the same unreadable bytes and the degraded gate never lifts on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QuarantineDisposition {
    /// No quarantine ran (lock unavailable, schema-incompatible JSON, or the
    /// copy failed while the observed bytes remained on disk): the original
    /// file is untouched in place.
    None,
    /// The source was moved aside and the evidence copy lives at the target:
    /// the path no longer names the unparseable bytes, so the next load sees
    /// absence and a retry can apply.
    Displaced(std::path::PathBuf),
    /// Copy-only recovery: the evidence copy is preserved at the target and
    /// the path STILL names the observed (unreadable) bytes — the move's
    /// permission step failed, e.g. for a foreign-owned file in a writable
    /// directory — so the same unreadable file blocks every retry until the
    /// user repairs or removes it.
    SourceStillLive(std::path::PathBuf),
    /// The path was not displaced and now holds DIFFERENT live bytes (a
    /// concurrent writer won the quarantine's divergence window): the next
    /// load parses whatever is live now, so no repair claim is made.
    SourceReplaced(std::path::PathBuf),
    /// The live bytes diverged BEFORE any backup copy was created (round-44
    /// review item 2: an editor or sync client finished writing valid settings
    /// between the read and the byte recheck — or before the copy attempt
    /// opened the file). The live file was left untouched and NO backup exists
    /// on this path, so refusal copy must neither advise fix-or-remove nor
    /// promise a backup.
    SourceChangedUnverified,
}

/// Classifies the post-quarantine state of `path` into a
/// [`QuarantineDisposition`]: a missing path entry means the observed bytes
/// were displaced; a live entry holding exactly the observed bytes is the
/// copy-only recovery (the foreign-owned repair case); a live entry with
/// different (or unreadable) bytes was replaced by a concurrent writer. The
/// refusal copy never promises that a retry applies when the path was not
/// freed.
pub(crate) fn classify_quarantine_disposition(
    path: &std::path::Path,
    bytes_at_load: &[u8],
    target: std::path::PathBuf,
) -> QuarantineDisposition {
    if std::fs::symlink_metadata(path).is_err() {
        return QuarantineDisposition::Displaced(target);
    }
    match std::fs::read(path) {
        Ok(live) if live == bytes_at_load => QuarantineDisposition::SourceStillLive(target),
        // The live entry holds different bytes (a concurrent writer won the
        // divergence window) or cannot be read back: this load's bytes were
        // not displaced and the save is refused, but the live file is not
        // necessarily the unreadable one — no repair claim.
        _ => QuarantineDisposition::SourceReplaced(target),
    }
}

/// The degraded-read refusal a whole-document save transaction returns, per
/// quarantine disposition. The copy-only recovery arm names the repair
/// (round-32 982 P2): the same unreadable file blocks every retry, so
/// promising "retry and it will apply" would be false — the user must repair
/// or remove the still-live file (taking ownership of a foreign-owned file,
/// or deleting it once the preserved copy is accounted for). The
/// replaced-source arm and the no-quarantine arm never make that promise
/// either, for their own reasons (fresh live bytes; no copy to account for).
pub(crate) fn degraded_save_refusal(quarantined: &QuarantineDisposition) -> String {
    match quarantined {
        QuarantineDisposition::Displaced(target) => format!(
            "settings read degraded: settings.json could not be parsed; a quarantine copy of the unparseable file is preserved at {} (the original bytes are kept there); this read is not authoritative, so the save was refused — on retry a fresh write normally saves into the rebuilt defaults, while retrying an edit of a record absent from the rebuilt defaults is refused again (save it as a new record instead)",
            target.display()
        ),
        QuarantineDisposition::SourceStillLive(target) => format!(
            "settings read degraded: settings.json could not be parsed; a quarantine copy of the observed bytes is preserved at {}, but the file could not be moved aside and the same unreadable file is still live at settings.json, blocking every retry — repair the file (e.g. take ownership of a foreign-owned settings.json) or remove it once the copy is saved, then retry",
            target.display()
        ),
        QuarantineDisposition::SourceReplaced(target) => format!(
            "settings read degraded: settings.json could not be parsed; a quarantine copy of the observed bytes is preserved at {}, but the file was not displaced and different live bytes now answer at settings.json — this read was not authoritative, so the save was refused; reload the app and inspect the current settings.json before deciding on any repair (it may already be valid: removing it would discard those live bytes, and the preserved copy holds only the older unparseable ones; the next load parses whatever is live now)",
            target.display()
        ),
        // Round-44 review item 2: live bytes diverged BEFORE any backup copy
        // was attempted — different live bytes answer and NO backup of either
        // the observed or the live bytes was taken. Never offer fix-or-remove
        // advice (the live file may already be valid) and never promise a
        // backup on this path.
        QuarantineDisposition::SourceChangedUnverified => "settings read degraded: settings.json could not be parsed when this load read it, but the file changed on disk while it was being parsed — the live bytes were left untouched and NO backup was taken; this refusal may be stale because the live file may already be valid; reload the app (or close and reopen Settings) and inspect the current settings.json and the model list before deciding on any repair (do not remove or overwrite it on this refusal's account; the next load parses whatever is live now)".to_string(),
        QuarantineDisposition::None => "settings read degraded: the existing settings file could not be read or parsed; refusing a whole-document overwrite (fix or remove settings.json, then retry)".to_string(),
    }
}

/// The refusal CODE the degraded-read gate attaches per quarantine
/// disposition. The arms carry different codes because their remediations
/// differ and the localized copy must match the one each arm actually needs
/// (round-38/44 review P2): the displaced arm promises that a fresh-write
/// retry applies ([`SettingsRefusal::SettingsReadQuarantined`]); the
/// replaced-source arm preserves a backup of the observed bytes while facing
/// a possibly valid replacement ([`SettingsRefusal::SettingsReadSourceReplaced`]);
/// the pre-backup divergent-recheck arm leaves the live file untouched with
/// NO backup ([`SettingsRefusal::SettingsReadSourceChanged`]); the still-live
/// unreadable arm and the no-quarantine arm keep the generic degraded code
/// ([`SettingsRefusal::SettingsReadDegraded`]).
pub(crate) fn degraded_save_refusal_code(quarantined: &QuarantineDisposition) -> SettingsRefusal {
    match quarantined {
        QuarantineDisposition::Displaced(_) => SettingsRefusal::SettingsReadQuarantined,
        QuarantineDisposition::SourceReplaced(_) => SettingsRefusal::SettingsReadSourceReplaced,
        QuarantineDisposition::SourceChangedUnverified => {
            SettingsRefusal::SettingsReadSourceChanged
        }
        QuarantineDisposition::SourceStillLive(_) | QuarantineDisposition::None => {
            SettingsRefusal::SettingsReadDegraded
        }
    }
}

/// Evidence-aware, read-only scheduled prefs gate shared by GUI and CLI.
/// Checks quarantine evidence ONLY when the validation read saw `NotFound`,
/// and counts only regular files named `<settings-name>.corrupt-*` (a
/// directory with that name never latches the refusal). An evidence probe
/// that cannot rule out prior quarantine evidence refuses too: defaults are
/// only admitted for a settled clean first install.
pub fn scheduled_prefs_gate() -> ScheduledPrefsGate {
    match UserPrefs::load_for_validation_detail() {
        SettingsValidationLoad::Loaded(prefs) => ScheduledPrefsGate::Healthy(prefs),
        SettingsValidationLoad::Missing => match scheduled_quarantine_evidence_probe() {
            QuarantineEvidenceProbe::Present => ScheduledPrefsGate::QuarantinedAbsent,
            QuarantineEvidenceProbe::Indeterminate => ScheduledPrefsGate::QuarantineEvidenceUnknown,
            QuarantineEvidenceProbe::Absent => {
                ScheduledPrefsGate::Healthy(Box::new(UserPrefs::defaults_for_validation()))
            }
        },
        SettingsValidationLoad::IoError(_) => ScheduledPrefsGate::IoUnreadable,
        SettingsValidationLoad::Degraded => ScheduledPrefsGate::Degraded,
    }
}

/// Account comparison for credential cross-record guards. Windows Credential
/// Manager `TargetName` values are case-insensitive (`CREDENTIALW`), while other
/// platforms' account strings are compared exactly.
#[cfg(windows)]
pub(crate) fn credential_accounts_match(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(not(windows))]
pub(crate) fn credential_accounts_match(a: &str, b: &str) -> bool {
    a == b
}

#[cfg(windows)]
pub(crate) fn credential_account_key(account: &str) -> String {
    account.to_ascii_lowercase()
}

#[cfg(not(windows))]
pub(crate) fn credential_account_key(account: &str) -> String {
    account.to_string()
}

impl UserPrefs {
    /// One-time migration for #622 ("local models default to the lowest
    /// thinking tier"): pre-#622 settings pages prefilled the local default
    /// `off` into the thinking control and the save handler wrote it back
    /// unconditionally, so form-saved local records carry a
    /// `reasoning_effort:"off"` that no user chose. Stored values win over
    /// provider defaults at runtime, so without this migration the new
    /// lowest-tier default never reaches upgraded users. Same disclosed
    /// trade-off as the 24576 output-cap sentinel: an explicitly chosen
    /// `off` on a local route is also reset once (one click to restore, and
    /// the marker keeps every later load from touching it again).
    fn migrate_legacy_local_thinking_default(&mut self) {
        if self.local_thinking_default_migrated {
            return;
        }
        for model in &mut self.advanced.saved_models {
            if model.legacy_machine_written_local_thinking_off() {
                model.reasoning_effort = None;
            }
        }
        // Marked done even when nothing matched: the flag means "this file
        // has been seen by post-#622 semantics", so an `off` a user saves
        // after the upgrade is never re-stripped by a later load.
        self.local_thinking_default_migrated = true;
    }

    /// Quarantine an unparseable settings file so a later load can recover.
    /// The original bytes are preserved verbatim under a timestamped name in
    /// the same directory; a failed lock, a changed file, or a failed
    /// quarantine all leave the file in place and keep the degraded-read gate
    /// active (never silently overwrite or displace a file we could not read).
    ///
    /// The return value distinguishes the two recovery shapes the shared
    /// primitive can produce (round-32 982 P2): [`QuarantineDisposition::Displaced`]
    /// means the path no longer names the unparseable bytes, so the next load
    /// sees absence and a retry can apply; [`QuarantineDisposition::SourceStillLive`]
    /// means the evidence copy is preserved but the original (or a concurrent
    /// writer's) bytes still answer at the path — the same unreadable file
    /// blocks every retry, so the user-facing refusal must give repair
    /// instructions instead of promising that a retry applies.
    ///
    /// Safety contract:
    ///
    /// - **Corrupt classes only.** A valid JSON OBJECT this build cannot
    ///   decode is a DOWNGRADE, not corruption — quarantining it would reset
    ///   the user's settings on a version rollback. A UTF-8 BOM prefix is
    ///   stripped before parsing (a common Windows-editor artifact that used
    ///   to be parser-rejected and reset valid settings). The quarantine
    ///   runs for syntax errors, non-object JSON values (`null`, numbers,
    ///   arrays, strings, booleans), invalid UTF-8 bytes, deep nesting
    ///   beyond the recursion limit, and number-range overflow.
    /// - **Cross-process lock + byte re-verification**: only displace the
    ///   bytes this load actually observed. An EXTERNAL non-flock writer
    ///   (hand editor, sync tool) can still commit between the check and the
    ///   quarantine; its fresh bytes are preserved at the quarantine target
    ///   rather than destroyed.
    /// - **Safe copy semantics**: the quarantine uses the shared
    ///   `quarantine_secret_file` primitive, which creates the destination
    ///   owner-only (0600 on Unix) and unlinks the source. This avoids
    ///   chmod-follows-symlink (a symlinked settings.json's target is never
    ///   mutated) and avoids leaving loose world-readable evidence when the
    ///   source was foreign-owned.
    fn quarantine_unparseable_settings(
        path: &std::path::Path,
        bytes_at_load: &[u8],
        settings_lock_held: bool,
    ) -> QuarantineDisposition {
        // Cross-process lock first — unless the caller already holds it (the
        // transaction path loads INSIDE the flock, so its read→quarantine
        // window is already closed and a second flock on a fresh fd in this
        // process would simply never become available). A plain `load()`
        // holds only the process-local mutex, and a CLI commit can land
        // entirely inside its read→quarantine window. Bounded try-lock (like
        // every other boot-adjacent consumer) — a wedged holder must not
        // stall the GUI.
        let _file_lock = if settings_lock_held {
            None
        } else {
            match try_lock_settings_file_bounded() {
                Ok(Some(lock)) => Some(lock),
                // Distinguish the two failure shapes (round-6 review): a
                // genuinely BUSY lock means a writer is active and the next
                // load will retry, while a lock FILE error (permissions,
                // create failure) means the quarantine cannot run at all in
                // this environment — both leave the file in place (the safe
                // direction), but the reader deserves the true reason.
                Ok(None) => {
                    eprintln!(
                        "[pinvou3-app] settings.json could not be parsed and the settings lock is busy; \
                         leaving the file in place (saving stays blocked until it is fixed or removed; \
                         the next load retries)"
                    );
                    return QuarantineDisposition::None;
                }
                Err(error) => {
                    eprintln!(
                        "[pinvou3-app] settings.json could not be parsed and the settings lock \
                         could not be acquired ({error}); leaving the file in place \
                         (saving stays blocked until it is fixed or removed)"
                    );
                    return QuarantineDisposition::None;
                }
            }
        };
        // ...and only displace the bytes this load actually observed. For
        // in-app writers — the only kind that hold the settings flock —
        // this closes the read→quarantine window completely; an EXTERNAL
        // writer that ignores the flock (a hand editor, a sync tool) can
        // still commit in the microseconds between this check and the copy,
        // and its fresh file would be displaced (bytes preserved at the
        // quarantine target, but no longer live) — the same non-flock
        // sub-window the keyring peer guards disclose.
        if !disk_still_holds_the_loaded_bytes(path, bytes_at_load) {
            // The re-verify fails for THREE shapes — a peer INSTANCE
            // quarantined the file (nothing is "in place", nobody
            // committed), a peer transaction committed fresh bytes, or an
            // external non-flock writer (hand editor, sync tool) changed the
            // file between the read and this check. Name all three honestly;
            // the consequence is the same (leave it alone, no backup taken,
            // the next load parses whatever is on disk now). Round-44 review
            // item 2: return SourceChangedUnverified instead of None so the
            // save refusal never offers fix-or-remove advice on a possibly
            // valid replacement and never promises a backup.
            eprintln!(
                "[pinvou3-app] settings.json changed on disk while this load was parsing it; \
                 leaving it alone, no backup taken (another settings-aware process got here \
                 first — a peer instance's quarantine or a fresh committed write — or an \
                 external writer changed the file; the next load parses whatever is on disk now)"
            );
            return QuarantineDisposition::SourceChangedUnverified;
        }
        // Shared primitive: on Unix it creates the quarantine copy at mode
        // 0600 (on Windows the create_new copy inherits the quarantine
        // directory's default ACL, not the source's explicit DACL), syncs
        // the copy, and moves the source aside only after byte verification.
        // On divergence the fresh file stays live (or differing displaced
        // bytes stay at a preserved staging sibling if a second writer raced
        // the restore), never deleted. Unlike `set_permissions(path)` +
        // rename, it never chmods through a symlink and never unlinks the
        // symlink target: a symlinked settings.json's target bytes are
        // copied and only the link entry is removed. Foreign-owned
        // loose-mode sources are handled by the copy leg (rename fallback
        // tightens best-effort; a foreign-owned source keeps its mode).
        match crate::platform::filesystem::quarantine_secret_file(path) {
            Ok(target) => {
                // Wording (round-10 982 P3): the quarantine copies the bytes
                // and unlinks the source only when the re-verify still
                // holds — in the verify-divergence race the fresh file
                // stays live and only the copy is preserved, so "moved it
                // to {target}" would claim a displacement that never
                // happened. Round-32 982 P2: the primitive's Ok(target)
                // covers BOTH recovery shapes — the move-aside that frees
                // the path, and the copy-only recovery where the permission
                // step inside the move-aside failed (a foreign-owned file
                // in a writable directory) and the original was restored.
                // Only the displaced shape makes "retry and it will apply"
                // true; the still-live shape keeps the same unreadable file
                // in place, so the refusal must say so and name the repair.
                let disposition = classify_quarantine_disposition(path, bytes_at_load, target);
                match &disposition {
                    QuarantineDisposition::Displaced(target) => {
                        eprintln!(
                            "[pinvou3-app] settings.json could not be parsed; a quarantine copy of the unparseable file is preserved at {} so saving can resume (the original bytes are kept there)",
                            target.display()
                        );
                    }
                    QuarantineDisposition::SourceStillLive(target) => {
                        eprintln!(
                            "[pinvou3-app] settings.json could not be parsed and was not moved aside; a quarantine copy of the observed bytes is preserved at {} but the same unreadable file is still live (the move's permission step failed, e.g. for a foreign-owned file) — saving stays blocked until the file is repaired or removed",
                            target.display()
                        );
                    }
                    QuarantineDisposition::SourceReplaced(target) => {
                        eprintln!(
                            "[pinvou3-app] settings.json could not be parsed and was not displaced; a quarantine copy of the observed bytes is preserved at {} but different live bytes now answer at the path (a concurrent writer replaced them) — the next load parses whatever is live now",
                            target.display()
                        );
                    }
                    QuarantineDisposition::None
                    | QuarantineDisposition::SourceChangedUnverified => {}
                }
                disposition
            }
            Err(error) => {
                // Round-44 review item 2: if a concurrent writer replaced or
                // quarantined settings.json in the sub-window between the
                // recheck above and quarantine_secret_file opening it, the
                // primitive can fail (e.g. NotFound) without creating a backup
                // while the live file is no longer the malformed bytes we read.
                // Classify that as SourceChangedUnverified so the refusal
                // never suggests removing a possibly valid replacement.
                if !disk_still_holds_the_loaded_bytes(path, bytes_at_load) {
                    eprintln!(
                        "[pinvou3-app] settings.json could not be moved aside ({error}) and disk bytes diverged before backup; leaving the live file alone, no backup taken"
                    );
                    return QuarantineDisposition::SourceChangedUnverified;
                }
                eprintln!(
                    "[pinvou3-app] settings.json could not be parsed and could not be moved aside ({error}); saving stays blocked until the file is fixed or removed"
                );
                QuarantineDisposition::None
            }
        }
    }

    /// 从 `~/.pinvou3/settings.json` 读。没有有效语言配置时跟随当前系统语言。
    pub fn load() -> Self {
        let _guard = lock_user_prefs();
        Self::load_unlocked_with_migration(true, false).0
    }

    /// 读取降级探针(r13 复审 P2):list_models 专用——「成功读取」必须区分
    /// 权威内容与降级默认值。settings.json 存在但读不出(非 NotFound 错误)
    /// 或内容不可解析时,第二位为 true:该响应里的(空)模型列表不是权威
    /// 观察,前端按失败等价处理(冻结守卫、缺席不算删除证据)。
    pub fn load_with_read_provenance() -> (Self, bool) {
        let _guard = lock_user_prefs();
        let (prefs, _migration, read_degraded, _quarantined) =
            Self::load_unlocked_with_migration(true, false);
        (prefs, read_degraded)
    }

    /// Read-only pre-validation probe. Callers that only need to inspect the
    /// saved-model list before opening a transaction (CLI edit/remove
    /// pre-checks, GUI session-model validation) must not use the persisting
    /// [`Self::load`]: that variant quarantines a corrupt file and runs
    /// normalization in memory/disk, so a pre-check would consume the
    /// quarantine and let the following transaction see a clean first-run
    /// state instead of the documented degraded refusal.
    ///
    /// Returns `None` when the file exists but is unreadable/degraded (IO
    /// error or decode/parse/schema failure), so the caller defers to its
    /// transaction (which owns the quarantine and the refused-write error).
    /// A missing file returns synthesized defaults (same in-memory shape as
    /// `load`), matching fresh-install behavior. Callers that must tell a
    /// transient IO error apart from parse corruption or post-quarantine
    /// absence use [`Self::load_for_validation_detail`].
    pub fn load_for_validation() -> Option<Self> {
        let _guard = lock_user_prefs();
        match Self::load_for_validation_detail_unlocked() {
            SettingsValidationLoad::Loaded(prefs) => Some(*prefs),
            SettingsValidationLoad::Missing => Self::validation_prefs_from_text(None),
            SettingsValidationLoad::IoError(_) | SettingsValidationLoad::Degraded => None,
        }
    }

    /// Structured read-only validation probe distinguishing a missing file,
    /// a clean snapshot, a retryable IO error (`std::fs::read` non-NotFound
    /// failure), and degraded content (non-UTF-8 or parse/schema failure).
    /// Never persists, quarantines, scans for evidence, or touches keyrings.
    pub fn load_for_validation_detail() -> SettingsValidationLoad {
        let _guard = lock_user_prefs();
        Self::load_for_validation_detail_unlocked()
    }

    fn load_for_validation_detail_unlocked() -> SettingsValidationLoad {
        let path = super::paths::settings_path();
        let raw_bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return SettingsValidationLoad::Missing;
            }
            Err(error) => return SettingsValidationLoad::IoError(error),
        };
        let Ok(raw_text) = std::str::from_utf8(&raw_bytes) else {
            return SettingsValidationLoad::Degraded;
        };
        match Self::validation_prefs_from_text(Some(raw_text)) {
            Some(prefs) => SettingsValidationLoad::Loaded(Box::new(prefs)),
            None => SettingsValidationLoad::Degraded,
        }
    }

    /// Synthesized in-memory defaults used when validation finds no file.
    pub fn defaults_for_validation() -> Self {
        Self::validation_prefs_from_text(None).unwrap_or_else(|| {
            let locale = crate::platform::os::current_system_locale();
            Self::defaults_for_system_locale(locale.as_deref())
        })
    }

    fn validation_prefs_from_text(raw_text: Option<&str>) -> Option<Self> {
        Self::validation_prefs_from_text_reporting_legacy(raw_text).map(|(prefs, _)| prefs)
    }

    /// The shared validation-snapshot body behind
    /// [`Self::validation_prefs_from_text`], additionally returning whether
    /// the raw file carried a non-empty legacy plaintext `search.api_key`
    /// BEFORE the in-memory strip removed it. Every caller of the plain
    /// variant gets the same snapshot either way; only the search probe
    /// consumes the flag (see
    /// [`Self::load_for_validation_with_legacy_search_key`]).
    fn validation_prefs_from_text_reporting_legacy(raw_text: Option<&str>) -> Option<(Self, bool)> {
        let system_locale = crate::platform::os::current_system_locale();
        let parsed = Self::parse_settings_with_state(raw_text, system_locale.as_deref());
        if parsed.degraded {
            return None;
        }
        let mut prefs = parsed.prefs;
        // Observed before the sanitize below nulls the field: this is the
        // exact shape `promote_legacy_top_level_api_key` /
        // `migrate_plaintext_api_keys_with_store` promote on the persisting
        // paths.
        let legacy_search_key_present = prefs.search.normalized_api_key().is_some();
        // Mirror load's pure in-memory steps (in the same order as
        // `load_unlocked_with_migration`) without persisting or touching
        // keyrings: local-thinking default migration, model migration /
        // metadata normalization, memory-locale fold, and plaintext key
        // strip so callers never consume fields `load()` removes.
        prefs.migrate_legacy_local_thinking_default();
        prefs.migrate_models();
        prefs.normalize_saved_model_metadata();
        prefs.normalize_credential_pointers();
        prefs.enforce_memory_locale_policy();
        prefs.sanitize_plaintext_api_keys();
        Some((prefs, legacy_search_key_present))
    }

    /// Read-only validation snapshot that additionally reports whether the
    /// raw file carried a legacy plaintext `search.api_key` (the field
    /// [`Self::sanitize_plaintext_api_keys`] strips from every snapshot and
    /// `promote_legacy_top_level_api_key` folds into the ACTIVE provider's
    /// credential entry on the persisting paths). The CLI's read-only search
    /// probe needs the flag to tell "no key configured" apart from "a valid
    /// legacy key is on disk that only a persisting save can migrate into
    /// the credential store": retrying a read-only command can never run
    /// that migration, so collapsing the second state into the plain
    /// `no_api_key` verdict misdirects the operator toward re-entering a key
    /// the app would have migrated for them. Same contract as
    /// [`Self::load_for_validation`]: `None` on an unreadable/degraded file
    /// (no quarantine, no persist), `Some` otherwise; the flag is `false`
    /// for a missing file (defaults carry no legacy key). The snapshot's
    /// search key is still sanitized — the flag is an observation, never a
    /// key the caller may read.
    pub fn load_for_validation_with_legacy_search_key() -> Option<(Self, bool)> {
        let _guard = lock_user_prefs();
        let path = super::paths::settings_path();
        match std::fs::read(&path) {
            // Same missing-file contract as `load_for_validation`:
            // synthesized defaults (which carry no legacy key).
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::validation_prefs_from_text_reporting_legacy(None)
            }
            Err(_) => None,
            Ok(raw_bytes) => {
                let raw_text = std::str::from_utf8(&raw_bytes).ok()?;
                Self::validation_prefs_from_text_reporting_legacy(Some(raw_text))
            }
        }
    }

    /// Validation probe with a fallback default snapshot for callers that
    /// still need in-memory values when settings are unreadable (e.g. the
    /// global-shortcut rollback re-applying the last known config) without
    /// triggering quarantine/persist side effects.
    pub fn load_for_validation_or_defaults() -> Self {
        Self::load_for_validation().unwrap_or_else(|| {
            let locale = crate::platform::os::current_system_locale();
            Self::defaults_for_system_locale(locale.as_deref())
        })
    }

    fn defaults_for_system_locale(locale: Option<&str>) -> Self {
        Self {
            language: Language::from_system_locale(locale),
            // The container-level `..Self::default()` spread bypasses the
            // per-field serde defaults, so fields whose default is NOT the
            // type default must be spelled out here: a fresh install (and a
            // corrupt-file fallback) must materialize the alias default
            // accelerator, never an empty string. (`global_shortcut_enabled`
            // needs no entry: its default is `false`, the type default.)
            global_shortcut_accelerator: default_global_shortcut_accelerator(),
            ..Self::default()
        }
    }

    fn parse_settings_with_state(raw: Option<&str>, system_locale: Option<&str>) -> ParsedSettings {
        let Some(raw) = raw else {
            // 文件缺失(全新安装)= 干净的权威空态,不是降级;读取型失败
            // (EIO 等)在 load_unlocked_with_migration 里按错误类别补标。
            return ParsedSettings {
                prefs: Self::defaults_for_system_locale(system_locale),
                allow_normalization_persist: false,
                color_scheme_derived: false,
                degraded: false,
                syntax_corrupt: false,
            };
        };
        // Strip a leading UTF-8 BOM before parsing: Windows editors commonly
        // write it, serde_json rejects it, and treating that valid settings
        // file as corrupt would quarantine it and reset the user's active
        // settings to defaults.
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let mut value: serde_json::Value = match serde_json::from_str(raw) {
            Ok(value) => value,
            Err(error) => {
                eprintln!(
                    "[pinvou3-app] settings.json parse failed ({error}), using system-language defaults"
                );
                return ParsedSettings {
                    prefs: Self::defaults_for_system_locale(system_locale),
                    allow_normalization_persist: false,
                    color_scheme_derived: false,
                    degraded: true,
                    // The corrupt arm the quarantine runs on: syntax errors,
                    // invalid UTF-8 (classified by the loader before this
                    // function), recursion-limit nesting, and number-range
                    // overflow. A valid JSON OBJECT that fails to DECODE
                    // (schema upgrade/downgrade) takes the later arm and
                    // never sets this flag; non-object JSON is rejected below
                    // with this same flag because UserPrefs always serializes
                    // as an object.
                    syntax_corrupt: true,
                };
            }
        };
        // `UserPrefs` is always a JSON object. Top-level scalars/arrays are
        // not schema downgrades — serde's derived sequence form with
        // `#[serde(default)]` would otherwise decode `[]` into all-default
        // preferences and silently rewrite the file; `null`/numbers would
        // hit the decode arm and permanently lock the user out. Treat every
        // non-object as corruption so it quarantines and recovers.
        if !value.is_object() {
            eprintln!(
                "[pinvou3-app] settings.json parse failed (top-level JSON value must be an object), using system-language defaults"
            );
            return ParsedSettings {
                prefs: Self::defaults_for_system_locale(system_locale),
                allow_normalization_persist: false,
                color_scheme_derived: false,
                degraded: true,
                syntax_corrupt: true,
            };
        }
        // Settings-file compatibility only; direct UserPrefs/RPC decoding stays strict.
        if value.get("model_rate_limit_retry").is_some_and(|policy| {
            serde_json::from_value::<deepseek_tui::config::RateLimitRetryPolicy>(policy.clone())
                .is_err()
        }) {
            if let Some(settings) = value.as_object_mut() {
                settings.remove("model_rate_limit_retry");
            }
            eprintln!(
                "[pinvou3-app] invalid model_rate_limit_retry in settings.json; using bounded defaults for this field"
            );
        }
        let has_language = value
            .as_object()
            .is_some_and(|settings| settings.contains_key("language"));
        // `color_scheme` is the color-scheme preference (system = follow the
        // OS). The field was introduced later than `theme`: when old settings
        // lack the key we cannot tell "the user explicitly picked theme" from
        // "never touched (default genesis, dark)", so derive from the legacy
        // effective appearance to keep the upgrade invisible; only a true
        // fresh install (no settings.json, handled by the default branch
        // above) stays on System and follows the OS.
        let has_color_scheme = value
            .as_object()
            .is_some_and(|settings| settings.contains_key("color_scheme"));
        let mut prefs: Self = match serde_json::from_value(value) {
            Ok(prefs) => prefs,
            Err(error) => {
                eprintln!(
                    "[pinvou3-app] settings.json parse failed ({error}), using system-language defaults"
                );
                return ParsedSettings {
                    prefs: Self::defaults_for_system_locale(system_locale),
                    allow_normalization_persist: false,
                    color_scheme_derived: false,
                    degraded: true,
                    // Valid JSON this build cannot decode = a downgrade (or a
                    // single unknown variant), NOT corruption: the file stays
                    // on disk so a rollback keeps the user's settings.
                    syntax_corrupt: false,
                };
            }
        };
        if !has_language {
            prefs.language = Language::from_system_locale(system_locale);
        }
        let mut color_scheme_derived = false;
        if !has_color_scheme {
            prefs.color_scheme = match prefs.theme {
                Theme::LiquidLight => ColorScheme::Light,
                Theme::Genesis | Theme::LiquidDark => ColorScheme::Dark,
            };
            color_scheme_derived = true;
        }
        ParsedSettings {
            prefs,
            allow_normalization_persist: true,
            color_scheme_derived,
            degraded: false,
            syntax_corrupt: false,
        }
    }

    #[cfg(test)]
    fn parse_settings(raw: Option<&str>, system_locale: Option<&str>) -> Self {
        Self::parse_settings_with_state(raw, system_locale).prefs
    }

    /// The loaded prefs plus the plaintext→keychain migration outcome. The
    /// transactional save path needs it (round-41 review M1): on a migration
    /// failure the plaintext key is still in memory only, and the in-memory
    /// sanitize below means a subsequent `save_unlocked` would rewrite
    /// settings.json without it — erasing the credential from its only
    /// durable location. Callers that persist must refuse first (same gate
    /// as the GUI's `prepare_prefs_for_save`).
    /// 第三位 = 读取降级(r13 复审 P2):settings.json 存在但读不出来
    /// (EIO/权限等非 NotFound 错误)或内容不可解析——这次加载回退了默认
    /// 值,不是权威观察。缺失文件(全新安装)不算降级。
    fn load_unlocked_with_migration(
        persist_normalized: bool,
        settings_lock_held: bool,
    ) -> (Self, CredentialMigrationResult, bool, QuarantineDisposition) {
        let path = super::paths::settings_path();
        let read_result = std::fs::read(&path);
        let read_degraded = match &read_result {
            Ok(_) => false,
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        };
        let raw_bytes = read_result.ok();
        let raw = raw_bytes
            .as_ref()
            .and_then(|bytes| match std::str::from_utf8(bytes) {
                Ok(text) => Some(text.to_owned()),
                Err(_) => None,
            });
        let invalid_utf8 = raw_bytes.is_some() && raw.is_none();
        let system_locale = crate::platform::os::current_system_locale();
        let mut parsed = if invalid_utf8 {
            eprintln!(
                "[pinvou3-app] settings.json parse failed (not valid UTF-8), using system-language defaults"
            );
            ParsedSettings {
                prefs: Self::defaults_for_system_locale(system_locale.as_deref()),
                allow_normalization_persist: false,
                color_scheme_derived: false,
                degraded: true,
                syntax_corrupt: true,
            }
        } else {
            Self::parse_settings_with_state(raw.as_deref(), system_locale.as_deref())
        };
        // Quarantine an unparseable file so the app can recover (review
        // follow-up): the degraded-read gate below refuses every transaction
        // while a settings.json exists but cannot be parsed, and nothing in
        // the app can repair it — `save_boot_defaults_if_absent` is gated on
        // `!exists()` and there is no reset command — so one corrupt file
        // locked the user out of saving permanently. Moving the file aside
        // preserves the original content verbatim and lets the NEXT load see
        // a clean first-run state. This load still reports degraded, which is
        // correct: the empty model list it returns is not an authoritative
        // observation.
        let quarantined = match (parsed.syntax_corrupt, raw_bytes.as_deref()) {
            (true, Some(bytes_at_load)) => {
                Self::quarantine_unparseable_settings(&path, bytes_at_load, settings_lock_held)
            }
            _ => QuarantineDisposition::None,
        };
        let allow_normalization_persist = parsed.allow_normalization_persist;
        let color_scheme_derived = parsed.color_scheme_derived;
        let read_degraded = read_degraded || parsed.degraded;
        let prefs = &mut parsed.prefs;
        // 必须在 migrate_models/normalize 改写前记录；否则只能修正本次运行的内存值，
        // save gate 看不到变化，旧域名会永久留在 settings.json 中、每次启动重复迁移。
        let minimax_endpoint_changed = prefs
            .advanced
            .saved_models
            .iter()
            .any(|model| migrated_minimax_base_url(&model.base_url).is_some())
            || prefs
                .advanced
                .custom_base_url
                .as_deref()
                .is_some_and(|url| migrated_minimax_base_url(url).is_some());
        let local_model_alias_changed = prefs
            .advanced
            .saved_models
            .iter()
            .any(|model| model.preset == ModelPreset::LocalVllm && model.alias.is_some());
        // The local 24576 legacy-sentinel migration (`normalize_route_limits`
        // normalizes the machine-written 24K to unset) is the same case: it
        // must be recorded before migrate/normalize rewrite the models,
        // otherwise the save gate sees no change and the 24K in existing
        // settings.json stays on disk forever.
        let local_output_sentinel_changed = prefs.advanced.saved_models.iter().any(|model| {
            model.preset == ModelPreset::LocalVllm && model.max_output_tokens == Some(24_576)
        });
        // The K3.1 stored-effort drop (`normalize_route_limits` nulls the
        // field on any kimi/moonshot-stamped or official-route K3.1 record)
        // is the same class as the sentinel above — but the flag cannot be
        // detected from RAW metadata before migrate/normalize run: a
        // vendorless record on a recognized overseas coding URL or a full
        // `/chat/completions` URL only acquires its Kimi identity during
        // `normalize_saved_model_metadata` (2026-11-05 review 5783266663 /
        // 5783312297), so a raw pre-check misses it and the dropped effort
        // stays on disk forever for sessions that only ever load. Snapshot
        // the records before the rewrite pass and detect the actual change
        // across the normalized result instead.
        let pre_normalize_saved_models = prefs.advanced.saved_models.clone();
        // The #622 machine-written-local-off migration must persist its
        // marker even when no record matched: "migration ran" is what keeps
        // a later explicitly-saved `off` from being stripped by a
        // subsequent load.
        let local_thinking_default_migrated = !prefs.local_thinking_default_migrated;
        prefs.migrate_legacy_local_thinking_default();
        prefs.migrate_models();
        prefs.normalize_saved_model_metadata();
        let credential_pointers_changed = prefs.normalize_credential_pointers();
        // deferred_search_deletes is intentionally ignored here: a Delete
        // action never reaches disk through the app's own flows
        // (mark_missing clears credential_action before anything persists),
        // so a deferral on load can only come from a hand-edited settings
        // file, where not deleting is the benign orphan direction.
        let migration = prefs.migrate_plaintext_api_keys_with_store(&SystemCredentialStore::new());
        let memory_policy_changed = prefs.enforce_memory_locale_policy();
        // Any saved_models drift across the rewrite pass — including a
        // K3.1 record whose stored effort the drop arm cleared only after
        // its vendor identity was stamped by the normalizers — counts as a
        // normalization change (Snapshot comparison; see the comment above
        // `pre_normalize_saved_models`).
        let saved_models_changed = prefs.advanced.saved_models != pre_normalize_saved_models;
        let normalization_changed = minimax_endpoint_changed
            || local_model_alias_changed
            || local_output_sentinel_changed
            || saved_models_changed
            || local_thinking_default_migrated
            || migration.settings_sanitized
            || memory_policy_changed
            || color_scheme_derived
            || credential_pointers_changed;
        if should_persist_normalization(
            allow_normalization_persist,
            persist_normalized,
            normalization_changed,
        ) {
            // Round-42 review (extends round-41 M1 to the read lane): the
            // search migration arm sets `settings_sanitized` before the
            // keychain move and never rolls it back, so a broken credential
            // store still reports a normalization change here. Persisting
            // would rewrite settings.json through `save_unlocked`'s
            // unconditional sanitize and erase the plaintext key from its
            // only durable location — the exact hazard
            // [`UserPrefs::update_transaction`] refuses at its gate, reached
            // through every persisting read (`UserPrefs::load()`). SKIP the
            // persist instead: it is idempotent and re-runs once the
            // credential store works again.
            if migration.has_failures() {
                eprintln!(
                    "[pinvou3-app] settings normalization save skipped: the credential store \
                     rejected {} model and {} search credential migration(s); settings.json is \
                     left untouched so the legacy plaintext key survives (repair the credential \
                     store or select the file backend, then rerun)",
                    migration.failed_model_ids.len(),
                    migration.failed_search_providers.len()
                );
            } else {
                // Round-41 review: this persist writes the WHOLE document from
                // this load's snapshot, so without cross-process exclusion it is
                // exactly the second-writer lost-update race
                // [`UserPrefs::update_transaction`] closes — and the window is
                // not sub-millisecond, because the migration arm above can touch
                // the OS keychain (`migrate_plaintext_api_keys_with_store`)
                // between the read and this save. Take the same
                // settings.json.lock, bounded: on a held lock SKIP the persist
                // instead of writing unlocked. Round-43 review: the lock alone
                // only excludes writers from here on — a field commit that
                // landed ENTIRELY inside the read→lock window is already on
                // disk, and writing the stale snapshot would revert it. So
                // re-read under the lock and persist only when the disk still
                // holds the bytes this load started from; otherwise skip (the
                // normalization is idempotent and re-runs on the next load,
                // while a reverted field commit is not recoverable).
                match try_lock_settings_file_bounded() {
                    Ok(Some(_file_lock)) => {
                        if disk_still_holds_the_loaded_snapshot(&path, &raw) {
                            if let Err(e) = prefs.save_unlocked() {
                                eprintln!(
                                    "[pinvou3-app] settings normalization save failed: {e:#}"
                                );
                            }
                        } else {
                            eprintln!(
                                "[pinvou3-app] settings normalization save skipped: settings.json \
                                 changed while the migration ran (a concurrent writer committed); \
                                 the normalization re-runs on the next load"
                            );
                        }
                    }
                    Ok(None) => eprintln!(
                        "[pinvou3-app] settings normalization save skipped: the settings lock stayed \
                         held for over {}s (a concurrent writer is wedged?); the migration re-runs \
                         on the next load",
                        NORMALIZATION_PERSIST_LOCK_WAIT.as_secs()
                    ),
                    Err(e) => eprintln!("[pinvou3-app] settings normalization save skipped: {e:#}"),
                }
            }
        }
        prefs.sanitize_plaintext_api_keys();
        (parsed.prefs, migration, read_degraded, quarantined)
    }

    fn save_unlocked(&self) -> std::io::Result<()> {
        #[cfg(test)]
        if FAIL_SETTINGS_SAVES_RECOVERY_REQUIRED_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst)
        {
            // The exact io::Error shape the interrupted-replacement layout
            // produces: a ReplaceError payload carrying
            // ReplaceState::RecoveryRequired (live settings.json missing,
            // recovery candidates preserved next to it) — the state the
            // transaction must classify as settings_recovery_required.
            return Err(crate::platform::filesystem::ReplaceError::new(
                crate::platform::filesystem::ReplaceState::RecoveryRequired,
                std::io::Error::other("injected interrupted settings replacement"),
            )
            .into_io_error());
        }
        #[cfg(test)]
        if FAIL_SETTINGS_SAVES_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("injected settings save failure"));
        }
        let path = super::paths::settings_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut normalized = self.clone();
        normalized.search.normalize();
        normalized.enforce_memory_locale_policy();
        normalized.normalize_saved_model_metadata();
        normalized.normalize_credential_pointers();
        for model in &mut normalized.advanced.saved_models {
            model.normalize_route_limits();
        }
        normalized.sanitize_plaintext_api_keys();
        // Tri-mode (round-34 L25): a hand-edited (or dev-build-written) "auto"
        // literal in the legacy lane fields must not survive a whole-document
        // round-trip — a pre-tri-mode binary fails the WHOLE settings.json
        // parse on that variant and falls back to system-locale defaults for
        // every unrelated preference (the failure mode the companion-flag
        // contract exists to prevent). First-party setters never write the
        // literal, so the fold only fires on foreign input; it preserves the
        // effective choice by moving it into the canonical companion pair
        // (the exact shape `set_mode_default` writes). The legacy `design`
        // fold source is deliberately untouched — it has no companion and
        // dropping it would silently lose an explicitly chosen default (see
        // its field doc); the hand-edit caveat is documented in
        // docs/safety-modes §3.1.
        if normalized.mode_defaults.work == Some(SerializableMode::Auto) {
            normalized.mode_defaults.work = None;
            normalized.mode_defaults.work_auto = true;
        }
        if normalized.code_permission.last_mode == Some(SerializableMode::Auto) {
            normalized.code_permission.last_mode = None;
            normalized.code_permission.last_mode_auto = true;
        }
        // UserPrefs is plain data (no map keys or custom Serialize failure
        // paths), so serialization should never fail; still fall back to
        // error propagation instead of panicking.
        let s = serde_json::to_string_pretty(&normalized).map_err(std::io::Error::other)?;
        // 原子写：直接 std::fs::write 在进程中断时可能留下截断文件，而 load 对
        // 损坏的 settings.json 是回退默认值——code_permission.last_mode 等持久化
        // 偏好会整体丢失，表现为「重启后设置回到默认」。tmp + rename 保证目标
        // 文件永远完整。
        crate::platform::filesystem::atomic_write(&path, s.as_bytes())
    }

    /// 在同一临界区内读取磁盘最新偏好、修改指定字段并写回。
    ///
    /// 闭包必须只修改自己负责的设置域，避免把调用方持有的整份旧快照写回。
    ///
    /// 读-改-写跨进程串行化（round-40 review M7）：CLI 是 settings.json 的
    /// 第二个写者进程（`pinvou models add/edit/remove/use-model`、
    /// `settings set`），进程内 `USER_PREFS_LOCK` 够不到另一个进程；没有
    /// OS 级锁时两个进程的整文档读-改-写是静默 last-writer-wins（后写方
    /// 丢掉先写方的整个改动，两侧都 exit 0）。flock 挂在
    /// `settings.json.lock` 上，跨 load→mutate→save→reload 全程持有，
    /// 持锁进程死亡时由内核释放；持有窗口通常是一次磁盘往返，但闭包内的
    /// 钥匙串 I/O 可能把它拉长到秒级，阻塞等待在那种场景下是有感的——
    /// 这是事务语义（不能静默跳过）换来的代价。`load()` 的规范化持久化
    /// 参与该锁但用
    /// `try_lock_settings_file_bounded` 的时间上限变体（round-41 review：该
    /// 持久化写的是整文档旧快照，且迁移臂会做钥匙串 I/O，读→写窗口不是亚毫秒
    /// ——无锁时并发 `update_transaction` 的字段提交会被静默回退；锁被占住时
    /// 跳过持久化，幂等迁移下次 load 重跑）。一次性 `save()` 仍不参与该锁：
    /// 它本就是整文档覆盖语义。
    pub fn update_transaction<F>(mutate: F) -> Result<Self, String>
    where
        F: FnOnce(&mut Self) -> Result<(), String>,
    {
        Self::update_transaction_with_post_commit(mutate, || ())
    }

    /// Same read-modify-write critical section as [`Self::update_transaction`],
    /// plus a `post_commit` hook that runs right after `save_unlocked()`
    /// succeeded and BEFORE the prefs lock is released.
    ///
    /// The hook exists for best-effort keyring cleanup (the deferred
    /// credential deletes captured by `migrate_plaintext_api_keys_with_store`):
    /// credential replacement writes run `store.set` inside transaction
    /// closures, under this same `USER_PREFS_LOCK`, so the deferred delete
    /// must execute before the lock is released too. Running it after release
    /// would reopen the window where a concurrent replacement commits a fresh
    /// secret for the same deterministic reference between this save's commit
    /// and this cleanup — the stale delete would then destroy the
    /// replacement's secret, and both saves would report success while the
    /// persisted prefs describe a configured provider whose secret is gone.
    /// Under the lock the two saves are totally ordered: the replacement
    /// either lands entirely before this transaction (its keyring write
    /// happens first, and this command's Delete edit is the later user
    /// intent) or blocks until after the delete finished.
    ///
    /// Hook failures must stay non-fatal: the disk commit has already
    /// succeeded, and a failed delete merely orphans the credential (the
    /// reference is deterministic per provider, so a re-set overwrites it).
    pub fn update_transaction_with_post_commit<F, C>(
        mutate: F,
        post_commit: C,
    ) -> Result<Self, String>
    where
        F: FnOnce(&mut Self) -> Result<(), String>,
        C: FnOnce(),
    {
        Self::update_transaction_with_recovery(mutate, post_commit, || Ok(()))
    }

    /// Same critical section and `post_commit` hook as
    /// [`Self::update_transaction_with_post_commit`], plus an
    /// `on_commit_failure` hook that runs when the mutate closure or
    /// `save_unlocked()` fails, while both locks are STILL HELD.
    ///
    /// The hook exists for in-lock rollback of keyring writes the mutate
    /// closure already made (a Replace that captured the previous secret
    /// and then failed the preferences commit): running the rollback after
    /// the locks are released races a concurrent writer that may commit a
    /// NEWER secret for the same deterministic reference between this
    /// transaction's failure and the rollback — the stale restore would
    /// then silently undo the writer's committed replacement. Under the
    /// lock the two saves are totally ordered, the same barrier the
    /// deferred-delete `post_commit` hook applies on the success path.
    ///
    /// Recovery errors are never swallowed: they are appended to the save
    /// error so the caller reports both the failed commit and the failed
    /// rollback (the credential may be left on the replacement's value).
    pub fn update_transaction_with_recovery<F, C, R>(
        mutate: F,
        post_commit: C,
        on_commit_failure: R,
    ) -> Result<Self, String>
    where
        F: FnOnce(&mut Self) -> Result<(), String>,
        C: FnOnce(),
        R: FnOnce() -> Result<(), String>,
    {
        Self::update_transaction_with_recovery_classified(mutate, post_commit, on_commit_failure)
            .map_err(|error| error.message)
    }

    /// [`Self::update_transaction_with_recovery`] with the machine-readable
    /// classification attached: `message` is exactly the string the
    /// unclassified entry point returns, `refusal` names the transaction-level
    /// classification when one applies (pre-write degraded-read or plaintext
    /// migration gate, settings lock failure, `save_unlocked` commit failure,
    /// or a failed credential rollback when `on_commit_failure` returns `Err`
    /// on either failure path — which surfaces as
    /// [`SettingsRefusal::CredentialRecoveryFailed`] and overrides the
    /// generic `SettingsWriteFailed`; otherwise `None`, with closure-level
    /// refusals carried on the GUI side channel).
    ///
    /// Additive on purpose: the CLI calls the unclassified entry point and
    /// prints its message verbatim, so nothing about the existing contract
    /// changes.
    pub fn update_transaction_with_recovery_classified<F, C, R>(
        mutate: F,
        post_commit: C,
        on_commit_failure: R,
    ) -> Result<Self, TransactionError>
    where
        F: FnOnce(&mut Self) -> Result<(), String>,
        C: FnOnce(),
        R: FnOnce() -> Result<(), String>,
    {
        let _guard = lock_user_prefs();
        let _file_lock = lock_settings_file().map_err(|error| TransactionError {
            message: format!("acquire settings lock failed: {error}"),
            refusal: Some(SettingsRefusal::SettingsWriteFailed),
            secondary_refusal: None,
        })?;
        let (mut prefs, migration, read_degraded, quarantined) =
            Self::load_unlocked_with_migration(false, true);
        // round-41 review M1：迁移失败时明文 key 只存在于内存，而 save_unlocked
        // 无条件 sanitize 后整文档落盘——凭据会从它唯一的持久位置被抹掉，写入方
        // 还报成功。与 GUI `prepare_prefs_for_save` 同一闸门：拒绝整个事务，
        // settings.json 保持原样，等用户修复凭据存储（或切 file 后端）再写。
        if migration.has_failures() {
            return Err(TransactionError {
                message: CREDENTIAL_STORE_UNAVAILABLE_ERROR.to_string(),
                refusal: Some(migration_failure_refusal(migration.first_error_kind)),
                secondary_refusal: None,
            });
        }
        // 读取降级闸门（review P2）：文件存在但读不出/不可解析 ≠ 首次运行的
        // 文件缺失——降级读返回回退默认值，此处直接 mutate + 整文档落盘会用
        // 默认值覆盖磁盘上现存的模型与无关偏好。必须在 mutate 前中止事务；
        // NotFound 路径不置 degraded，真正的新装首写不受影响。
        if read_degraded {
            // The quarantine arm already preserved a quarantine copy of the
            // unparseable file (in the verify-divergence race the fresh file
            // stays live and only the copy is kept — round-10 982 P3 wording),
            // so "fix or remove settings.json" would be a lie: say what
            // actually happened and how the retry behaves per intent. Round-32
            // 982 P2: a copy-only recovery (the move's permission step failed
            // for a foreign-owned file) keeps the same unreadable file live at
            // the path — every retry re-reads it, so the refusal must give
            // repair instructions instead of promising that a retry applies.
            // The arms carry DIFFERENT refusal codes so the localized copy can
            // match the remediation each arm actually needs; round-38 review
            // P2 splits the replaced-source arm out of the generic degraded
            // code, whose localized fix-or-remove copy would talk a user into
            // discarding a valid replacement file. The wire sentence must NOT
            // promise "retry and it will apply": an edit-intent retry is
            // refused again (the rebuilt table no longer holds the edited
            // record) — the round-1014 review fixed the UI copy but this
            // CLI/log-facing sentence kept the overpromise.
            return Err(TransactionError {
                message: degraded_save_refusal(&quarantined),
                refusal: Some(degraded_save_refusal_code(&quarantined)),
                secondary_refusal: None,
            });
        }
        if let Err(error) = mutate(&mut prefs) {
            // Round-36 review (J P2 + zhuowp P2, round eight): a mutation
            // error is a transaction failure exactly like a failed commit —
            // the closure may already have written a keyring secret before
            // the refusing check (an occupied-identity conflict discovered
            // after a stock conversion removed the row), so the in-lock
            // recovery must run here too, BEFORE either lock is released.
            // Previously only save_unlocked failures reached the hook and a
            // rejected Add left its credential write behind.
            let recovery = on_commit_failure();
            return Err(match recovery {
                Ok(()) => TransactionError {
                    message: error,
                    refusal: None,
                    secondary_refusal: None,
                },
                Err(recovery_error) => TransactionError {
                    message: format!("{error:#}; credential recovery failed: {recovery_error}"),
                    refusal: Some(SettingsRefusal::CredentialRecoveryFailed),
                    secondary_refusal: None,
                },
            });
        }
        prefs.normalize_credential_pointers();
        if let Err(error) = prefs.save_unlocked() {
            // Classify the DISK state first (round-1014 review P2): an
            // interrupted replacement (`ReplaceState::RecoveryRequired`)
            // leaves the live settings.json MISSING with the recovery
            // candidates preserved, so the write-failed copy's promises —
            // "the saved configuration is unchanged" and "check permissions,
            // then retry" — are both lies in that layout: a retry can
            // rebuild settings.json from defaults while the previous
            // settings remain only in the preserved backup. The
            // file-recovery code therefore also wins over
            // CredentialRecoveryFailed on this arm (the credential mismatch
            // warning must not mask the recovery guidance); a failed
            // rollback still rides the message clause and the logs.
            let file_recovery = crate::platform::filesystem::replace_state_from_io_error(&error)
                == Some(crate::platform::filesystem::ReplaceState::RecoveryRequired);
            // In-lock recovery (review P2): the caller's failure rollback
            // runs BEFORE either lock is released — a restore executed
            // after release races a concurrent writer that may commit a
            // newer secret for the same reference, and the stale restore
            // would silently undo it. Recovery errors are appended to the
            // save error, never swallowed.
            let recovery = on_commit_failure();
            return Err(match (file_recovery, recovery) {
                (true, Ok(())) => TransactionError {
                    message: format!(
                        "save settings failed: {error:#}; the settings file itself needs recovery: \
                         the live settings.json is missing while the interrupted replacement's \
                         recovery candidates (the staged new content and/or a backup of the \
                         previous content) are preserved next to it — retrying now would rebuild \
                         settings.json from defaults while the previous settings remain only in \
                         those candidates; restore the backup first"
                    ),
                    refusal: Some(SettingsRefusal::SettingsRecoveryRequired),
                    secondary_refusal: None,
                },
                (true, Err(recovery_error)) => TransactionError {
                    message: format!(
                        "save settings failed: {error:#}; the settings file itself needs recovery \
                         (the live settings.json is missing and the recovery candidates are \
                         preserved next to it — restore the backup first); credential recovery \
                         failed: {recovery_error}"
                    ),
                    refusal: Some(SettingsRefusal::SettingsRecoveryRequired),
                    // Round-1014 review P2 (round two): the failed rollback is a
                    // SECOND independent condition, not a competing
                    // classification — restoring the old file still leaves the
                    // independent store at the rejected new value. It rides the
                    // secondary code so the command layer emits a second leading
                    // refusal tag and the UI renders both localized recovery
                    // steps, instead of the localized file advice silently
                    // dropping the store-desync warning.
                    secondary_refusal: Some(SettingsRefusal::CredentialRecoveryFailed),
                },
                (false, Ok(())) => TransactionError {
                    message: format!("save settings failed: {error:#}"),
                    refusal: Some(SettingsRefusal::SettingsWriteFailed),
                    secondary_refusal: None,
                },
                (false, Err(recovery_error)) => TransactionError {
                    message: format!(
                        "save settings failed: {error:#}; credential recovery failed: {recovery_error}"
                    ),
                    refusal: Some(SettingsRefusal::CredentialRecoveryFailed),
                    secondary_refusal: None,
                },
            });
        }
        post_commit();
        // 返回再次从磁盘解析的规范化结果，保证桥接层内存状态与实际持久化内容一致。
        Ok(Self::load_unlocked_with_migration(false, true).0)
    }

    /// Test-only probe for the deferred-delete barrier test: reports whether
    /// `USER_PREFS_LOCK` is currently free. Once the gated deferred delete has
    /// started, "free" means it runs outside the transaction's critical
    /// section (the racy ordering this probe exists to catch in red runs) and
    /// "held" means it runs under the lock (serialized with replacements).
    /// Callers hold `ENV_LOCK`, and every prefs-lock-using test takes that
    /// lock first, so no unrelated test can hold `USER_PREFS_LOCK` here.
    #[cfg(test)]
    pub(crate) fn user_prefs_lock_free_for_test() -> bool {
        matches!(USER_PREFS_LOCK.try_lock(), Ok(_))
    }

    pub fn normalize_saved_model_metadata(&mut self) {
        for model in &mut self.advanced.saved_models {
            model.normalize_record();
        }
    }

    /// Rewrites stored credential pointers that name an empty account, another
    /// live sibling model's canonical slot, or another live search credential's
    /// canonical slot / tracked `credential_ref` account back to the record's
    /// own canonical reference. Legacy noncanonical accounts that no sibling
    /// claims stay honored. Returns true when any pointer changed so load
    /// normalization can persist the repair.
    pub fn normalize_credential_pointers(&mut self) -> bool {
        // Repair only:
        //  - empty-account pointers -> own canonical (no keyring entry can exist
        //    under an empty account, so this never detaches a live key), and
        //  - canonical-slot claims of ANOTHER live record (canonical accounts
        //    are owned by their named id; the named record itself is never
        //    rewritten because `own canonical` short-circuits first), and
        //  - non-owner duplicates of a shared noncanonical custom account: ONE
        //    deterministic first claimant per custom account (saved_models Vec
        //    order for models; fixed provider priority for search) KEEPS the
        //    custom pointer, while later non-owner claimants fall back to their
        //    own canonical slots in memory. That way duplicating a record block
        //    never detaches the original row from its custom secret.
        // Only validated pointers claim accounts: version-mismatched refs are
        // ignored by validators and must not evict a valid custom pointer.
        // Honest boundary: stateless load cannot distinguish a hand-edited
        // permutation of two DIFFERENT custom slots from two intentional custom
        // slots (each has one claimant). App/CLI saves never synthesize or swap
        // custom pointers; they always write server-derived canonical slots.
        let models = &mut self.advanced.saved_models;
        let model_service = CredentialReference::for_model("").service;
        let canonical_accounts: Vec<String> = models
            .iter()
            .map(|model| CredentialReference::for_model(&model.id).account)
            .collect();
        let validated_accounts: Vec<Option<String>> = models
            .iter()
            .map(|model| {
                model
                    .validated_credential_reference()
                    .map(|reference| reference.account)
            })
            .collect();
        let own_canonical_accounts: Vec<String> = canonical_accounts.clone();
        let mut custom_owners: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (index, account) in validated_accounts.iter().enumerate() {
            if let Some(account) = account
                && !credential_accounts_match(account, &own_canonical_accounts[index])
            {
                custom_owners
                    .entry(credential_account_key(account))
                    .or_insert(index);
            }
        }
        let mut changed = false;

        for (index, model) in models.iter_mut().enumerate() {
            let own_canonical = CredentialReference::for_model(&model.id);
            let replace = match model.credential_ref.as_ref() {
                Some(reference) if reference.service == model_service => {
                    if reference.account.is_empty() {
                        true
                    } else if reference.version != own_canonical.version
                        || credential_accounts_match(&reference.account, &own_canonical.account)
                    {
                        false
                    } else {
                        canonical_accounts
                            .iter()
                            .enumerate()
                            .any(|(other, account)| {
                                other != index
                                    && credential_accounts_match(account, &reference.account)
                            })
                            || custom_owners
                                .get(&credential_account_key(&reference.account))
                                .is_some_and(|owner| *owner != index)
                    }
                }
                _ => false,
            };
            if replace {
                model.credential_ref = Some(own_canonical);
                changed = true;
            }
        }

        let search_service = SearchProvider::Tavily.credential_reference().service;
        // Fixed deterministic priority: Tavily (default primary provider)
        // first, then remaining providers in fixed order — never HashMap key
        // iteration order, which is randomized per process.
        let all_search_providers = [
            SearchProvider::Tavily,
            SearchProvider::Bing,
            SearchProvider::Metaso,
            SearchProvider::Bocha,
            SearchProvider::Baidu,
        ];
        let search_keys: Vec<SearchProvider> = all_search_providers
            .iter()
            .copied()
            .filter(|provider| self.search.credentials.contains_key(provider))
            .collect();
        let search_validated: Vec<Option<String>> = search_keys
            .iter()
            .map(|provider| {
                self.search
                    .credentials
                    .get(provider)
                    .and_then(|credential| credential.stored_reference(*provider))
                    .map(|reference| reference.account)
            })
            .collect();
        let mut search_custom_owners: std::collections::HashMap<String, SearchProvider> =
            std::collections::HashMap::new();
        for (pos, account) in search_validated.iter().enumerate() {
            if let Some(account) = account {
                let own = search_keys[pos].credential_reference().account;
                if !credential_accounts_match(account, &own) {
                    search_custom_owners
                        .entry(credential_account_key(account))
                        .or_insert(search_keys[pos]);
                }
            }
        }

        for provider in &search_keys {
            let own_canonical = provider.credential_reference();
            let replace = match self
                .search
                .credentials
                .get(provider)
                .and_then(|credential| credential.credential_ref.as_ref())
            {
                Some(reference) if reference.service == search_service => {
                    if reference.account.is_empty() {
                        true
                    } else if reference.version != own_canonical.version
                        || credential_accounts_match(&reference.account, &own_canonical.account)
                    {
                        false
                    } else {
                        let other_canonical_slot = all_search_providers.iter().any(|other| {
                            *other != *provider
                                && credential_accounts_match(
                                    &other.credential_reference().account,
                                    &reference.account,
                                )
                        });
                        let non_owner_custom = search_custom_owners
                            .get(&credential_account_key(&reference.account))
                            .is_some_and(|owner| owner != provider);
                        other_canonical_slot || non_owner_custom
                    }
                }
                _ => false,
            };
            if replace && let Some(credential) = self.search.credentials.get_mut(provider) {
                credential.credential_ref = Some(own_canonical);
                changed = true;
            }
        }

        changed
    }

    fn enforce_memory_locale_policy(&mut self) -> bool {
        if !self.language.supports_memory() && self.memory_enabled {
            self.memory_enabled = false;
            true
        } else {
            false
        }
    }

    /// 迁移:旧版只有 `model_preset`+`custom_*` 单组配置 → 合成一条 `SavedModel`
    /// 进列表并设为 active。幂等(仅当 `saved_models` 为空,多次 load 安全)。
    /// 全新用户(default prefs)也走这里,得到一条默认 LocalVllm 模型。
    /// `pub(crate)`:bridge 测试模拟 `load()` 的迁移路径(custom_* → active model)。
    pub(crate) fn migrate_models(&mut self) {
        if !self.advanced.saved_models.is_empty() {
            self.normalize_saved_model_metadata();
            return;
        }
        let preset = self.advanced.model_preset.unwrap_or_default();
        // Round-36 review (zhuowp P2, round thirteen): an EXPLICIT non-
        // default preset is user configuration even when no custom_*
        // override or saved row accompanies it — the migrated profile must
        // keep its metadata authoritative instead of becoming replaceable
        // stock (an ordinary matching CLI Add would otherwise rewrite it in
        // place). Pristine defaults (no preset field at all) stay stock.
        let explicit_preset = self.advanced.model_preset.is_some();
        let model = self
            .advanced
            .custom_model_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| preset.default_model().to_string());
        let base_url = self
            .advanced
            .custom_base_url
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| preset.default_base_url().to_string());
        let api_key = self.advanced.custom_api_key.clone().unwrap_or_default();
        let id = "default".to_string();
        // Round-36 review (J P2-1, round three): a row converted from a
        // legacy configuration is USER data — the key/identity came from the
        // user's old advanced fields — and must stay authoritative. Only a
        // row synthesized from pure defaults is replaceable stock.
        let legacy_custom = explicit_preset
            || [
                &self.advanced.custom_api_key,
                &self.advanced.custom_model_name,
                &self.advanced.custom_base_url,
            ]
            .iter()
            .any(|value| value.as_deref().is_some_and(|s| !s.trim().is_empty()));
        self.advanced.saved_models.push(SavedModel {
            auth_mode: None,
            id: id.clone(),
            name: model.clone(),
            alias: None,
            preset,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model,
            base_url,
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key,
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: !legacy_custom,
        });
        // Deliberately NOT `normalize_record()`: this freshly synthesized
        // row runs route limits BEFORE provider metadata, so the limits see
        // the pre-identification `vendor`/`base_url`. The two orders
        // coincide today (the synthesized row carries
        // `reasoning_effort: None`, and the only order-sensitive arm is
        // the K3.1 drop, which needs a stored effort), but folding this
        // site into the shared trio would silently switch the row to the
        // other order the moment a synthesized row carries an effort, so
        // the site keeps its own explicit order.
        self.advanced.saved_models[0].normalize_alias();
        self.advanced.saved_models[0].normalize_route_limits();
        self.advanced.saved_models[0].normalize_provider_metadata();
        self.advanced.custom_api_key = None;
        if self.advanced.active_model_id.is_none() {
            self.advanced.active_model_id = Some(id);
        }
    }

    pub fn migrate_plaintext_api_keys_with_store(
        &mut self,
        store: &dyn CredentialStore,
    ) -> CredentialMigrationResult {
        self.normalize_credential_pointers();
        let mut result = CredentialMigrationResult::default();
        // The models the per-model loop already counted as skipped (round-51
        // review): the profile-level branch can target the SAME model, and
        // counting it again made `skipped_count` double-count a keyless
        // profile target (informational only, but honest counts are the
        // contract).
        let mut skipped_model_indices = std::collections::HashSet::new();

        for (model_index, model) in self.advanced.saved_models.iter_mut().enumerate() {
            let key = model.api_key.trim().to_string();
            if key.is_empty() {
                // 明文 key 为空(keep_existing 场景):不盲改 credential_state。
                // 凭据是否真的存在由后续 refresh_credential_states_with_store 真实
                // 回读存储判定——此前这里"只看 credential_ref 存在就标 Configured"
                // 会导致存储里是空值却显示"已配置"(假阳性 → 401)。
                if model.credential_ref.is_none() {
                    result.skipped_count += 1;
                    skipped_model_indices.insert(model_index);
                }
                model.clear_plaintext_key();
                continue;
            }

            // A record that DECLARES keyless auth must not gain a stored
            // credential: migrating its plaintext residue would recreate
            // the declared+configured dual state the GUI's intercept and
            // the CLI's keyless edit exist to dismantle — the declaration
            // wins (round-51 review). The residue is dropped with the file
            // sanitize and the record's configured state is cleared while
            // an existing tracked `credential_ref` is preserved, so the
            // explicit clear lane can still delete the retained keyring
            // entry; that entry is NOT deleted here — on the load path a
            // delete cannot be ordered after a commit (the same benign-
            // orphan direction as `deferred_search_deletes`), and the
            // read-side guards keep it inert meanwhile.
            if model.declares_keyless_auth() {
                model.mark_keyless_residue_missing();
                result.skipped_count += 1;
                skipped_model_indices.insert(model_index);
                result.settings_sanitized = true;
                continue;
            }

            let reference = model
                .validated_credential_reference()
                .unwrap_or_else(|| CredentialReference::for_model(&model.id));
            match store.set(&reference, &key) {
                Ok(()) => {
                    model.mark_configured(reference);
                    result.migrated_count += 1;
                    result.settings_sanitized = true;
                }
                Err(err) => {
                    if result.first_error_kind.is_none() {
                        result.first_error_kind = Some(err.kind());
                    }
                    eprintln!(
                        "[pinvou3-app] credential migration failed for model {}: {}",
                        model.id,
                        err.user_message()
                    );
                    model.credential_state = CredentialState::Unavailable;
                    model.has_secret = false;
                    result.failed_model_ids.push(model.id.clone());
                }
            }
        }

        if let Some(key) = self
            .advanced
            .custom_api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(ToString::to_string)
        {
            let model_index = self
                .advanced
                .active_model_id
                .as_deref()
                .and_then(|id| self.advanced.saved_models.iter().position(|m| m.id == id))
                .or_else(|| (!self.advanced.saved_models.is_empty()).then_some(0));
            if let Some(index) = model_index {
                let model = &mut self.advanced.saved_models[index];
                if model.declares_keyless_auth() {
                    // The profile-level legacy credential obeys the same
                    // declaration-wins rule as the per-model plaintext
                    // field (round-51 review): no keyring write and no
                    // configured stamp for a declared-keyless target, drop
                    // the plaintext field with the sanitize, and keep any
                    // tracked reference so explicit clear can delete it.
                    model.mark_keyless_residue_missing();
                    // One skip per model: when the profile target is the
                    // same model the per-model loop already counted (an
                    // empty ref-less model, or a keyless residue), adding
                    // a second count here double-counted it (round-51
                    // review).
                    if !skipped_model_indices.contains(&index) {
                        result.skipped_count += 1;
                    }
                    result.settings_sanitized = true;
                    self.advanced.custom_api_key = None;
                } else {
                    let reference = model
                        .validated_credential_reference()
                        .unwrap_or_else(|| CredentialReference::for_model(&model.id));
                    match store.set(&reference, &key) {
                        Ok(()) => {
                            model.mark_configured(reference);
                            result.migrated_count += 1;
                            result.settings_sanitized = true;
                            self.advanced.custom_api_key = None;
                        }
                        Err(err) => {
                            if result.first_error_kind.is_none() {
                                result.first_error_kind = Some(err.kind());
                            }
                            eprintln!(
                                "[pinvou3-app] custom_api_key migration failed for model {}: {}",
                                model.id,
                                err.user_message()
                            );
                            model.credential_state = CredentialState::Unavailable;
                            result.failed_model_ids.push(model.id.clone());
                        }
                    }
                }
            }
        } else {
            self.advanced.custom_api_key = None;
        }

        if self.search.promote_legacy_api_key() {
            result.settings_sanitized = true;
        } else if self.search.api_key.is_some() {
            self.search.api_key = None;
        }

        for (provider, credential) in &mut self.search.credentials {
            let action = credential.credential_action.unwrap_or_else(|| {
                if credential.api_key.trim().is_empty() {
                    CredentialEditAction::KeepExisting
                } else {
                    CredentialEditAction::Replace
                }
            });
            match action {
                CredentialEditAction::KeepExisting => {
                    // keep_existing:不盲改 credential_state,留给 refresh 真实回读判定。
                    credential.clear_plaintext_key();
                }
                CredentialEditAction::Replace => {
                    let key = credential.api_key.trim().to_string();
                    if key.is_empty() {
                        credential.mark_missing();
                        result.settings_sanitized = true;
                    } else {
                        // The STORED pointer is authoritative (round-51
                        // review, aligned with the CLI's Replace lane and
                        // `models edit`): a legacy record's live secret sits
                        // at the slot its `credential_ref` names.
                        let reference = credential.replace_reference(*provider);
                        match store.set(&reference, &key) {
                            Ok(()) => {
                                credential.mark_configured(reference);
                                result.migrated_count += 1;
                                result.settings_sanitized = true;
                            }
                            Err(err) => {
                                if result.first_error_kind.is_none() {
                                    result.first_error_kind = Some(err.kind());
                                }
                                eprintln!(
                                    "[pinvou3-app] search credential migration failed for {}: {}",
                                    provider.as_str(),
                                    err.user_message()
                                );
                                credential.mark_unavailable();
                                result
                                    .failed_search_providers
                                    .push(provider.as_str().to_string());
                            }
                        }
                    }
                }
                CredentialEditAction::Delete => {
                    // The keyring delete is DEFERRED, not run here: this method
                    // executes inside `UserPrefs::update_transaction` closures
                    // (via `prepare_prefs_for_save`; it also runs transaction-free
                    // on load, where the caller drops the deferral), so deleting
                    // before the commit would leave the provider
                    // configured-but-secretless when a later step of the same
                    // transaction fails and the save aborts. The caller must
                    // delete the captured reference only after its save
                    // committed — via `update_transaction_with_post_commit`, so
                    // the delete still runs inside the prefs-lock critical
                    // section and cannot interleave after a concurrent
                    // replacement of the same deterministic reference — where a
                    // failure merely orphans the credential (the benign
                    // direction — the reference is deterministic per provider,
                    // so a re-set overwrites the orphan).
                    if let Some(reference) = credential.stored_reference(*provider).or_else(|| {
                        provider
                            .supports_api_key()
                            .then(|| provider.credential_reference())
                    }) {
                        result.deferred_search_deletes.push(reference);
                    }
                    credential.mark_missing();
                    result.settings_sanitized = true;
                }
            }
        }

        result
    }

    pub fn sanitize_plaintext_api_keys(&mut self) {
        // 只清空内存里的明文 key 字段。credential_state / has_secret 的权威判定
        // 交给 `refresh_credential_states_with_store`(它真实回读存储校验非空)。
        // 此前这里会"只看 credential_ref 存在就把 Missing 盲改回 Configured",
        // 导致 refresh 刚校准出的 Missing 被覆盖 → 假阳性(Keychain 存空值却显示
        // "已配置") → 云端调用拿空 key → 401。
        self.search.api_key = None;
        for credential in self.search.credentials.values_mut() {
            credential.clear_plaintext_key();
        }
        self.advanced.custom_api_key = None;
        for model in &mut self.advanced.saved_models {
            model.clear_plaintext_key();
        }
    }

    /// Adopt the credential-reference metadata a persisting load migrated for
    /// models this snapshot still shows keyless.
    ///
    /// The read-only validation snapshots (`load_for_validation*`) strip the
    /// legacy plaintext model key WITHOUT migrating it — they never touch a
    /// credential store. The windowless host's boot load (`UserPrefs::load`)
    /// DOES migrate the same key (`migrate_plaintext_api_keys_with_store`):
    /// the key moves into the store and the model record gains a
    /// `credential_ref` plus its calibrated state. A lane that must run with
    /// the validated preflight snapshot as its prefs (the memory-organize and
    /// scheduled organize lanes) used to replace the host's preferences
    /// wholesale and thereby DISCARD that freshly minted reference — the
    /// model resolved keyless on the first run after a legacy inline key
    /// (empty bearer; no usable authentication without an environment
    /// override), healing only on later runs once the migrated reference had
    /// been persisted to disk.
    ///
    /// For every saved model id present in both snapshots: when this
    /// snapshot's record has no credential reference and `migrated`'s does,
    /// adopt the migrated `credential_ref`, `credential_state`, and
    /// `has_secret` verbatim. Records that already carry a reference (the
    /// already-migrated-on-disk shape) are left untouched, so the call is a
    /// no-op on second and later runs — and the resolved model is the SAME
    /// model the preflight validated, only with the credential metadata the
    /// host's own load produced for it.
    pub fn adopt_migrated_model_credential_metadata(&mut self, migrated: &UserPrefs) {
        for model in &mut self.advanced.saved_models {
            if model.credential_ref.is_some() {
                continue;
            }
            let Some(migrated_model) = migrated
                .advanced
                .saved_models
                .iter()
                .find(|candidate| candidate.id == model.id)
            else {
                continue;
            };
            let Some(reference) = migrated_model.credential_ref.clone() else {
                continue;
            };
            model.credential_ref = Some(reference);
            model.credential_state = migrated_model.credential_state;
            model.has_secret = migrated_model.has_secret;
        }
    }

    pub fn refresh_credential_states_with_store(&mut self, store: &dyn CredentialStore) {
        let env_override = std::env::var(MODEL_API_KEY_ENV_OVERRIDE)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        for model in &mut self.advanced.saved_models {
            // Keyless parity (round-5 review): a record that declares the
            // endpoint keyless reads NO credential — the refresh must not
            // stamp `EnvOverride` (the override variable is never consulted
            // for a declared route: `bridge::api_key` short-circuits before
            // the env read) nor probe the store for a residual reference.
            // The record's own persisted state is exactly what the keyless
            // display helper renders downstream, so leave it untouched.
            if model.declares_keyless_auth() {
                continue;
            }
            if env_override {
                model.credential_state = CredentialState::EnvOverride;
                model.has_secret = model.validated_credential_reference().is_some();
                model.clear_plaintext_key();
                continue;
            }
            let Some(reference) = model.validated_credential_reference() else {
                model.credential_ref = None;
                model.mark_missing();
                continue;
            };
            match store.get(&reference) {
                Ok(Some(value)) if !value.trim().is_empty() => model.mark_configured(reference),
                // Round-51 review: a miss against an unreachable OS keyring
                // (the file-fallback active) must not read as `missing` —
                // the honest state is `unavailable`, the same doctrine the
                // value lanes' `os_keyring_unreachable` re-classification
                // applies (a script acting on a false `missing`/
                // `has_secret: false` might overwrite a key the store still
                // holds).
                Ok(_) if store.os_keyring_unreachable(&reference) => model.mark_unavailable(),
                Ok(_) => model.mark_missing(),
                Err(_) => model.mark_unavailable(),
            }
        }

        for (provider, credential) in &mut self.search.credentials {
            if provider.env_key_names().iter().any(|name| {
                std::env::var(name)
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
            }) {
                credential.credential_state = CredentialState::EnvOverride;
                credential.has_secret = credential.stored_reference(*provider).is_some();
                credential.clear_plaintext_key();
                continue;
            }
            let Some(reference) = credential.stored_reference(*provider) else {
                credential.credential_ref = None;
                credential.mark_missing();
                continue;
            };
            match store.get(&reference) {
                Ok(Some(value)) if !value.trim().is_empty() => {
                    credential.mark_configured(reference)
                }
                // Round-51 review: same unreachable-keyring honesty as
                // the models loop above.
                Ok(_) if store.os_keyring_unreachable(&reference) => credential.mark_unavailable(),
                Ok(_) => credential.mark_missing(),
                Err(_) => credential.mark_unavailable(),
            }
        }
    }

    /// 当前全局激活模型:`active_model_id` 指向的那条,失效则回退列表首条。
    /// load 后 `saved_models` 必非空(migrate 保证),故正常返回 Some。
    pub fn active_model(&self) -> Option<&SavedModel> {
        if let Some(id) = &self.advanced.active_model_id {
            if let Some(m) = self.advanced.saved_models.iter().find(|m| &m.id == id) {
                return Some(m);
            }
        }
        self.advanced.saved_models.first()
    }

    /// 按 id 查模型(session per-model 解析用)。
    pub fn model_by_id(&self, id: &str) -> Option<&SavedModel> {
        self.advanced.saved_models.iter().find(|m| m.id == id)
    }

    /// 增或改(按 id)一条模型。返回实际保留的记录 id。
    ///
    /// Collision semantics: matching incoming id updates in place (the record
    /// the user explicitly chose); otherwise a normalized identity match with
    /// another record's id is an `Err` conflict (a fresh Add must never replace
    /// a record the user did not select). Shares the frontend `modelDuplicationKeys`
    /// contract: endpoint key `canonical_url_key` (official DeepSeek non-beta
    /// origin/`/v1` fold to origin while `/beta` folds to its own canonical key as
    /// a separate strict-tool wire surface; official OpenAI origin/`:443`/`/v1`
    /// fold; other hosts preserve path); model equality by exact bytes across
    /// presets, `canonical_model_id` fold when both are `local_vllm`, or
    /// `ollama_canonical_name` fold when both name explicit `:11434` Ollama
    /// endpoints; and `effective_route` is part of identity because one gateway
    /// can serve the same model over two protocols at one base URL. Same rule as
    /// `resolve_model_identity` and `destination_conflicts`.
    pub fn upsert_model(&mut self, mut m: SavedModel) -> Result<String, String> {
        m.normalize_record();
        if let Some(existing) = self.advanced.saved_models.iter_mut().find(|x| x.id == m.id) {
            let id = m.id.clone();
            // Round-36 review (J P2-1, round three): an explicit update of an
            // existing id converts the record to USER-owned configuration —
            // synthesis provenance must not survive it. Clone-based editors
            // (the CLI edit path carries the row's flag through) otherwise
            // leave a user-edited row replaceable by a later matching Add.
            // The GUI rebuilds the row from the payload (flag defaults to
            // false), so this only fires for carried provenance.
            m.first_run_synthesized = false;
            *existing = m;
            return Ok(id);
        }
        if self
            .advanced
            .saved_models
            .iter()
            .any(|x| m.same_identity_slot_as(x))
        {
            return Err(format!(
                "a model with the same name and endpoint already exists: {} at {}",
                m.model, m.base_url
            ));
        }
        let id = m.id.clone();
        self.advanced.saved_models.push(m);
        Ok(id)
    }

    /// 删一条模型;若删的是当前 active,回退到列表首条。
    pub fn remove_model(&mut self, id: &str) {
        self.advanced.saved_models.retain(|m| m.id != id);
        if self.advanced.active_model_id.as_deref() == Some(id) {
            self.advanced.active_model_id =
                self.advanced.saved_models.first().map(|m| m.id.clone());
        }
    }

    /// 合成默认行的引入语义（round-36 review zhuowp P2-3）：全新安装经
    /// `migrate_models` 合成的 stock 首运行行（id 固定 `"default"`、无凭据
    /// 签名）不是用户的权威选择——解析命中它的 add **替换**该行（行被移除、
    /// active 迁出），而不是按幂等报告 stock id 或按占用冲突拒绝。任何带
    /// 凭据/非缺省凭据状态的 `"default"` 行都是权威数据，不受影响。返回是
    /// 否移除了该行。
    pub fn remove_synthesized_default_row(&mut self, id: &str) -> bool {
        if id != "default" {
            return false;
        }
        let Some(idx) = self
            .advanced
            .saved_models
            .iter()
            .position(|model| model.id == id && model.first_run_synthesized)
        else {
            // Round-36 review (J+zhuowp P2-1, round two): absence of a
            // credential is NOT synthesis evidence — a persisted keyless
            // stock-identity row the user renamed/limits-edited is
            // authoritative. Only migration provenance (the
            // first_run_synthesized flag set by migrate_models) marks the
            // replaceable stock row.
            return false;
        };
        self.advanced.saved_models.remove(idx);
        if self.advanced.active_model_id.as_deref() == Some(id) {
            self.advanced.active_model_id = None;
        }
        true
    }

    /// Identity resolution: returns an existing record id with this record's
    /// normalized identity (when one exists), else this record's own id. Used by
    /// `save_model` callers before credential handling so the credential arm
    /// treats a retained record as `old` (keep-existing preserves that record's
    /// key instead of degrading to Missing). Same contract as `upsert_model`,
    /// `identity_ids_conflict`, and frontend `modelDuplicationKeys`: canonical
    /// endpoint key, equal effective route, and exact / local-family / Ollama
    /// endpoint model lanes.
    pub fn resolve_model_identity(
        &self,
        model: &str,
        preset: ModelPreset,
        base_url: &str,
        route: Option<&str>,
    ) -> Option<String> {
        // The effective WIRE route is part of the identity (review P2;
        // preset-derived since r10): a gateway can serve the same model at
        // the same base URL under Chat and Responses wires, and both custom
        // presets leave endpoint_mode empty, so the route derives from
        // endpoint_mode else the preset. The id comparison is the round-35
        // dual line: exact bytes across forms, lane fold within the local
        // family. This gate receives the incoming edit as loose fields, so
        // it calls the shared slot predicate directly; a `None` route still
        // means the empty (Chat) key. The stored row's route rides the
        // predicate's deferred argument, so rows the id gate rejects never
        // pay an effective_route walk.
        let incoming = IdentityKey {
            model,
            preset,
            base_url,
        };
        self.advanced
            .saved_models
            .iter()
            .find(|x| {
                same_identity_slot(
                    &incoming,
                    &IdentityKey {
                        model: &x.model,
                        preset: x.preset,
                        base_url: &x.base_url,
                    },
                    || route.unwrap_or("").to_string(),
                    || x.effective_route(),
                )
            })
            .map(|x| x.id.clone())
    }

    /// 终态目的地冲突检查（review P2；round-36 改为引入语义）：排除
    /// exclude_id 后，**本次编辑是否引入新的身份冲突**——proposed 身份与
    /// 某条既有记录同槽，而 old 身份与该记录不同槽。legacy 重复对的未变
    /// 身份编辑照常放行（对 x 的同槽关系 old/new 相同，不构成引入）；
    /// 规范化线与 resolve_model_identity/upsert 同一契约。
    /// Round-36 review (J P2 + zhuowp P2, round eight): does `record`'s
    /// identity already belong to ANOTHER surviving row? The Add-side
    /// pre-check for the stock-conversion arm — the conversion retains the
    /// stock id, which can exact-match a surviving cross-family spelling
    /// (Local folded vs custom literal) that upsert_model would refuse only
    /// AFTER the credential write. Callers check BEFORE any side effect so
    /// a refused conversion is a total no-op.
    pub fn identity_occupied(&self, exclude_id: &str, record: &SavedModel) -> bool {
        self.advanced
            .saved_models
            .iter()
            .any(|x| x.id != exclude_id && record.same_identity_slot_as(x))
    }

    pub fn destination_conflicts(
        &self,
        exclude_id: &str,
        old_record: &SavedModel,
        new_record: &SavedModel,
    ) -> bool {
        // Round-36 review (zhuowp P2): the edit blocks only when it
        // INTRODUCES a conflict — the proposed identity collides with
        // another record that the OLD identity did not. Comparing old and
        // proposed against every other id separately keeps ordinary edits
        // to legacy duplicates proceeding (their conflict relation is
        // identical), while a lane switch that lands on a third record's
        // identity is refused instead of silently persisting two
        // conflicting rows.
        // The slot relation itself is the shared definition
        // (`SavedModel::same_identity_slot_as`); what stays specific to
        // this gate is the INTRODUCES semantics: the proposed identity must
        // collide with a row the OLD identity did not collide with.
        self.advanced.saved_models.iter().any(|x| {
            x.id != exclude_id
                && !old_record.same_identity_slot_as(x)
                && new_record.same_identity_slot_as(x)
        })
    }

    /// 归一化一条模型记录（upsert 与凭据解析的调用方共用）：别名/提供方
    /// 元数据/路由限额。save pass 的整列表归一走 normalize_saved_model_metadata。
    pub fn normalize_model_record(&self, m: &mut SavedModel) {
        m.normalize_record();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::credential_store::MemoryCredentialStore;
    use crate::platform::paths::tests::ENV_LOCK;
    use crate::platform::prefs::model::{canonical_model_id, canonical_url_key};
    use crate::platform::test_support::with_temp_home;

    /// Keyring stand-in shared by the fallback-miss pins below: `get` always
    /// misses and the keyring reports itself unreachable, so the refresh must
    /// classify the miss as `Unavailable` (never `Missing`) on both the
    /// models loop and the search loop.
    struct FallbackStore;
    impl crate::platform::credential_store::CredentialStore for FallbackStore {
        fn get(
            &self,
            _reference: &crate::platform::credential_store::CredentialReference,
        ) -> Result<Option<String>, crate::platform::credential_store::CredentialError> {
            Ok(None)
        }
        fn set(
            &self,
            _reference: &crate::platform::credential_store::CredentialReference,
            _value: &str,
        ) -> Result<(), crate::platform::credential_store::CredentialError> {
            Err(crate::platform::credential_store::CredentialError::new(
                "not used by the refresh",
            ))
        }
        fn delete(
            &self,
            _reference: &crate::platform::credential_store::CredentialReference,
        ) -> Result<(), crate::platform::credential_store::CredentialError> {
            Err(crate::platform::credential_store::CredentialError::new(
                "not used by the refresh",
            ))
        }
        fn os_keyring_unreachable(
            &self,
            _reference: &crate::platform::credential_store::CredentialReference,
        ) -> bool {
            true
        }
    }

    /// The settings lock file must be owner-only (0600): the lock file is
    /// never deleted, and flock needs only READ permission, so a 0644
    /// leftover would let any local account hold the settings write lock on
    /// a shared home. A pre-existing 0644 file (an older build's leftover)
    /// must be re-tightened by BOTH acquirers on their next open.
    #[cfg(unix)]
    #[test]
    fn settings_lock_file_tightens_a_preexisting_0644_file_to_0600() {
        use std::os::unix::fs::PermissionsExt as _;

        with_temp_home("prefs-settings-lock-mode", || {
            let lock_path =
                crate::platform::paths::settings_path().with_file_name("settings.json.lock");
            std::fs::write(&lock_path, b"").expect("seed a pre-existing lock file");
            std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644))
                .expect("loosen the seeded lock file to 0644");

            {
                let _lock = lock_settings_file().expect("acquire the settings file lock");
                assert_eq!(
                    std::fs::metadata(&lock_path)
                        .expect("lock file metadata")
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600,
                    "the blocking acquirer must tighten a pre-existing 0644 lock file to 0600"
                );
            }

            {
                let _lock = try_lock_settings_file_bounded()
                    .expect("the bounded acquirer must not error")
                    .expect("an uncontended lock must be acquired within the bound");
                assert_eq!(
                    std::fs::metadata(&lock_path)
                        .expect("lock file metadata")
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600,
                    "the bounded acquirer must tighten a pre-existing 0644 lock file to 0600"
                );
            }
        });
    }

    #[test]
    fn saved_model_alias_is_backward_compatible_and_normalized() {
        let legacy: SavedModel = serde_json::from_value(serde_json::json!({
            "id": "legacy-cloud",
            "name": "Legacy cloud",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com"
        }))
        .expect("deserialize legacy model without alias");
        assert!(legacy.alias.is_none());

        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            alias: Some("  Daily assistant  ".to_string()),
            ..legacy.clone()
        });
        assert_eq!(
            prefs.model_by_id("legacy-cloud").unwrap().alias.as_deref(),
            Some("Daily assistant")
        );

        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            alias: Some("   ".to_string()),
            ..legacy
        });
        assert!(prefs.model_by_id("legacy-cloud").unwrap().alias.is_none());
    }

    #[test]
    fn local_model_alias_is_cleared_by_upsert_and_normalization() {
        let local = SavedModel {
            auth_mode: None,
            id: "local-model".into(),
            name: "Local model".into(),
            alias: Some("Must not persist".into()),
            preset: ModelPreset::LocalVllm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "qwen36_35b_256k".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();

        let _ = prefs.upsert_model(local);
        assert!(prefs.model_by_id("local-model").unwrap().alias.is_none());

        prefs.advanced.saved_models[0].alias = Some("Legacy local alias".into());
        prefs.normalize_saved_model_metadata();
        assert!(prefs.model_by_id("local-model").unwrap().alias.is_none());
        assert!(!serde_json::to_string(&prefs).unwrap().contains("alias"));
    }

    fn saved_record(id: &str, model: &str, base_url: &str) -> SavedModel {
        SavedModel {
            auth_mode: None,
            id: id.into(),
            name: format!("{id} name"),
            alias: None,
            preset: ModelPreset::LocalVllm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: model.into(),
            base_url: base_url.into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        }
    }

    /// Occupied-identity conflict (review P2): a fresh record id whose
    /// canonical (normalized) identity already exists must be REJECTED, not
    /// reconciled onto the stored record and not appended as a twin — a
    /// caller with a stale list must surface "already exists" (or resolve
    /// the identity first, as the GUI/CLI save paths do) instead of
    /// replacing a record the user did not select. Covers the
    /// degraded-first-read window where the form allocates a new id without
    /// authoritative identity evidence.
    #[test]
    fn upsert_rejects_a_fresh_id_whose_identity_already_exists() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        // A record whose stored spelling is the NOT-yet-canonical "/v1/"
        // (pre-normalization write); the incoming form URL is the raw
        // "/v1//chat/completions" that normalizes to "/v1" — the stored
        // record must be found through the same strip.
        let _ = prefs.upsert_model(saved_record(
            "origin",
            "glm-5",
            "https://api.example.com/v1/",
        ));

        let error = prefs
            .upsert_model(saved_record(
                "fresh-id",
                "glm-5",
                "https://api.example.com/v1//chat/completions",
            ))
            .expect_err("an occupied identity must conflict");

        assert!(
            error.contains("already exists"),
            "the error must name the conflict: {error}"
        );
        assert_eq!(prefs.advanced.saved_models.len(), 1, "no twin appended");
        let kept = prefs.model_by_id("origin").expect("existing id kept");
        assert_eq!(kept.name, "origin name", "stored record untouched");
        // The append arm normalized the stored spelling at push time (the
        // trim the suffix strip runs); the CONFLICT upsert must not have
        // touched either the fields or the identity — that is what this
        // test pins.
        assert_eq!(kept.base_url, "https://api.example.com/v1");
    }

    /// Canonical-fold parity with the frontend key (review P2): host-case
    /// variants and one trailing `:latest` are the SAME identity at the
    /// locked write boundary, exactly as modelDuplicationKey folds them —
    /// a fresh id landing on one conflicts; a genuinely different
    /// canonical identity appends.
    #[test]
    fn upsert_folds_canonical_equivalents_consistently() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let _ = prefs.upsert_model(saved_record("stored", "glm-5", "https://EXAMPLE.test/v1"));

        // Host-case variant: one frontend key, so one native identity.
        let error = prefs
            .upsert_model(saved_record("fresh-1", "glm-5", "https://example.test/v1"))
            .expect_err("host case folds to one identity");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(prefs.advanced.saved_models.len(), 1, "host case folds");

        // One trailing :latest on the model folds...
        let error = prefs
            .upsert_model(saved_record(
                "fresh-2",
                "glm-5:latest",
                "https://example.test/v1",
            ))
            .expect_err(":latest folds to one identity");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(prefs.advanced.saved_models.len(), 1, ":latest folds");
        // ...but the SAME id still updates in place through the fold.
        let _ = prefs.upsert_model(saved_record(
            "stored",
            "glm-5:latest",
            "https://example.test/v1",
        ));
        assert_eq!(prefs.model_by_id("stored").unwrap().model, "glm-5:latest");

        // A different tag or a deeper :latest is a different identity.
        let _ = prefs.upsert_model(saved_record(
            "fresh-3",
            "glm-5:v1",
            "https://example.test/v1",
        ));
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "a different tag is a different identity"
        );
        let _ = prefs.upsert_model(saved_record(
            "fresh-4",
            "glm-5:latest:latest",
            "https://example.test/v1",
        ));
        assert_eq!(
            prefs.advanced.saved_models.len(),
            3,
            "a deeper :latest never folds"
        );
    }

    /// Round-16（zhuowp P2）：OpenAI 官方目录条目折为 Responses 线。落库
    /// 官方 `gpt-6.1-sol` 条目后，经自定义 Responses 表单提交的同目的地
    /// 必须被解析/持久化判为同一身份——引擎对两侧已同样改派 Responses 线
    /// （bridge uses_responses_wire），不折的话同一线会落成两行。真不同
    /// 配置线保持互异：同 id/URL 的显式 Chat 配置、官方主机上的非 GPT id、
    /// 聚合主机上的 GPT id 各自保持 Chat 身份。
    #[test]
    fn official_openai_entry_shares_one_identity_with_the_responses_form() {
        let mut prefs = UserPrefs {
            advanced: Default::default(),
            ..Default::default()
        };
        let mut official = saved_record("off1", "gpt-6.1-sol", "https://api.openai.com/v1");
        official.preset = ModelPreset::Openai;
        official.vendor = Some("openai".into());
        assert_eq!(
            official.effective_route(),
            "openai_responses",
            "the official catalog entry folds to the Responses wire"
        );
        prefs
            .upsert_model(official)
            .expect("the official catalog entry lands");

        // The custom Responses form's record for the SAME destination folds
        // to the same wire and must resolve onto the saved entry, then be
        // refused as a second row for one wire.
        let mut responses_form = saved_record("resp1", "gpt-6.1-sol", "https://api.openai.com/v1");
        responses_form.preset = ModelPreset::OpenaiResponses;
        assert_eq!(responses_form.effective_route(), "openai_responses");
        assert_eq!(
            prefs
                .resolve_model_identity(
                    &responses_form.model,
                    responses_form.preset,
                    &responses_form.base_url,
                    Some(&responses_form.effective_route()),
                )
                .as_deref(),
            Some("off1"),
            "the same destination through the custom Responses form resolves onto the official entry"
        );
        prefs
            .upsert_model(responses_form)
            .expect_err("a second row for the same Responses destination is refused");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            1,
            "the official entry and the Responses-form twin stay one record"
        );

        // A genuinely different configured wire stays distinct: the explicit
        // Chat configuration of the same id/URL rides the Chat wire, so it
        // resolves onto neither the saved Responses row nor anything else —
        // but its identity spelling converges to the empty key
        // (round-16b follow-up, Jensen+zhuowp P2): an explicit Chat record
        // and an implicit Chat record for the same destination are ONE
        // configuration, and the native dedup must refuse the second row
        // instead of admitting two selectable rows for one wire.
        let mut chat_explicit = saved_record("chat1", "gpt-6.1-sol", "https://api.openai.com/v1");
        chat_explicit.preset = ModelPreset::Openai;
        chat_explicit.endpoint_mode = Some("chat".into());
        assert_eq!(chat_explicit.effective_route(), "");
        let implicit_chat = saved_record("chat2", "gpt-6.1-sol", "https://api.openai.com/v1");
        assert_eq!(
            chat_explicit.effective_route(),
            implicit_chat.effective_route(),
            "explicit and implicit Chat fold to one identity spelling"
        );
        assert!(
            prefs
                .resolve_model_identity(
                    &chat_explicit.model,
                    chat_explicit.preset,
                    &chat_explicit.base_url,
                    Some(&chat_explicit.effective_route()),
                )
                .is_none(),
            "the explicit Chat configuration is a distinct identity from the saved Responses row"
        );
        prefs
            .upsert_model(implicit_chat)
            .expect("the implicit Chat record lands");
        prefs
            .upsert_model(chat_explicit)
            .expect_err("the explicit Chat spelling of the same Chat destination is refused");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "the explicit Chat spelling folds onto the implicit Chat row (one record per wire)"
        );

        // Non-GPT ids at the official host keep the Chat identity (the arm
        // gates on the catalog Responses prefix set).
        let mut embed = saved_record(
            "embed1",
            "text-embedding-3-large",
            "https://api.openai.com/v1",
        );
        embed.preset = ModelPreset::Openai;
        embed.vendor = Some("openai".into());
        assert_eq!(
            embed.effective_route(),
            "",
            "a non-GPT id at the official host keeps the Chat wire"
        );

        // Hand-edited openai records at an aggregator keep the Chat wire.
        let mut relay = saved_record("relay1", "gpt-6.1-sol", "https://relay.example.com/v1");
        relay.preset = ModelPreset::Openai;
        assert_eq!(
            relay.effective_route(),
            "",
            "an aggregator host keeps the Chat wire"
        );

        // The fold is conditioned on the ACTUAL selected wire (Jensen
        // 14:39Z P2): the Anthropic preset's dispatch is preset-owned —
        // provider() returns the native Messages route without reading
        // endpoint_mode — so a Messages record carrying a retained `chat`
        // spelling folds to the Messages key (shared with its no-mode
        // Anthropic sibling), never to the empty Chat key it would
        // otherwise collide with.
        let mut claude_chat =
            saved_record("claude1", "claude-opus-5-5", "https://relay.example/v1");
        claude_chat.preset = ModelPreset::Anthropic;
        claude_chat.endpoint_mode = Some("chat".into());
        assert_eq!(
            claude_chat.effective_route(),
            "anthropic_messages",
            "a retained Chat spelling on the Anthropic preset folds to the wire it actually rides"
        );
        assert_ne!(
            claude_chat.effective_route(),
            "",
            "the Messages identity stays distinct from a genuine Chat configuration"
        );
        let mut claude_plain =
            saved_record("claude2", "claude-opus-5-5", "https://relay.example/v1");
        claude_plain.preset = ModelPreset::Anthropic;
        assert_eq!(
            claude_chat.effective_route(),
            claude_plain.effective_route(),
            "the spelling-retaining record and its no-mode sibling are one configuration"
        );

        // VENDOR-BEFORE-PRESET (Jensen 15:16Z P2): `Bridge::provider()`
        // resolves the saved vendor before its preset match, so the fold
        // must too — the preset alone false-merges both directions.
        let mut vendor_anthropic = saved_record("va1", "shared-model", "https://relay.example/v1");
        vendor_anthropic.preset = ModelPreset::OpenaiCompatible;
        vendor_anthropic.vendor = Some("anthropic".into());
        vendor_anthropic.endpoint_mode = Some("chat".into());
        assert_eq!(
            vendor_anthropic.effective_route(),
            "anthropic_messages",
            "a vendor that maps to the anthropic provider rides Messages regardless of the preset"
        );
        assert_ne!(
            vendor_anthropic.effective_route(),
            "",
            "it must not collide with a genuine Chat record at the same gateway/model"
        );
        let mut vendor_openai_on_anthropic =
            saved_record("va2", "shared-model", "https://relay.example/v1");
        vendor_openai_on_anthropic.preset = ModelPreset::Anthropic;
        vendor_openai_on_anthropic.vendor = Some("openai".into());
        vendor_openai_on_anthropic.endpoint_mode = Some("chat".into());
        assert_eq!(
            vendor_openai_on_anthropic.effective_route(),
            "",
            "vendor selects OpenAI and the explicit mode suppresses Responses: the Chat key"
        );
        let mut vendorless_anthropic_plain =
            saved_record("va3", "claude-opus-5-5", "https://relay.example/v1");
        vendorless_anthropic_plain.preset = ModelPreset::Anthropic;
        assert_ne!(
            vendor_openai_on_anthropic.effective_route(),
            vendorless_anthropic_plain.effective_route(),
            "the reverse pair keeps distinct keys (vendor-selected Chat vs the vendorless Anthropic Messages sibling)"
        );
    }

    /// RECOGNIZED-VENDORS-ONLY（Jensen 16:18Z P2）：dispatch 把识别表外的
    /// vendor 映射为 `None` 并继续 preset 匹配——未知中继戳（如
    /// `relay-team`）在 Anthropic preset 上运行时仍走原生 Messages。身份
    /// 若把任意非空 vendor 一律记为空 Chat 键，就会错记该记录的实际线，
    /// 并在同 (model, base_url) 上与无 vendor 的 Chat 兄弟假性相撞。
    /// 未识别的 vendor 元数据必须走与 dispatch 相同的 preset 回退；
    /// 识别集（而非"非空即映射"）是判定门槛。
    #[test]
    fn effective_route_lets_unrecognized_vendors_fall_back_to_the_preset() {
        // The thread witness: {preset: anthropic, vendor: "relay-team",
        // endpoint_mode: "chat"} rides native Messages (vendor → None →
        // preset match), so the identity books the Messages key.
        let mut relay_chat = saved_record("relay1", "shared-model", "https://relay.example/v1");
        relay_chat.preset = ModelPreset::Anthropic;
        relay_chat.vendor = Some("relay-team".into());
        relay_chat.endpoint_mode = Some("chat".into());
        assert_eq!(
            relay_chat.effective_route(),
            "anthropic_messages",
            "an unrecognized vendor takes the preset fallback the dispatch takes"
        );

        // The false-collision witness: a vendorless openai_compatible Chat
        // record at the same (model, base_url) keeps the empty Chat key and
        // no longer meets the relay record's identity.
        let mut vendorless_chat = saved_record("chat1", "shared-model", "https://relay.example/v1");
        vendorless_chat.preset = ModelPreset::OpenaiCompatible;
        assert_ne!(
            relay_chat.effective_route(),
            vendorless_chat.effective_route(),
            "the unknown-vendor Messages record stays distinct from the vendorless Chat sibling"
        );

        // The fallback is preset-owned: the same stamp on a Chat preset
        // keeps the Chat key (dispatch → preset → Chat wire).
        let mut relay_chat_on_openai =
            saved_record("relay2", "shared-model", "https://relay.example/v1");
        relay_chat_on_openai.preset = ModelPreset::OpenaiCompatible;
        relay_chat_on_openai.vendor = Some("relay-team".into());
        relay_chat_on_openai.endpoint_mode = Some("chat".into());
        assert_eq!(
            relay_chat_on_openai.effective_route(),
            "",
            "an unrecognized vendor on a Chat preset still books the Chat key"
        );

        // A recognized Chat-provider stamp keeps its Chat override (the
        // recognized set, not merely any nonblank string, gates the
        // fallback).
        let mut deepseek_chat = saved_record("ds1", "shared-model", "https://relay.example/v1");
        deepseek_chat.preset = ModelPreset::Anthropic;
        deepseek_chat.vendor = Some("deepseek".into());
        deepseek_chat.endpoint_mode = Some("chat".into());
        assert_eq!(
            deepseek_chat.effective_route(),
            "",
            "a recognized Chat-provider vendor overrides the Anthropic preset exactly like the dispatch"
        );
    }

    /// 隐式臂的 vendor-first 折叠（round-19 JensenChen28 P2）：dispatch
    /// 对 vendor 的解析先于 preset 且与 endpoint_mode 无关，同一记录的
    /// 显式 `chat` 拼写与省略 mode 形式必须收敛为一个身份；识别集外的
    /// 自由元数据保持 preset 回退；官方目录 Responses 改派的 openai
    /// 参与者先于 vendor Chat 默认。
    #[test]
    fn effective_route_folds_the_vendor_in_the_omitted_mode_arm_too() {
        // The flagged gap: vendor-owned Messages on a Chat preset, mode
        // omitted — same identity as its retained-`chat` sibling.
        let mut omitted = saved_record("omitted1", "claude-opus-5-5", "https://relay.example/v1");
        omitted.preset = ModelPreset::OpenaiCompatible;
        omitted.vendor = Some("anthropic".into());
        assert_eq!(
            omitted.effective_route(),
            "anthropic_messages",
            "vendor precedence owns the wire regardless of endpoint_mode"
        );
        let mut explicit = saved_record("explicit1", "claude-opus-5-5", "https://relay.example/v1");
        explicit.preset = ModelPreset::OpenaiCompatible;
        explicit.vendor = Some("anthropic".into());
        explicit.endpoint_mode = Some("chat".into());
        assert_eq!(
            omitted.effective_route(),
            explicit.effective_route(),
            "the explicit and omitted-mode spellings of one vendor-owned record converge"
        );
        // A genuine Chat sibling at the same destination stays distinct.
        let mut genuine = saved_record("genuine1", "claude-opus-5-5", "https://relay.example/v1");
        genuine.preset = ModelPreset::OpenaiCompatible;
        assert_ne!(omitted.effective_route(), genuine.effective_route());
        // Vendor precedence reaches the provider layer (a Chat-provider
        // stamp on the Anthropic preset), but NOT the preset-owned
        // Responses gates: uses_responses_wire runs BEFORE provider() in
        // engine_route_provider.
        let mut chat_on_anthropic = saved_record("ca1", "shared-model", "https://relay.example/v1");
        chat_on_anthropic.preset = ModelPreset::Anthropic;
        chat_on_anthropic.vendor = Some("deepseek".into());
        assert_eq!(
            chat_on_anthropic.effective_route(),
            "",
            "the dispatch maps the deepseek vendor before the preset: Chat"
        );
        // round-19 22:48Z P2-A: the OpenaiResponses preset's gate precedes
        // vendor dispatch (bridge.rs uses_responses_wire) — a claude stamp
        // on it really rides the Responses wire, so the identity books
        // Responses; the genuinely-Messages configuration is its
        // explicit-`chat` sibling.
        let mut responses_on_claude =
            saved_record("ra1", "shared-model", "https://relay.example/v1");
        responses_on_claude.preset = ModelPreset::OpenaiResponses;
        responses_on_claude.vendor = Some("claude".into());
        assert_eq!(
            responses_on_claude.effective_route(),
            "openai_responses",
            "the preset's Responses gate runs before the vendor fold"
        );
        // round-19 22:48Z P2-B: the catalog remap's openai participant is
        // the LITERAL openai stamp (or the Openai preset) — canonical
        // aliases that merely map to the openai provider (qwen and friends)
        // do not qualify and stay Chat.
        let mut alias_on_official =
            saved_record("alias1", "gpt-6.1-sol", "https://api.openai.com/v1");
        alias_on_official.preset = ModelPreset::OpenaiCompatible;
        alias_on_official.vendor = Some("qwen".into());
        assert_eq!(
            alias_on_official.effective_route(),
            "",
            "a mapped alias is not the remap's literal openai participant: Chat"
        );
        // The catalog's openai-vendor Responses remap is preserved, and it
        // beats the vendor's Messages fold when its literal participant
        // (or the Openai preset) fires.
        let mut catalog = saved_record("cat1", "gpt-6.1-sol", "https://api.openai.com/v1");
        catalog.preset = ModelPreset::OpenaiCompatible;
        catalog.vendor = Some("openai".into());
        assert_eq!(catalog.effective_route(), "openai_responses");
        let mut official = saved_record("cat2", "gpt-6.1-sol", "https://api.openai.com/v1");
        official.preset = ModelPreset::Openai;
        official.vendor = Some("openai".into());
        assert_eq!(official.effective_route(), "openai_responses");
        let mut claude_on_openai = saved_record("cat3", "gpt-6.1-sol", "https://api.openai.com/v1");
        claude_on_openai.preset = ModelPreset::Openai;
        claude_on_openai.vendor = Some("claude".into());
        assert_eq!(
            claude_on_openai.effective_route(),
            "openai_responses",
            "the Openai preset's remap runs before the vendor's Messages fold"
        );
    }

    /// effective_route 的 Responses 臂端点矩阵（round-16 zhuowp P2）：URL
    /// 归一与 bridge `is_official_openai_base_url` 逐字同折（trim→剥尾斜杠
    /// →ASCII 小写→剥重复 /v1），vendor 腿大小写不敏感，显式
    /// endpoint_mode 恒优先于一切推导臂。
    #[test]
    fn effective_route_folds_the_official_openai_responses_arm() {
        let mut record = saved_record("r1", "gpt-6.1-sol", "https://api.openai.com/v1");
        record.preset = ModelPreset::Openai;
        assert_eq!(record.effective_route(), "openai_responses");
        record.base_url = "https://api.openai.com/V1/".into();
        assert_eq!(
            record.effective_route(),
            "openai_responses",
            "lowercase runs before the /v1 strip, mirroring the Rust order"
        );
        record.base_url = "  https://API.OPENAI.com/v1  ".into();
        assert_eq!(record.effective_route(), "openai_responses");
        record.base_url = "https://relay.example.com/v1".into();
        assert_eq!(
            record.effective_route(),
            "",
            "an aggregator host keeps the Chat wire"
        );
        record.base_url = "https://api.openai.com/v1".into();
        record.model = "text-embedding-3-large".into();
        assert_eq!(
            record.effective_route(),
            "",
            "a non-GPT id keeps the Chat wire"
        );
        record.model = "gpt-6".into();
        record.preset = ModelPreset::OpenaiCompatible;
        assert_eq!(
            record.effective_route(),
            "",
            "a plain openai_compatible record keeps the Chat wire"
        );
        record.vendor = Some("OpenAI".into());
        assert_eq!(
            record.effective_route(),
            "openai_responses",
            "a vendor-stamped record rides the same fold (engine is_openai_route's second leg)"
        );
        record.vendor = Some("moonshot".into());
        assert_eq!(
            record.effective_route(),
            "",
            "a non-openai vendor keeps the Chat wire"
        );
        record.vendor = Some("openai".into());
        record.endpoint_mode = Some("chat".into());
        assert_eq!(
            record.effective_route(),
            "",
            "an explicit endpoint_mode beats the vendor-stamped arm on the WIRE (J round-16 P3 parity); the identity spelling folds to the empty Chat key (round-16b follow-up, Jensen+zhuowp P2)"
        );
        record.endpoint_mode = None;
        assert_eq!(
            record.effective_route(),
            "openai_responses",
            "clearing the explicit mode restores the vendor-stamped derivation"
        );
        record.endpoint_mode = Some("Anthropic_Messages".into());
        assert_eq!(
            record.effective_route(),
            "",
            "a non-Responses declaration follows the OpenAI vendor's Chat route"
        );
        record.vendor = None;
        record.preset = ModelPreset::Anthropic;
        assert_eq!(
            record.effective_route(),
            "anthropic_messages",
            "the same declaration on an Anthropic preset selects Messages"
        );
    }

    /// 官方 DeepSeek 端点的 provider 优先级（zhuowp 03:29Z P2 +
    /// JensenChen28 03:47Z P2）：`bridge::provider` 的第一臂把官方 base
    /// 的 provider 钉成 deepseek——vendor 元数据被跳过、Responses 重映射
    /// 被压制，带 `vendor = claude` 的 openai_compatible 记录与 Deepseek
    /// preset 记录都跑同一条 DeepSeek Chat 线。身份必须同折到 Chat 空键
    /// （两者此前折叠成 anthropic_messages vs 空=两条可选项指向同一运行
    /// 时路由），且显式 mode 与 OpenaiResponses preset 在此端点同样让位
    /// 于 dispatch 的硬覆盖；非官方主机保持原折叠。
    #[test]
    fn effective_route_converges_the_official_deepseek_endpoint_override() {
        let mut vendor_stamped = saved_record(
            "ds-vendor",
            "deepseek-v4-pro",
            "https://api.deepseek.com/v1",
        );
        vendor_stamped.preset = ModelPreset::OpenaiCompatible;
        vendor_stamped.vendor = Some("claude".into());
        let mut deepseek_preset = saved_record(
            "ds-preset",
            "deepseek-v4-pro",
            "https://api.deepseek.com/v1",
        );
        deepseek_preset.preset = ModelPreset::Deepseek;
        assert_eq!(
            vendor_stamped.effective_route(),
            "",
            "the official base overrides the vendor fold (the dispatch reads deepseek first)"
        );
        assert_eq!(
            deepseek_preset.effective_route(),
            "",
            "the Deepseek preset record keeps the Chat key"
        );
        // The two configuration spellings are ONE runtime route.
        assert_eq!(
            vendor_stamped.effective_route(),
            deepseek_preset.effective_route()
        );

        // The override also beats the Responses gate and an explicit mode:
        // the dispatch suppresses the remap and ignores the mode there.
        let mut responses_at_deepseek =
            saved_record("ds-resp", "gpt-6.1-sol", "https://api.deepseek.com");
        responses_at_deepseek.preset = ModelPreset::OpenaiResponses;
        assert_eq!(
            responses_at_deepseek.effective_route(),
            "",
            "the official DeepSeek override precedes the Responses gate (remap suppressed)"
        );
        vendor_stamped.endpoint_mode = Some("anthropic_messages".into());
        assert_eq!(
            vendor_stamped.effective_route(),
            "",
            "an explicit mode yields to the dispatch override on the official base"
        );
        // Normalization mirrors the moved predicate: trailing slash, /beta
        // and /v1 all fold to the shared Chat route (the route dimension;
        // /beta keeps its own identity KEY since round-11 finding 5 — the
        // surfaces are distinct rows even though both ride Chat).
        vendor_stamped.endpoint_mode = None;
        vendor_stamped.base_url = "https://api.deepseek.com/beta/".into();
        assert_eq!(vendor_stamped.effective_route(), "");
        vendor_stamped.base_url = "https://api.deepseek.com.evil.test/v1".into();
        assert_eq!(
            vendor_stamped.effective_route(),
            "anthropic_messages",
            "an aggregator host keeps the vendor-owned Messages fold"
        );
    }

    /// 作用域化别名（review P2）：custom/云 preset 对精确 ID 定义各自语义
    /// ——注册表代理可同时服务 `x` 与 `x:latest` 两个不同模型，别名折叠
    /// 只属于定义了该等价关系的本地家族（local_vllm 的探测丰富器）。同
    /// preset 的精确 ID 与 `:latest` 字面量后缀必须落成两条记录，且解析
    /// 层不把 custom 的新 Add 折进 custom 的 `:latest` 记录。
    #[test]
    fn custom_presets_keep_exact_ids_distinct_from_latest_suffix() {
        let mut prefs = UserPrefs {
            advanced: Default::default(),
            ..Default::default()
        };
        let mut suffixed = saved_record("custom-b", "glm-5:latest", "https://registry.test/v1");
        suffixed.preset = ModelPreset::OpenaiCompatible;
        let _ = prefs
            .upsert_model(suffixed)
            .expect("the :latest id lands as the only custom record");

        // A custom add of the bare id must NOT fold into the :latest
        // record — it is a distinct configuration for custom gateways.
        let mut incoming = saved_record("custom-a", "glm-5", "https://registry.test/v1");
        incoming.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs
                .resolve_model_identity(
                    &incoming.model,
                    incoming.preset,
                    &incoming.base_url,
                    Some(&incoming.effective_route()),
                )
                .is_none(),
            "a custom bare id must not resolve onto the custom :latest record"
        );
        let _ = prefs
            .upsert_model(incoming)
            .expect("the bare id lands as a distinct custom record");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "custom exact ID and its :latest literal stay distinct"
        );

        // The resolver agrees in the other direction too.
        let mut suffixed_incoming = saved_record(
            "custom-incoming",
            "glm-5:latest",
            "https://registry.test/v1",
        );
        suffixed_incoming.preset = ModelPreset::OpenaiCompatible;
        let hit = prefs.resolve_model_identity(
            &suffixed_incoming.model,
            suffixed_incoming.preset,
            &suffixed_incoming.base_url,
            Some(&suffixed_incoming.effective_route()),
        );
        assert_eq!(
            hit.as_deref(),
            Some("custom-b"),
            "the :latest add resolves onto its own exact record (exact-case bytes kept)"
        );

        // The local family keeps its fold: the same pair under local_vllm
        // collapses to one identity (the r2 matcher-alignment contract).
        let mut local_suffixed =
            saved_record("local-b", "glm-5:latest", "https://registry.test/v1");
        local_suffixed.preset = ModelPreset::LocalVllm;
        prefs
            .upsert_model(local_suffixed)
            .expect_err("the local family still folds :latest into the bare id");
    }

    /// 精确大小写保留（review P2 round-34，FastChat 式精确匹配网关）：
    /// custom preset 下 `Glm-5` 与 `glm-5` 在同一端点是两条合法配置——
    /// 手工守卫与持久化比较都不得折叠大小写；本地家族保留自己的大小写
    /// 折叠（别名等价只属于定义它的 provider 契约）。
    #[test]
    fn custom_presets_keep_case_distinct_ids_exact() {
        assert_eq!(
            canonical_model_id("Glm-5", ModelPreset::OpenaiCompatible),
            "Glm-5",
            "custom ids keep exact case (trim only)"
        );
        assert_eq!(
            canonical_model_id("  GLM-5:latest  ", ModelPreset::OpenaiCompatible),
            "GLM-5:latest",
            "custom ids keep exact case and the :latest literal (no alias fold)"
        );
        assert_eq!(
            canonical_model_id(" LLAMA3 ", ModelPreset::LocalVllm),
            "llama3",
            "the local family keeps its case fold"
        );

        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut stored = saved_record("custom-case-a", "Glm-5", "https://registry.test/v1");
        stored.preset = ModelPreset::OpenaiCompatible;
        let _ = prefs
            .upsert_model(stored)
            .expect("the exact-case id lands as its own custom record");

        let mut incoming = saved_record("custom-case-b", "glm-5", "https://registry.test/v1");
        incoming.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs
                .resolve_model_identity(
                    &incoming.model,
                    incoming.preset,
                    &incoming.base_url,
                    Some(&incoming.effective_route()),
                )
                .is_none(),
            "a case-twin custom id must not resolve onto the exact-case record"
        );
        let _ = prefs
            .upsert_model(incoming)
            .expect("the case-distinct id lands as a second custom record");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "custom case-distinct ids stay distinct at the write boundary"
        );

        // The local family still folds the case twin into one identity.
        let mut local_stored = saved_record("local-case-a", "llama3", "https://ollama.test");
        local_stored.preset = ModelPreset::LocalVllm;
        let _ = prefs
            .upsert_model(local_stored)
            .expect("the local bare name lands");
        let mut local_twin = saved_record("local-case-b", "LLAMA3", "https://ollama.test");
        local_twin.preset = ModelPreset::LocalVllm;
        assert_eq!(
            prefs
                .resolve_model_identity(
                    &local_twin.model,
                    local_twin.preset,
                    &local_twin.base_url,
                    Some(&local_twin.effective_route()),
                )
                .as_deref(),
            Some("local-case-a"),
            "the local family folds the case twin (alias comparison scoped to the provider contract)"
        );
    }

    /// 跨表单精确同一性（review P2 round-35，zhuowp/J 双重确认）：Local
    /// `MiXeD` 与 custom `MiXeD` 在同端点同路由是同一 wire ID 的同一落点
    /// ——resolve 必须命中、upsert 必须拒绝；custom 大小写变体与跨表单的
    /// local/custom 大小写不同对保持各自独立（fix17 契约不回退）。
    #[test]
    fn cross_form_exact_ids_conflict_but_case_variants_stay_distinct() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut local = saved_record("form-local", "MiXeD", "https://registry.test/v1");
        local.preset = ModelPreset::LocalVllm;
        let _ = prefs
            .upsert_model(local)
            .expect("the local mixed-case id lands");

        // Custom form, SAME exact bytes, same endpoint, default Chat route:
        // the resolver must cross the forms (the local lane folds the case
        // away; the exact line does not) and the upsert must refuse.
        let mut custom = saved_record("form-custom", "MiXeD", "https://registry.test/v1");
        custom.preset = ModelPreset::OpenaiCompatible;
        assert_eq!(
            prefs
                .resolve_model_identity(
                    &custom.model,
                    custom.preset,
                    &custom.base_url,
                    Some(&custom.effective_route()),
                )
                .as_deref(),
            Some("form-local"),
            "the exact same wire id resolves across forms"
        );
        assert!(
            prefs.upsert_model(custom).is_err(),
            "the exact same wire id at the same endpoint/route cannot persist twice"
        );

        // Case-DISTINCT across forms stays distinct (fix17 contract): local
        // llama3 vs custom LLAMA3 do not cross.
        let mut local_bare = saved_record("form-local-2", "llama3", "https://registry.test/v1");
        local_bare.preset = ModelPreset::LocalVllm;
        let _ = prefs.upsert_model(local_bare);
        let mut custom_case = saved_record("form-custom-2", "LLAMA3", "https://registry.test/v1");
        custom_case.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs
                .resolve_model_identity(
                    &custom_case.model,
                    custom_case.preset,
                    &custom_case.base_url,
                    Some(&custom_case.effective_route()),
                )
                .is_none(),
            "a case-distinct custom id must not resolve onto the local record"
        );
        assert!(prefs.upsert_model(custom_case).is_ok());

        // Custom case twins stay distinct through the dual line.
        let mut custom_twin = saved_record("form-custom-3", "llama3", "https://registry.test/v1");
        custom_twin.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(custom_twin).is_err(),
            "exact twin conflicts"
        );
        let mut custom_variant =
            saved_record("form-custom-4", "LLaMA3", "https://registry.test/v1");
        custom_variant.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(custom_variant).is_ok(),
            "custom case variants keep exact bytes"
        );
    }

    /// 合成默认行替换（round-36 review zhuowp P2-3）：全新安装合成的
    /// stock 首运行行（id "default"、无凭据）被 add 命中时按**替换**处理
    /// ——行被移除、active 迁出到新记录、请求的名称/限额落在新 id 上；
    /// 带 key 的 add 同样成功（不再按占用拒绝）。带凭据的 "default" 行是
    /// 权威数据，不受影响。
    #[test]
    fn add_replaces_the_synthesized_default_row() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        // Round-36 review (J P2, Linux default): ModelPreset::default() is
        // platform-dependent (LocalVllm with qwen36_35b_256k on Linux,
        // DeepSeek elsewhere) — derive the expectation from the chosen
        // preset instead of pinning a host-specific model string.
        let preset = ModelPreset::default();
        let expected_model = preset.default_model().to_string();
        assert_eq!(
            prefs.model_by_id("default").map(|m| m.model.as_str()),
            Some(expected_model.as_str()),
            "the stock first-run row is synthesized with the platform default model"
        );
        assert_eq!(prefs.advanced.active_model_id.as_deref(), Some("default"));

        // Round-36 review (zhuowp P2-1, keyless persisted control): a
        // PERSISTED keyless row on the stock identity is authoritative —
        // provenance, not the credential signature, decides replaceability.
        let mut persisted = saved_record(
            "default",
            expected_model.as_str(),
            "http://127.0.0.1:11434/v1",
        );
        persisted.preset = ModelPreset::LocalVllm;
        persisted.name = "renamed by the user".into();
        persisted.first_run_synthesized = false;
        prefs.advanced.saved_models.clear();
        prefs.advanced.saved_models.push(persisted);
        prefs.advanced.active_model_id = Some("default".into());
        assert!(
            !prefs.remove_synthesized_default_row("default"),
            "a PERSISTED keyless stock-identity row (no provenance flag) is authoritative — the user renamed it — and is never synthesized-replaceable"
        );

        // The synthesized row (provenance set at migration) IS replaceable:
        // rebuild a FRESH install via the real migration (the persisted
        // control cleared its list, so re-running migrate_models on the same
        // prefs would normalize instead of synthesize) and let the
        // requested configuration land on a fresh id.
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        assert!(
            prefs
                .advanced
                .saved_models
                .iter()
                .all(|m| m.first_run_synthesized),
            "the rebuilt install synthesizes stock rows only"
        );
        let mut requested = saved_record("fresh-1", "mixer-14b", "http://127.0.0.1:8100/v1");
        requested.preset = ModelPreset::LocalVllm;
        requested.api_key = "sk-test".into();
        requested.has_secret = true;
        requested.credential_state = CredentialState::Configured;
        let landed = prefs
            .remove_synthesized_default_row("default")
            .then(|| {
                prefs.advanced.saved_models.push(requested);
                prefs.advanced.active_model_id = Some("fresh-1".into());
            })
            .is_some();
        assert!(landed, "the synthesized row is removed");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            1,
            "only the requested record remains"
        );
        assert_eq!(
            prefs.advanced.active_model_id.as_deref(),
            Some("fresh-1"),
            "active migrates to the fresh id"
        );
        assert_eq!(
            prefs.advanced.saved_models[0].model, "mixer-14b",
            "the requested name and limits land on the fresh id"
        );
    }

    /// round-36 review (J P2-1, round three) 置换资格生命周期:合成来源
    /// 只是初次合成行的属性——显式更新(upsert 按 id 命中,含 CLI 编辑的
    /// 克隆携带)把行转成用户权威配置;legacy 高级字段(custom key/名/端点)
    /// 转换出的行从出生起就是用户数据,不打合成标;纯默认合成的可置换性
    /// 跨持久化往返保留。
    #[test]
    fn synthesis_replaceability_lifecycle() {
        // Phase 1 — an explicit update of the synthesized row (the CLI edit
        // path clones the row and carries the flag through upsert) converts
        // it to user-owned configuration: no longer replaceable.
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        assert!(
            prefs
                .model_by_id("default")
                .map_or(false, |m| m.first_run_synthesized),
            "pristine synthesis carries provenance"
        );
        let mut edited = prefs
            .model_by_id("default")
            .cloned()
            .expect("synthesized row exists");
        edited.name = "renamed by the user".into();
        prefs.upsert_model(edited).unwrap();
        assert!(
            !prefs
                .model_by_id("default")
                .map_or(false, |m| m.first_run_synthesized),
            "upsert clears carried synthesis provenance"
        );
        assert!(
            !prefs.remove_synthesized_default_row("default"),
            "an explicitly edited synthesized row is user-owned and never replaceable"
        );

        // Phase 2 — a legacy configuration converted by migrate_models is
        // authoritative from birth: the key/identity came from the user's
        // old advanced fields, not from synthesis.
        let mut prefs = UserPrefs::default();
        prefs.advanced.custom_api_key = Some("sk-legacy".to_string());
        prefs.migrate_models();
        let row = prefs
            .model_by_id("default")
            .expect("legacy conversion lands the default row");
        assert!(
            !row.first_run_synthesized,
            "a converted legacy configuration is authoritative, not synthesized stock"
        );
        assert!(!prefs.remove_synthesized_default_row("default"));
    }

    /// Round-36 review (zhuowp P2, round thirteen): an explicit NON-default
    /// preset is user configuration even with no custom_* fields —
    /// preset-only legacy preferences migrate authoritative (a matching
    /// CLI Add must not rewrite their metadata in place), while pristine
    /// defaults (no preset field at all) stay replaceable stock.
    #[test]
    fn migrate_models_keeps_an_explicit_preset_only_profile_authoritative() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.model_preset = Some(ModelPreset::Kimi);
        prefs.migrate_models();
        let row = prefs
            .model_by_id("default")
            .expect("preset-only migration lands the default row");
        assert_eq!(row.preset, ModelPreset::Kimi, "the explicit preset is kept");
        assert!(
            !row.first_run_synthesized,
            "an explicit preset-only profile is user data, not replaceable stock"
        );
        assert!(!prefs.remove_synthesized_default_row("default"));

        // Round-36 review (zhuowp P2, round fourteen): an explicit preset
        // EQUAL to the platform default is still an explicit user selection —
        // it stays authoritative exactly like a non-default one.
        let mut prefs = UserPrefs::default();
        prefs.advanced.model_preset = Some(ModelPreset::default());
        prefs.migrate_models();
        let row = prefs
            .model_by_id("default")
            .expect("explicit-default migration lands the default row");
        assert!(
            !row.first_run_synthesized,
            "an explicit default-preset profile is user data, not replaceable stock"
        );
        assert!(!prefs.remove_synthesized_default_row("default"));

        let mut pristine = UserPrefs::default();
        pristine.migrate_models();
        let row = pristine
            .model_by_id("default")
            .expect("pristine migration lands the default row");
        assert_eq!(
            row.preset,
            ModelPreset::default(),
            "pristine defaults keep the default preset"
        );
        assert!(
            row.first_run_synthesized,
            "a pristine-default profile stays replaceable stock"
        );
        assert!(pristine.remove_synthesized_default_row("default"));

        // Phase 3 — pristine synthesis (no legacy input) keeps replaceability
        // across a persistence round-trip.
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let json = serde_json::to_string(&prefs).unwrap();
        let mut reloaded: UserPrefs = serde_json::from_str(&json).unwrap();
        assert!(
            reloaded
                .model_by_id("default")
                .map_or(false, |m| m.first_run_synthesized),
            "pristine synthesis provenance survives persistence"
        );
        assert!(reloaded.remove_synthesized_default_row("default"));
    }

    /// 引入语义（round-36 review zhuowp P2）：编辑只有在**引入**新冲突时
    /// 才受阻——zhuowp 见证=同端点存 Local `demo` 与 custom `Demo`（字节
    /// 不同、单侧本地=合法并存），`models edit` 把 custom 记录切成 Local
    /// （ID 不变）会撞上 Local `demo` 的身份：旧实现 old-vs-new 同槽提前
    /// 返回 false，锁定写入后两条冲突行并存；引入语义下必须拒绝。同槽
    /// 未变身份的 legacy 对编辑照常放行。
    #[test]
    fn destination_conflicts_introduced_semantics() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut local_demo = saved_record("local-demo", "demo", "https://registry.test/v1");
        local_demo.preset = ModelPreset::LocalVllm;
        prefs.upsert_model(local_demo).expect("local demo persists");
        let mut custom_demo = saved_record("custom-demo", "Demo", "https://registry.test/v1");
        custom_demo.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(custom_demo)
            .expect("custom case variant stays distinct");

        // The lane switch (custom Demo → local Demo, id unchanged) lands on
        // the Local demo slot — a NEW conflict the old identity did not
        // have: refused.
        let mut switched = saved_record("custom-demo", "Demo", "https://registry.test/v1");
        switched.preset = ModelPreset::LocalVllm;
        let old_ref = prefs
            .model_by_id("custom-demo")
            .expect("custom record present");
        assert!(
            prefs.destination_conflicts("custom-demo", &old_ref, &switched),
            "the edit introduces a conflict with the Local demo record"
        );

        // An ordinary identity-preserving edit of one half of a legacy pair
        // proceeds (the conflict relation to the twin is identical).
        let mut local_twin = saved_record("local-twin", "demo2", "https://registry.test/v1");
        local_twin.preset = ModelPreset::LocalVllm;
        prefs.upsert_model(local_twin).expect("first twin persists");
        // A legacy pair that already exists on disk. The admission check
        // refuses to CREATE it — that is the contract — so the second half
        // has to be planted directly. The previous `let _ = upsert_model(..)`
        // swallowed that Err, so no twin existed and the identity-preserving
        // assertion below was vacuous: it passed against a single record.
        let mut twin_b = saved_record("twin-b", "demo2", "https://registry.test/v1");
        twin_b.preset = ModelPreset::LocalVllm;
        twin_b.alias = Some("twin alias".into());
        assert!(
            prefs.upsert_model(twin_b.clone()).is_err(),
            "the admission check refuses to create a second row for one identity"
        );
        prefs.advanced.saved_models.push(twin_b);
        let planted_twin = prefs
            .model_by_id("twin-b")
            .expect("planted twin present")
            .clone();
        // Exclude the planted twin ITSELF: identity_occupied skips rows by
        // id, so excluding "local-twin" would let twin-b self-match and pass
        // even with the first twin absent. Excluding "twin-b" forces the
        // scan onto the OTHER half — the pair-ness this test relies on.
        assert!(
            prefs.identity_occupied("twin-b", &planted_twin),
            "the planted pair really is a duplicate pair, so the edit below is under test"
        );
        let old_twin = prefs.model_by_id("local-twin").expect("twin present");
        let mut renamed = old_twin.clone();
        renamed.name = "renamed twin".into();
        assert!(
            !prefs.destination_conflicts("local-twin", &old_twin, &renamed),
            "an identity-preserving edit of a legacy duplicate proceeds"
        );
    }

    /// Review follow-up: the Ollama naming convention is a property of the
    /// ENDPOINT, not of the preset a record carries. `ollama_canonical_name`
    /// is applied by the probe/adoption gates with no preset parameter, so a
    /// custom-preset record aimed at an Ollama endpoint resolves a tagless
    /// name onto its `{name}:latest` form exactly like a `local_vllm` one —
    /// before this, both persisted as two rows for one served model.
    #[test]
    fn ollama_endpoint_folds_tagless_name_onto_its_latest_form() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("bare", "llama3", "http://127.0.0.1:11434/v1");
        bare.preset = ModelPreset::OpenaiCompatible;
        prefs.upsert_model(bare).expect("first row persists");

        let mut tagged = saved_record("tagged", "llama3:latest", "http://127.0.0.1:11434/v1");
        tagged.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(tagged).is_err(),
            "one served Ollama model must not persist as two rows"
        );

        // Case is deliberately NOT folded: `ollama_canonical_name` preserves
        // it, and the adjoining layers (`settings` match ladder,
        // `parse_models_response`) pair the canonicalizer with
        // `eq_ignore_ascii_case` — folding HERE would keep this lane's
        // distinctness contract out of step with those adoption sites (the
        // tension is stated at the definition site; no server fact is
        // asserted).
        let mut cased = saved_record("cased", "LLAMA3:latest", "http://127.0.0.1:11434/v1");
        cased.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(cased)
            .expect("a case variant stays distinct on an Ollama endpoint");

        // A non-Ollama gateway keeps exact ids, including the `:latest` literal.
        let mut gateway_bare = saved_record("gw-bare", "llama3", "https://gateway.test/v1");
        gateway_bare.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(gateway_bare)
            .expect("gateway row persists");
        let mut gateway_tagged =
            saved_record("gw-tagged", "llama3:latest", "https://gateway.test/v1");
        gateway_tagged.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(gateway_tagged)
            .expect("a non-Ollama gateway keeps exact ids");

        // The port heuristic's trade-off (deliberate, documented on
        // `is_ollama_endpoint`): the :11434 port is the only save-time
        // Ollama signal, so a NON-Ollama exact-id gateway deliberately
        // served on that port gets the alias fold too — `x` and
        // `x:latest` collide there. Pinning it keeps the trade-off visible
        // instead of silently drifting with the port convention.
        let mut exact_a = saved_record("exact-a", "fastchat", "http://exact-gw.test:11434");
        exact_a.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(exact_a)
            .expect("the exact-id gateway row persists");
        let mut exact_b = saved_record("exact-b", "fastchat:latest", "http://exact-gw.test:11434");
        exact_b.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(exact_b).is_err(),
            "an exact-id gateway on :11434 gets the alias fold (documented port trade-off)"
        );

        // The gap direction (deliberate, #992): a CUSTOM-port Ollama
        // endpoint (e.g. OLLAMA_HOST=:11500) has no explicit-:11434 save-time
        // signal, so the tagless/tagged pair stays two admissible rows.
        // Pinning the Ok keeps an accidental widening of the gate red.
        let mut custom_bare = saved_record("custom-bare", "llama3", "http://127.0.0.1:11500/v1");
        custom_bare.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(custom_bare)
            .expect("custom-port Ollama row persists");
        let mut custom_tagged = saved_record(
            "custom-tagged",
            "llama3:latest",
            "http://127.0.0.1:11500/v1",
        );
        custom_tagged.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(custom_tagged)
            .expect("a custom-port Ollama endpoint keeps the two-rows gap (#992)");
    }

    /// Review follow-up: the endpoint key must fold exactly where the route
    /// predicate folds. Round-11 finding 5 (foundation alignment): the
    /// official DeepSeek NON-BETA spellings (bare host, `/v1`) fold to the
    /// canonical origin, while `/beta` is a DISTINCT official surface
    /// (`beta/chat/completions` with `function.strict` kept — the
    /// foundation's `DEEPSEEK_CANONICAL_BETA_URLS` vs `NON_BETA_URLS`) and
    /// keeps its own canonical key; `:443` and path-composed spellings are
    /// outside the official family in BOTH layers now (the foundation
    /// rejects them), keeping path-bearing keys except where the raw key's
    /// default-port omission still folds them (bare `:443`, `:443/beta`).
    #[test]
    fn official_endpoint_paths_fold_to_one_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("bare", "deepseek-chat", "https://api.deepseek.com");
        bare.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(bare)
            .expect("the bare official endpoint persists");
        for (id, url) in [("v1", "https://api.deepseek.com/v1")] {
            let mut record = saved_record(id, "deepseek-chat", url);
            record.preset = ModelPreset::Deepseek;
            assert!(
                prefs.upsert_model(record).is_err(),
                "{url} must fold onto the bare official endpoint instead of persisting a second row for one runtime route"
            );
        }
        // The beta surface is official but NOT the origin's wire: it
        // persists as its own row, and its trailing-slash spelling folds
        // onto IT (not onto the origin).
        let mut beta = saved_record("beta", "deepseek-chat", "https://api.deepseek.com/beta");
        beta.preset = ModelPreset::Deepseek;
        prefs.upsert_model(beta).expect(
            "the official /beta surface persists as its own identity — it is a distinct API surface (round-11 finding 5)",
        );
        let mut beta_slash = saved_record(
            "beta-slash",
            "deepseek-chat",
            "https://api.deepseek.com/beta/",
        );
        beta_slash.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(beta_slash).is_err(),
            "a trailing-slash /beta spelling folds onto the beta row, never onto the origin"
        );
        // A non-official host keeps its path: a path segment may be a tenant id.
        let mut tenant_a = saved_record("tenant-a", "deepseek-chat", "https://gw.test/t-a/v1");
        tenant_a.preset = ModelPreset::Deepseek;
        prefs.upsert_model(tenant_a).expect("tenant path persists");
        let mut tenant_b = saved_record("tenant-b", "deepseek-chat", "https://gw.test/t-b/v1");
        tenant_b.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(tenant_b)
            .expect("a distinct path on a non-official host stays a distinct identity");

        // OpenAI-face pins (unchanged by the deepseek alignment): identity
        // follows the route OUTCOME, and the OpenAI predicate still
        // normalizes the explicit default port — a `:443` spelling IS the
        // official OpenAI endpoint in BOTH layers.
        let mut openai_origin = saved_record("openai-origin", "m", "https://api.openai.com/v1");
        openai_origin.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(openai_origin)
            .expect("the official openai endpoint persists");
        let mut openai_fold = saved_record("openai-fold-check", "m", "https://api.openai.com");
        openai_fold.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(openai_fold).is_err(),
            "the openai origin and /v1 spellings fold to one identity"
        );
        let mut openai_default_port =
            saved_record("openai-443", "m", "https://api.openai.com:443/v1");
        openai_default_port.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(openai_default_port).is_err(),
            "the :443/v1 spelling folds onto the official openai identity — same transport endpoint, same route"
        );
        let mut openai_bare_default_port =
            saved_record("openai-443-bare", "m", "https://api.openai.com:443");
        openai_bare_default_port.preset = ModelPreset::OpenaiCompatible;
        assert!(
            prefs.upsert_model(openai_bare_default_port).is_err(),
            "the bare :443 spelling folds onto the official openai identity too (the raw key used to leak it past the fold)"
        );
        // The round-1 harm cell: an Openai-preset GPT entry at a :443
        // spelling used to keep a distinct identity while riding the SAME
        // official Responses wire — now one identity and one route.
        let mut gpt_origin =
            saved_record("openai-gpt-origin", "gpt-6.1-sol", "https://api.openai.com");
        gpt_origin.preset = ModelPreset::Openai;
        prefs
            .upsert_model(gpt_origin)
            .expect("the official openai GPT entry persists");
        let mut gpt_default_port = saved_record(
            "openai-gpt-443",
            "gpt-6.1-sol",
            "https://api.openai.com:443/v1",
        );
        gpt_default_port.preset = ModelPreset::Openai;
        assert!(
            prefs.upsert_model(gpt_default_port).is_err(),
            "a GPT id at :443 rides the same official Responses wire as the origin — one identity, one route"
        );
        let mut openai_other_port =
            saved_record("openai-8443", "m", "https://api.openai.com:8443/v1");
        openai_other_port.preset = ModelPreset::OpenaiCompatible;
        prefs
            .upsert_model(openai_other_port)
            .expect("a non-default port is a different endpoint in key and route");

        // Round-11 finding 5 deepseek-face boundaries (foundation-aligned):
        // the predicate no longer strips `:443` or folds suffix
        // compositions, so those spellings leave the official family —
        // exactly like `codewhale_config`/`deepseek_tui::config`.
        //
        // Still folding: the bare `:443` spelling (raw key omits the
        // default port → origin key; route falls to the preset arm, the
        // same Chat route) and `:443/beta` (raw key → the beta key, same
        // preset Chat route).
        let mut deepseek_bare_default_port = saved_record(
            "deepseek-443-bare",
            "deepseek-chat",
            "https://api.deepseek.com:443",
        );
        deepseek_bare_default_port.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(deepseek_bare_default_port).is_err(),
            "the bare :443 spelling folds onto the origin through the raw key's default-port omission (JS parity residual)"
        );
        let mut deepseek_default_port_beta = saved_record(
            "deepseek-443-beta",
            "deepseek-chat",
            "https://api.deepseek.com:443/beta",
        );
        deepseek_default_port_beta.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(deepseek_default_port_beta).is_err(),
            ":443/beta folds onto the beta row through the raw key's default-port omission"
        );
        //
        // Now distinct rows: the spellings the official family no longer
        // covers keep path-bearing keys (the reopened duplicate-row cells
        // are the disclosed #992 residual of the alignment) — except where
        // the raw key's default-port omission still folds a spelling onto
        // an already-persisted row.
        for (id, url) in [
            ("deepseek-443", "https://api.deepseek.com:443/v1"),
            ("deepseek-v1-beta", "https://api.deepseek.com/v1/beta"),
            ("deepseek-beta-v1", "https://api.deepseek.com/beta/v1"),
        ] {
            let mut record = saved_record(id, "deepseek-chat", url);
            record.preset = ModelPreset::Deepseek;
            if let Err(error) = prefs.upsert_model(record) {
                panic!(
                    "{url} is outside the foundation's official family and must keep its own identity: {error}"
                );
            }
        }
        let mut deepseek_443_beta_v1 = saved_record(
            "deepseek-443-beta-v1",
            "deepseek-chat",
            "https://api.deepseek.com:443/beta/v1",
        );
        deepseek_443_beta_v1.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(deepseek_443_beta_v1).is_err(),
            ":443/beta/v1 folds onto the beta/v1 row through the raw key's default-port omission"
        );
        // Round-8: the deepseek-face `:8443` boundary (its OpenAI-face twin
        // `openai-8443` above was the only non-default-port leg until now) —
        // a wrong fix that strips :8443 on this face too would conflict with
        // the persisted bare origin and turn this Ok red.
        let mut deepseek_other_port = saved_record(
            "deepseek-8443",
            "deepseek-chat",
            "https://api.deepseek.com:8443/beta/v1",
        );
        deepseek_other_port.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(deepseek_other_port)
            .expect("a non-default port keeps its distinct identity on the deepseek face too");
    }

    /// Round-10 (982 P2-3): the moonshot platform hosts dial a version-less
    /// base by appending `/v1` (foundation tui/client.rs +
    /// app-server/chat_completions.rs), and the K3.1 gate's bare arms
    /// already treat the bare official hosts and their `/v1` spellings as
    /// ONE official family — the endpoint key must fold the same pair or a
    /// bare-host record and its `/v1` twin persist as two rows riding one
    /// runtime route (the "two rows, one route" shape this identity
    /// contract exists to prevent). The comparison stays fail-closed like
    /// the gate: an explicit `:443` spelling keeps a distinct row.
    #[test]
    fn moonshot_bare_host_folds_onto_its_v1_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("bare-ai", "kimi-k3.1-pro", "https://api.moonshot.ai");
        bare.preset = ModelPreset::Kimi;
        prefs
            .upsert_model(bare)
            .expect("the bare official moonshot host persists");
        let mut v1 = saved_record("v1-ai", "kimi-k3.1-pro", "https://api.moonshot.ai/v1");
        v1.preset = ModelPreset::Kimi;
        let error = prefs
            .upsert_model(v1)
            .expect_err("/v1 must fold onto the bare-host moonshot row instead of persisting a second row for one wire");
        assert!(
            error.contains("already exists"),
            "the occupied moonshot identity must refuse like every other fold: {error}"
        );
        // The CN face folds the same way (the Pinvou Kimi China default is
        // this host).
        let mut bare_cn = saved_record("bare-cn", "kimi-k3.1-pro", "https://api.moonshot.cn");
        bare_cn.preset = ModelPreset::Kimi;
        prefs
            .upsert_model(bare_cn)
            .expect("the bare CN moonshot host persists as its own host identity");
        let mut v1_cn = saved_record("v1-cn", "kimi-k3.1-pro", "https://api.moonshot.cn/v1");
        v1_cn.preset = ModelPreset::Kimi;
        assert!(
            prefs.upsert_model(v1_cn).is_err(),
            "the CN bare host and its /v1 spelling fold to one identity too"
        );
        // Fail-closed control: an explicit default port stays OUTSIDE the
        // bare comparison (is_bare_https_authority compares the authority
        // whole — no port strip), so the spelling persists as its own row
        // and only the raw key's default-port omission applies to its KEY.
        let mut default_port = saved_record(
            "moonshot-443",
            "kimi-k3.1-pro",
            "https://api.moonshot.ai:443",
        );
        default_port.preset = ModelPreset::Kimi;
        prefs
            .upsert_model(default_port)
            .expect(":443 must stay fail-closed and persist as a distinct row");
        // Direct key pins: bare ≡ /v1 on both faces, :443 distinct.
        assert_eq!(
            canonical_url_key("https://api.moonshot.ai"),
            canonical_url_key("https://api.moonshot.ai/v1"),
            "the bare international host and its /v1 spelling share one identity key"
        );
        assert_eq!(
            canonical_url_key("https://api.moonshot.cn"),
            canonical_url_key("https://api.moonshot.cn/v1"),
            "the bare CN host and its /v1 spelling share one identity key"
        );
        assert_eq!(
            canonical_url_key("HTTPS://API.MOONSHOT.AI/"),
            canonical_url_key("https://api.moonshot.ai/v1"),
            "whitespace-edge/trailing-slash/ASCII-case variants fold onto the same key"
        );
        assert_ne!(
            canonical_url_key("https://api.moonshot.ai:443"),
            canonical_url_key("https://api.moonshot.ai/v1"),
            "an explicit default port keeps a path-bearing key (fail-closed like the gate)"
        );
    }

    #[test]
    fn minimax_bare_host_folds_onto_its_v1_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("minimax-bare-io", "MiniMax-M3", "https://api.minimax.io");
        bare.preset = ModelPreset::Minimax;
        prefs
            .upsert_model(bare)
            .expect("the bare official minimax host persists");
        let mut v1 = saved_record("minimax-v1-io", "MiniMax-M3", "https://api.minimax.io/v1");
        v1.preset = ModelPreset::Minimax;
        let error = prefs
            .upsert_model(v1)
            .expect_err("bare minimax host and its /v1 spelling are one identity");
        assert!(error.contains("already exists"), "{error}");
        let mut bare_cn = saved_record("minimax-bare-cn", "MiniMax-M3", "https://api.minimaxi.com");
        bare_cn.preset = ModelPreset::Minimax;
        prefs
            .upsert_model(bare_cn)
            .expect("the bare CN minimax host persists");
        let mut v1_cn = saved_record("minimax-v1-cn", "MiniMax-M3", "https://api.minimaxi.com/v1");
        v1_cn.preset = ModelPreset::Minimax;
        assert!(prefs.upsert_model(v1_cn).is_err());
        assert_eq!(
            canonical_url_key("https://api.minimax.io"),
            canonical_url_key("https://api.minimax.io/v1")
        );
        assert_eq!(
            canonical_url_key("HTTPS://API.MINIMAXI.COM/"),
            canonical_url_key("https://api.minimaxi.com/v1")
        );
        assert_ne!(
            canonical_url_key("https://api.minimax.io:443"),
            canonical_url_key("https://api.minimax.io/v1")
        );
    }

    /// Review follow-up: the official-host collapse must fold the CASE variants
    /// of the same path too. The pre-fixwave predicate lowercased only AFTER
    /// the case-sensitive `/beta`+`/v1` strips, so
    /// `https://api.deepseek.com/V1` kept its path in the identity key while
    /// `effective_route` still folded it onto the same Chat route — two rows for
    /// one runtime route, the exact shape this contract exists to prevent.
    /// The predicate still ASCII-lowercases first (now the foundation's own
    /// normalization), and `/BETA` folds onto the BETA row (round-11 finding
    /// 5: its own surface, not the origin).
    #[test]
    fn official_endpoint_path_case_variants_fold_to_one_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("bare", "deepseek-chat", "https://api.deepseek.com");
        bare.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(bare)
            .expect("the bare official endpoint persists");
        let mut beta = saved_record("beta", "deepseek-chat", "https://api.deepseek.com/beta");
        beta.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(beta)
            .expect("the beta surface persists as its own identity");
        let mut upper_v1 = saved_record("upper-v1", "deepseek-chat", "https://api.deepseek.com/V1");
        upper_v1.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(upper_v1).is_err(),
            "an upper-case /v1 spelling folds onto the bare official endpoint"
        );
        let mut upper_beta = saved_record(
            "upper-beta",
            "deepseek-chat",
            "https://api.deepseek.com/BETA",
        );
        upper_beta.preset = ModelPreset::Deepseek;
        assert!(
            prefs.upsert_model(upper_beta).is_err(),
            "an upper-case /beta spelling folds onto the beta row, never onto the origin"
        );
    }

    /// REVIEW round-5: the MODEL-dimension drift on the official host is a
    /// CONSCIOUS residual, not an oversight. `official_deepseek_model_name`
    /// (bridge.rs) case-folds the canonical deepseek names when rewriting,
    /// while `identity_ids_conflict` keeps exact bytes outside the
    /// local_vllm lane and the Ollama `:latest` alias — so `deepseek-v4-pro`
    /// and `DEEPSEEK-V4-PRO` at the official host persist as two rows riding
    /// one identical wire request. Folding case here would invent an alias
    /// the contract grants to no other lane (exact-match gateways register
    /// `Foo` and `foo` as distinct ids), so this pin keeps the two-rows
    /// answer visible: widening the fold is a deliberate product decision
    /// (tracked in #992), not something that can drift in silently.
    #[test]
    fn official_deepseek_host_keeps_name_case_variants_distinct() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut lower = saved_record("lower", "deepseek-v4-pro", "https://api.deepseek.com");
        lower.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(lower)
            .expect("the lowercase canonical name persists");
        let mut upper = saved_record("upper", "DEEPSEEK-V4-PRO", "https://api.deepseek.com");
        upper.preset = ModelPreset::Deepseek;
        prefs
            .upsert_model(upper)
            .expect("the case variant stays a distinct identity on the official host (conscious residual: the wire folds what the identity does not)");
    }

    /// Review follow-up: the OpenAI arm of the collapse had no pin at all
    /// (when written, the sibling official-endpoint test only exercised
    /// DeepSeek; it now covers the OpenAI :443 boundary too — round-7
    /// wording).
    #[test]
    fn official_openai_paths_fold_to_one_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut bare = saved_record("bare", "gpt-5.6", "https://api.openai.com");
        bare.preset = ModelPreset::Openai;
        prefs
            .upsert_model(bare)
            .expect("the bare official endpoint persists");
        for (id, url) in [
            ("v1", "https://api.openai.com/v1"),
            ("upper-v1", "https://api.openai.com/V1"),
        ] {
            let mut record = saved_record(id, "gpt-5.6", url);
            record.preset = ModelPreset::Openai;
            assert!(
                prefs.upsert_model(record).is_err(),
                "{url} must fold onto the bare official endpoint: two rows would ride one runtime route"
            );
        }
        // The boundary cell `canonical_url_key`'s doc promises for the
        // identity layer (round-6 review): `/beta` is a DEEPSEEK-only alias —
        // the OpenAI predicate strips `/v1` only, so the spelling keeps a
        // path-bearing key and persists as its own row in BOTH layers.
        let mut openai_beta = saved_record("openai-beta", "gpt-5.6", "https://api.openai.com/beta");
        openai_beta.preset = ModelPreset::Openai;
        prefs
            .upsert_model(openai_beta)
            .expect("/beta keeps a distinct identity on the OpenAI official host");
    }

    /// Review follow-up: a file that is a VALID JSON OBJECT this build cannot
    /// decode is a DOWNGRADE (or one unknown enum variant), not corruption.
    /// Quarantining it would reset the user's settings on a version rollback,
    /// so only the corrupt arms (syntax/non-object/invalid UTF-8) may move a
    /// file aside.
    #[test]
    fn a_valid_json_file_this_build_cannot_decode_is_not_quarantined() {
        // with_temp_home already holds ENV_LOCK for the closure.
        with_temp_home("prefs-downgrade-not-quarantined", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            // Valid JSON; the theme carries a variant this build does not know.
            let raw = r#"{"theme":"liquid-aurora"}"#;
            std::fs::write(&path, raw).unwrap();

            let error = UserPrefs::update_transaction(|_prefs| {
                unreachable!("mutate must not run on a degraded read");
            })
            .expect_err("a decode failure must still abort the transaction");

            assert!(
                error.contains("settings read degraded"),
                "the error must name the degraded read: {error}"
            );
            assert!(
                path.exists(),
                "a downgrade must leave the file in place so a rollback keeps the settings"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                raw,
                "the on-disk file must stay byte-identical"
            );
            let quarantined: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert!(
                quarantined.is_empty(),
                "a downgrade must not be quarantined: {quarantined:?}"
            );
        });
    }

    #[test]
    fn classified_transaction_attaches_settings_write_failed_on_lock_failure() {
        with_temp_home("prefs-classified-lock-failure", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(&path.with_file_name("settings.json.lock")).unwrap();
            let error = UserPrefs::update_transaction_with_recovery_classified(
                |_prefs| Ok(()),
                || {},
                || Ok(()),
            )
            .expect_err("a directory at the lock path must fail lock acquisition");
            assert!(
                error.message.contains("acquire settings lock failed:"),
                "{}",
                error.message
            );
            assert_eq!(error.refusal, Some(SettingsRefusal::SettingsWriteFailed));
            assert!(
                error.secondary_refusal.is_none(),
                "the lock-failure arm has no second condition: {:?}",
                error.secondary_refusal
            );
        });
    }

    /// A failed credential rollback on either failure path carries the
    /// dedicated CredentialRecoveryFailed code (never the generic
    /// SettingsWriteFailed, never None): the UI must be able to warn that
    /// settings and the credential store may be out of sync.
    #[test]
    fn classified_transaction_marks_failed_credential_recovery() {
        with_temp_home("prefs-classified-recovery-failed", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}").unwrap();

            let mutate_error = UserPrefs::update_transaction_with_recovery_classified(
                |_prefs| Err("occupied destination".to_string()),
                || (),
                || Err("keyring restore failed".to_string()),
            )
            .expect_err("mutate failure plus failed recovery must fail");
            assert_eq!(
                mutate_error.refusal,
                Some(SettingsRefusal::CredentialRecoveryFailed),
                "a mutate-error rollback failure must carry credential_recovery_failed"
            );
            assert!(
                mutate_error.secondary_refusal.is_none(),
                "the mutate-error arm has no second condition: {:?}",
                mutate_error.secondary_refusal
            );
            assert!(mutate_error.message.contains("occupied destination"));
            assert!(
                mutate_error
                    .message
                    .contains("credential recovery failed: keyring restore failed"),
                "{}",
                mutate_error.message
            );

            let save_error = {
                let _fault = fail_settings_saves_for_test();
                UserPrefs::update_transaction_with_recovery_classified(
                    |_prefs| Ok(()),
                    || (),
                    || Err("keyring restore failed".to_string()),
                )
            }
            .expect_err("save failure plus failed recovery must fail");
            assert_eq!(
                save_error.refusal,
                Some(SettingsRefusal::CredentialRecoveryFailed),
                "recovery failure must override settings_write_failed"
            );
            assert!(
                save_error.secondary_refusal.is_none(),
                "the generic-write arm has no second condition: {:?}",
                save_error.secondary_refusal
            );
            assert!(save_error.message.contains("save settings failed"));
            assert!(
                save_error
                    .message
                    .contains("credential recovery failed: keyring restore failed"),
                "{}",
                save_error.message
            );

            // Control: a failed commit with SUCCESSFUL recovery keeps the
            // generic commit code.
            let clean_error = {
                let _fault = fail_settings_saves_for_test();
                UserPrefs::update_transaction_with_recovery_classified(
                    |_prefs| Ok(()),
                    || (),
                    || Ok(()),
                )
            }
            .expect_err("save failure must fail");
            assert_eq!(
                clean_error.refusal,
                Some(SettingsRefusal::SettingsWriteFailed),
                "successful recovery must keep settings_write_failed"
            );
        });
    }

    /// An interrupted replacement (`ReplaceState::RecoveryRequired`: the live
    /// settings.json is MISSING while the recovery candidates — the staged
    /// new content and/or a backup of the previous content — are preserved
    /// next to it) must classify as `SettingsRecoveryRequired`, never as the
    /// generic `SettingsWriteFailed`: the write-failed copy promises "the
    /// saved configuration is unchanged" and advises a retry, but in this
    /// layout a retry can rebuild settings.json from defaults while the
    /// previous settings remain only in the preserved candidates (round-1014
    /// review P2; the Windows fixture
    /// `windows_partial_replace_preserves_occupied_recovery_candidates` shows
    /// the exact disk layout). The injected failure rides the exact io::Error
    /// shape `atomic_write` produces for that state, so the classification is
    /// exercised on every platform.
    #[test]
    fn classified_transaction_marks_recovery_required_save_failure() {
        with_temp_home("prefs-classified-recovery-required", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}").unwrap();

            // Successful credential rollback + recovery-shaped write failure:
            // the file-recovery code must win over the generic write code.
            let error = {
                let _fault = fail_settings_saves_recovery_required_for_test();
                UserPrefs::update_transaction_with_recovery_classified(
                    |_prefs| Ok(()),
                    || (),
                    || Ok(()),
                )
            }
            .expect_err("a recovery-required save failure must fail the transaction");
            assert_eq!(
                error.refusal,
                Some(SettingsRefusal::SettingsRecoveryRequired),
                "the interrupted-replacement layout must carry settings_recovery_required, \
                 not the unchanged-configuration promise: {:?}",
                error.refusal
            );
            assert!(
                error.message.contains("save settings failed"),
                "the transaction message must keep the save-failure shape: {}",
                error.message
            );
            assert!(
                error
                    .message
                    .contains("injected interrupted settings replacement"),
                "the underlying replacement error must stay in the message: {}",
                error.message
            );
            assert!(
                error.message.contains("recovery"),
                "the message must say the settings FILE needs recovery, not merely that \
                 the write failed: {}",
                error.message
            );
            assert!(
                error.secondary_refusal.is_none(),
                "a successful rollback carries no secondary code: {:?}",
                error.secondary_refusal
            );

            // The file-recovery code also wins when the credential rollback
            // fails on top of it: the credential mismatch warning must not
            // mask the recovery guidance (the clause stays in the message and
            // the logs). Round-33 review P2 (round two): the failed rollback
            // must ALSO ride the secondary code (`secondary_refusal`) so the
            // command layer emits a second leading refusal tag and the UI can
            // render BOTH localized recovery steps — restoring the old file
            // can still leave the independent store at the rejected new
            // value, and the localized file advice alone drops that warning.
            let combined = {
                let _fault = fail_settings_saves_recovery_required_for_test();
                UserPrefs::update_transaction_with_recovery_classified(
                    |_prefs| Ok(()),
                    || (),
                    || Err("keyring restore failed".to_string()),
                )
            }
            .expect_err("a recovery-required save failure plus a failed rollback must fail");
            assert_eq!(
                combined.refusal,
                Some(SettingsRefusal::SettingsRecoveryRequired),
                "file-recovery guidance must not be masked by the credential rollback \
                 failure: {:?}",
                combined.refusal
            );
            assert_eq!(
                combined.secondary_refusal,
                Some(SettingsRefusal::CredentialRecoveryFailed),
                "the failed rollback must ride the SECONDARY code so the UI can render \
                 both localized recovery steps instead of dropping the store-desync \
                 warning: {:?}",
                combined.secondary_refusal
            );
            assert!(
                combined
                    .message
                    .contains("credential recovery failed: keyring restore failed"),
                "the credential rollback failure must stay visible next to the file \
                 recovery classification: {}",
                combined.message
            );
        });
    }

    /// Glue pin for the classified transaction: the degraded-read gate must
    /// attach the refusal CLASS to the error, not merely refuse — the GUI
    /// token (`[refusal:<code>]`, see app::commands::settings) is built from
    /// exactly this field, so a gate that stops attaching it degrades every
    /// save to raw English silently. The two degraded arms carry DIFFERENT
    /// codes because their remediations differ (review follow-up).
    #[test]
    fn classified_transaction_names_the_degraded_refusal() {
        with_temp_home("prefs-classified-degraded", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            // Valid JSON this build cannot decode: degraded WITHOUT quarantine.
            std::fs::write(&path, r#"{"theme":"liquid-aurora"}"#).unwrap();

            let error = UserPrefs::update_transaction_with_recovery_classified(
                |_prefs| unreachable!("mutate must not run on a degraded read"),
                || {},
                || Ok(()),
            )
            .expect_err("a degraded read must abort the classified transaction");

            assert_eq!(
                error.refusal,
                Some(SettingsRefusal::SettingsReadDegraded),
                "the unquarantined degraded arm must carry its own code: {:?}",
                error.refusal
            );
            assert!(
                error.message.contains("settings read degraded"),
                "the message body stays byte-identical to the CLI shape: {error:#?}"
            );
            assert!(
                path.exists(),
                "the unquarantined arm must leave the file in place"
            );
        });
    }

    #[test]
    fn classified_transaction_names_the_quarantined_refusal() {
        with_temp_home("prefs-classified-quarantined", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, "{ definitely not json").unwrap();

            let error = UserPrefs::update_transaction_with_recovery_classified(
                |_prefs| unreachable!("mutate must not run on a degraded read"),
                || {},
                || Ok(()),
            )
            .expect_err("a quarantined read must abort the classified transaction");

            assert_eq!(
                error.refusal,
                Some(SettingsRefusal::SettingsReadQuarantined),
                "the quarantined arm must carry its own code so the localized copy can state per-intent retry behavior: {:?}",
                error.refusal
            );
            assert!(
                error
                    .message
                    .contains("a quarantine copy of the unparseable file is preserved"),
                "the quarantined message must say what actually happened: {error:#?}"
            );
            assert!(
                !path.exists(),
                "the transaction-path quarantine must have moved the unparseable file aside"
            );
            let quarantined: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert_eq!(
                quarantined.len(),
                1,
                "exactly one quarantine file must exist: {quarantined:?}"
            );
        });
    }

    /// 生效路由按 preset 推导（review P2 r10 的实钉）：目录里两个自定义
    /// preset（openai_compatible / openai_responses）的 endpoint_mode 都为
    /// null，线由 preset 决定——同网关 URL+模型的 Chat 与 Responses 两条
    /// 配置是两个身份，同 preset 仍冲突。不钉 preset 只钉两个不同
    /// endpoint_mode 字符串，等于没钉这条真实场景。
    #[test]
    fn upsert_identity_spans_the_custom_presets_at_null_mode() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut chat = saved_record("chat", "shared-model", "https://gateway.test/v1");
        chat.preset = ModelPreset::OpenaiCompatible;
        let _ = prefs.upsert_model(chat);

        // Responses preset at the same gateway URL/model, endpoint_mode null:
        // a genuinely distinct wire — a distinct identity, not a conflict.
        let mut responses = saved_record("responses", "shared-model", "https://gateway.test/v1");
        responses.preset = ModelPreset::OpenaiResponses;
        let fresh = prefs.upsert_model(responses);
        assert!(
            fresh.is_ok(),
            "the Responses wire is a distinct identity at null endpoint_mode: {fresh:?}"
        );
        assert_eq!(prefs.advanced.saved_models.len(), 2);

        // The same wire again still conflicts.
        let mut responses2 = saved_record("responses-2", "shared-model", "https://gateway.test/v1");
        responses2.preset = ModelPreset::OpenaiResponses;
        let error = prefs
            .upsert_model(responses2)
            .expect_err("the same Responses wire conflicts");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(prefs.advanced.saved_models.len(), 2);
    }

    #[test]
    fn upsert_identity_uses_effective_route_for_mode_aliases() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let mut messages = saved_record("messages", "shared", "https://gateway.test/v1");
        messages.preset = ModelPreset::Anthropic;
        messages.endpoint_mode = Some("anthropic".into());
        let _ = prefs.upsert_model(messages);

        let mut alias = saved_record("alias", "shared", "https://gateway.test/v1");
        alias.preset = ModelPreset::Anthropic;
        alias.endpoint_mode = Some("anthropic_messages".into());
        let error = prefs
            .upsert_model(alias)
            .expect_err("both spellings select the same Messages wire");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(prefs.advanced.saved_models.len(), 1);

        let mut chat = saved_record("chat", "shared", "https://gateway.test/v1");
        chat.preset = ModelPreset::OpenaiCompatible;
        chat.endpoint_mode = Some("anthropic_messages".into());
        let result = prefs.upsert_model(chat);
        assert!(
            result.is_ok(),
            "the same mode spelling on a Chat preset is a distinct wire: {result:?}"
        );
        assert_eq!(prefs.advanced.saved_models.len(), 2);
    }

    /// Path case is part of the identity (review P2): the scheme+authority
    /// folds case-blind (DNS), but a case-variant path segment is a
    /// different endpoint (RFC 3986 §3.3) — a gateway path can carry a
    /// tenant/resource id, and folding them together would merge two
    /// distinct endpoints into one identity.
    #[test]
    fn upsert_keeps_path_case_distinct() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let _ = prefs.upsert_model(saved_record("a", "glm-5", "https://gw.test/v1/TenantA"));

        // A host-case variant of the SAME path still folds to one identity.
        let error = prefs
            .upsert_model(saved_record("b", "glm-5", "https://GW.test/v1/TenantA"))
            .expect_err("the host case folds");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(prefs.advanced.saved_models.len(), 1);

        // A path-case variant is a genuinely distinct endpoint.
        let _ = prefs.upsert_model(saved_record("c", "glm-5", "https://gw.test/v1/tenanta"));
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "a path-casing difference is a different identity"
        );
    }

    #[test]
    fn upsert_folds_explicit_default_ports() {
        for (plain, explicit) in [
            ("http://gw.test/v1", "http://gw.test:80/v1"),
            ("https://gw.test/v1", "https://gw.test:443/v1"),
            ("http://[::1]/v1", "http://[::1]:80/v1"),
        ] {
            let mut prefs = UserPrefs::default();
            prefs.advanced.saved_models.clear();
            let _ = prefs.upsert_model(saved_record("plain", "shared", plain));
            let error = prefs
                .upsert_model(saved_record("explicit", "shared", explicit))
                .expect_err("an explicit default port is the same transport endpoint");
            assert!(error.contains("already exists"), "{error}");
            assert_eq!(prefs.advanced.saved_models.len(), 1);
        }
    }

    #[test]
    fn upsert_preserves_case_sensitive_url_userinfo() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let _ = prefs.upsert_model(saved_record(
            "upper",
            "shared",
            "https://User@gateway.test/v1",
        ));
        let result = prefs.upsert_model(saved_record(
            "lower",
            "shared",
            "https://user@gateway.test/v1",
        ));
        assert!(
            result.is_ok(),
            "URL userinfo is case-sensitive and must remain distinct: {result:?}"
        );
        assert_eq!(prefs.advanced.saved_models.len(), 2);
    }

    /// Round-7 review: the residual family's KEY-layer cells were
    /// disclosure-only — pin them so the documented key-layer behavior
    /// stays execution-checked on the Rust side (the JS mirror carries the
    /// same cells in endpoint_model_picker.test.mjs). These assert the
    /// DOCUMENTED agreement, not a desired fold: each spelling stays a
    /// distinct key while a preset-matching record may still ride the same
    /// wire.
    #[test]
    fn canonical_url_key_keeps_the_residual_family_cells_distinct() {
        let base = canonical_url_key("https://api.example.com/v1");
        assert_ne!(
            canonical_url_key("https://api.example.com/v1?x=1"),
            base,
            "?query stays a distinct key (residual family)"
        );
        assert_ne!(
            canonical_url_key("https://api.example.com/v1#frag"),
            base,
            "#fragment stays a distinct key (residual family)"
        );
        assert_ne!(
            canonical_url_key("https://api.example.com:0443/v1"),
            base,
            ":0443 is not the literal :443 strip (residual family)"
        );
        assert_ne!(
            canonical_url_key("https://api.example.com:0443/v1"),
            canonical_url_key("https://api.example.com:443/v1"),
            ":0443 and :443 spellings stay distinct (residual family)"
        );
        assert_ne!(
            canonical_url_key("https://api.example.com/v1?Token=ABC"),
            canonical_url_key("https://api.example.com/v1?token=abc"),
            "query case stays case-sensitive (authority scan stops at ?)"
        );
        assert_eq!(
            canonical_url_key("https://api.example.com:443?x=1"),
            canonical_url_key("https://api.example.com?x=1"),
            "default port folds before a query tail"
        );
    }

    #[test]
    fn upsert_still_appends_a_genuinely_new_identity() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.clear();
        let _ = prefs.upsert_model(saved_record("a", "glm-5", "https://api.example.com/v1"));
        let _ = prefs.upsert_model(saved_record("b", "glm-5", "https://other.example.com/v1"));
        assert_eq!(prefs.advanced.saved_models.len(), 2);
    }

    /// Degraded-read gate (review P2) plus its recovery arm (review
    /// follow-up): a settings file that exists but cannot be parsed must
    /// abort the whole-document transaction instead of mutating fallback
    /// defaults and overwriting everything on disk — and the unparseable
    /// file is moved aside (a quarantine copy preserved verbatim; in the
    /// verify-divergence race only the copy survives and the fresh file
    /// stays live), so the NEXT
    /// transaction can run. Without that recovery the gate was a permanent
    /// lockout: nothing in the app can repair an unparseable file
    /// (`save_boot_defaults_if_absent` is gated on `!exists()` and there is
    /// no reset command), so one corrupt file blocked every save forever.
    #[test]
    fn transaction_refuses_to_write_over_a_degraded_read() {
        // with_temp_home already holds ENV_LOCK for the closure.
        with_temp_home("prefs-degraded-read-gate", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, "{ not valid json").unwrap();

            let error = UserPrefs::update_transaction(|_prefs| {
                unreachable!("mutate must not run on a degraded read");
            })
            .expect_err("degraded read must abort the transaction");
            assert!(
                error.contains("settings read degraded"),
                "the error must name the degraded read: {error}"
            );
            assert!(
                !path.exists(),
                "the unparseable file must be moved aside so saving can resume"
            );
            let quarantined: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert_eq!(
                quarantined.len(),
                1,
                "exactly one quarantine file must exist: {quarantined:?}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join(&quarantined[0])).unwrap(),
                "{ not valid json",
                "the quarantined bytes must be preserved verbatim"
            );
            // Round-3 review: the truthful-path claim needs its own witness —
            // the refusal must name the REAL quarantine target, not the
            // generic fix-or-remove wording. Round-10 982 P3: the wording is
            // the generalized "quarantine copy" form (the verify-divergence
            // race keeps the fresh file live, so "moved aside to" would be
            // false there) — the pin rides the new wording.
            assert!(
                error.contains("quarantine copy") && error.contains(&quarantined[0]),
                "the refusal must name the real quarantine target: {error}"
            );

            // The recovery the gate used to lack: saving works again.
            UserPrefs::update_transaction(|prefs| {
                prefs.advanced.saved_models.clear();
                Ok(())
            })
            .expect("the next transaction must be able to save again");
        });
    }

    /// Round-32 982 P2: a successful quarantine does not always mean the next
    /// save can work. When the move-aside's permission step fails (a readable
    /// malformed file owned by another Unix user in a writable directory),
    /// the primitive still returns Ok(target) — the evidence copy is preserved
    /// but the original file is RESTORED to its path — and the same unreadable
    /// file then blocks every retry. The disposition classifier must tell the
    /// two shapes apart and the refusal copy must distinguish them: the
    /// displaced shape may promise that a retry applies, the copy-only shape
    /// must give repair instructions instead. (The fchmod-failure arm itself
    /// needs a foreign-owned inode, which a non-root test cannot mint; these
    /// pins exercise the classifier against the exact post-state that arm
    /// produces — path still live with the observed bytes, evidence copy at
    /// the target.)
    #[test]
    fn quarantine_disposition_distinguishes_copy_only_recovery() {
        with_temp_home("prefs-quarantine-copy-only", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let bytes_at_load = b"{ not valid json".to_vec();
            std::fs::write(&path, &bytes_at_load).unwrap();

            // Real quarantine run: the primitive displaces the source.
            let disposition =
                UserPrefs::quarantine_unparseable_settings(&path, &bytes_at_load, false);
            let target = match &disposition {
                QuarantineDisposition::Displaced(target) => target.clone(),
                other => panic!("a healthy filesystem must displace the source: {other:?}"),
            };
            assert!(!path.exists(), "the displaced shape frees the path");
            assert!(
                std::fs::read(&target).unwrap() == bytes_at_load,
                "the evidence copy preserves the observed bytes"
            );
            assert!(
                degraded_save_refusal(&disposition)
                    .contains("on retry a fresh write normally saves into the rebuilt defaults"),
                "the displaced shape still promises that a fresh-write retry applies"
            );

            // Simulate the copy-only post-state the fchmod-failure arm
            // restores: the observed bytes back at the live path, evidence
            // copy still at the target.
            std::fs::write(&path, &bytes_at_load).unwrap();
            let still_live = classify_quarantine_disposition(&path, &bytes_at_load, target.clone());
            assert_eq!(
                still_live,
                QuarantineDisposition::SourceStillLive(target.clone()),
                "a live path holding the observed bytes is the copy-only recovery"
            );
            let refusal = degraded_save_refusal(&still_live);
            assert!(refusal.contains("quarantine copy"), "{refusal}");
            assert!(refusal.contains(&target.display().to_string()), "{refusal}");
            assert!(
                refusal.contains("could not be moved aside"),
                "the refusal must say the file was not displaced: {refusal}"
            );
            assert!(
                refusal.contains("repair") && refusal.contains("remove"),
                "the refusal must give repair instructions: {refusal}"
            );
            assert!(
                !refusal.contains("retry and it will apply"),
                "the copy-only refusal must never promise that a retry applies: {refusal}"
            );

            // A live path holding DIFFERENT bytes (a concurrent writer won
            // the divergence window) is still not displaced — but it is not
            // the same unreadable file either, so it reports its own shape
            // and never claims a repair or a retry promise.
            std::fs::write(&path, b"{ fresh bytes from another writer").unwrap();
            let diverged = classify_quarantine_disposition(&path, &bytes_at_load, target.clone());
            assert_eq!(
                diverged,
                QuarantineDisposition::SourceReplaced(target),
                "a live path with fresh bytes is not a displacement of the observed load"
            );
            let diverged_refusal = degraded_save_refusal(&diverged);
            assert!(
                !diverged_refusal.contains("retry and it will apply"),
                "the replaced-source refusal must never promise a retry applies: {diverged_refusal}"
            );
            assert!(
                !diverged_refusal.contains("blocking every retry")
                    && !diverged_refusal.contains("fix or remove"),
                "the replaced-source refusal must not claim the same unreadable file blocks \
                 every retry and must not inherit the generic fix-or-remove advice: \
                 {diverged_refusal}"
            );
            // Round-38 review P2: the fresh live bytes may be a VALID
            // replacement (an editor or sync client wrote real settings), so
            // the replaced-source arm must carry its OWN refusal code — the
            // generic degraded code's localized copy tells the user to fix or
            // remove settings.json, and following it would discard the valid
            // new settings (the preserved copy holds only the older malformed
            // bytes). The wire sentence must send the user to reload and
            // inspect the CURRENT file before deciding on any repair instead.
            assert_eq!(
                degraded_save_refusal_code(&diverged),
                SettingsRefusal::SettingsReadSourceReplaced,
                "a replaced source must not ride the generic degraded code whose localized \
                 copy says fix-or-remove: {diverged:?}"
            );
            assert_eq!(
                degraded_save_refusal_code(&diverged).as_str(),
                "settings_read_source_replaced",
                "the replaced-source wire spelling must be its own token"
            );
            assert!(
                diverged_refusal.contains("reload") && diverged_refusal.contains("different"),
                "the replaced-source sentence must tell the user to reload and check the \
                 current file before deciding on repairs: {diverged_refusal}"
            );
            assert_ne!(
                degraded_save_refusal_code(&QuarantineDisposition::None),
                SettingsRefusal::SettingsReadSourceReplaced,
                "the no-quarantine arm keeps the generic degraded code"
            );
            assert_ne!(
                degraded_save_refusal_code(&QuarantineDisposition::SourceStillLive(
                    std::path::PathBuf::new()
                )),
                SettingsRefusal::SettingsReadSourceReplaced,
                "the still-live unreadable arm keeps the generic degraded code"
            );

            // And the none-arm keeps the generic fix-or-remove copy.
            assert!(
                degraded_save_refusal(&QuarantineDisposition::None)
                    .contains("fix or remove settings.json")
            );
        });
    }

    /// Round-44 review item 2 (zhuowp) born-red: an editor finishes writing
    /// valid settings AFTER malformed bytes were read and BEFORE the byte
    /// recheck runs. The recheck leaves the new file alone without creating a
    /// backup — this must NOT map to SettingsReadDegraded (whose localized
    /// copy tells the user to fix or remove settings.json), and must NOT map
    /// to SettingsReadSourceReplaced (whose copy promises a backup that was
    /// never taken on this path).
    #[test]
    fn replacement_before_backup_recheck_leaves_valid_file_without_removal_advice_or_backup_promise()
     {
        for settings_lock_held in [true, false] {
            with_temp_home(
                if settings_lock_held {
                    "prefs-replaced-before-recheck-tx"
                } else {
                    "prefs-replaced-before-recheck-plain"
                },
                || {
                    let path = crate::platform::paths::settings_path();
                    let dir = path.parent().unwrap().to_path_buf();
                    std::fs::create_dir_all(&dir).unwrap();

                    let malformed_bytes_at_load = b"{ not valid json".to_vec();
                    let valid_replacement = br#"{"theme":"dark","language":"en"}"#;
                    std::fs::write(&path, valid_replacement).unwrap();

                    let disposition = UserPrefs::quarantine_unparseable_settings(
                        &path,
                        &malformed_bytes_at_load,
                        settings_lock_held,
                    );

                    // The valid replacement must stay untouched on disk and no
                    // quarantine backup copy may be created.
                    assert_eq!(
                        std::fs::read(&path).unwrap(),
                        valid_replacement,
                        "the recheck must leave the valid replacement file untouched"
                    );
                    let backups: Vec<_> = std::fs::read_dir(&dir)
                        .unwrap()
                        .filter_map(|entry| entry.ok())
                        .filter(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"))
                        .collect();
                    assert!(
                        backups.is_empty(),
                        "no backup copy may be created when the pre-backup recheck diverges: {backups:?}"
                    );

                    assert_eq!(
                        disposition,
                        QuarantineDisposition::SourceChangedUnverified,
                        "pre-backup recheck divergence must return SourceChangedUnverified (lock_held={settings_lock_held})"
                    );
                    let code = degraded_save_refusal_code(&disposition);
                    assert_eq!(
                        code,
                        SettingsRefusal::SettingsReadSourceChanged,
                        "replacement before backup must ride SettingsReadSourceChanged, not \
                         SettingsReadDegraded (fix-or-remove) or SettingsReadSourceReplaced \
                         (backup promise): disposition={disposition:?} (lock_held={settings_lock_held})"
                    );
                    assert_eq!(
                        code.as_str(),
                        "settings_read_source_changed",
                        "wire spelling must be settings_read_source_changed"
                    );
                    assert_eq!(
                        degraded_save_refusal_code(&QuarantineDisposition::None),
                        SettingsRefusal::SettingsReadDegraded,
                        "the plain no-quarantine arm must keep SettingsReadDegraded"
                    );
                    assert_eq!(
                        degraded_save_refusal_code(&QuarantineDisposition::SourceReplaced(
                            std::path::PathBuf::new()
                        )),
                        SettingsRefusal::SettingsReadSourceReplaced,
                        "the post-copy replaced-source arm must keep SettingsReadSourceReplaced"
                    );

                    let message = degraded_save_refusal(&disposition);
                    assert!(
                        !message.contains("fix or remove"),
                        "must not suggest fixing or removing the possibly valid live file: {message}"
                    );
                    assert!(
                        !message.contains("copy of the observed bytes is preserved")
                            && !message.contains("backup copy is preserved"),
                        "must not promise a backup on this path: {message}"
                    );
                    assert!(
                        message.contains("NO backup was taken"),
                        "must disclose that no backup was taken: {message}"
                    );
                    assert!(
                        message.contains("may already be valid") && message.contains("reload"),
                        "must tell the user the refusal may be stale and to reload and inspect \
                         the current file: {message}"
                    );
                },
            );
        }
    }

    /// Round-3 review REQUIRED: the plain-load arm of the quarantine — the
    /// path every boot-time `load()` takes — had no coverage: all quarantine
    /// tests flowed through `update_transaction` (settings_lock_held = true),
    /// so the bounded try-lock branch was never exercised. A syntax-corrupt
    /// file under a plain load must be quarantined exactly like the
    /// transaction arm (bounded lock, bytes preserved verbatim) and the next
    /// transaction must save cleanly.
    #[test]
    fn plain_load_quarantines_a_syntax_corrupt_file_and_recovers() {
        with_temp_home("prefs-plain-load-quarantine", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, "{ definitely not json").unwrap();
            // Pin the SOURCE mode looser than the assert below requires: the
            // quarantine copy is created 0600 by `quarantine_secret_file`
            // regardless of the source's mode; under a `0o077` umask a bare
            // write would already be 0o600 and the owner-only assert would
            // pass vacuously. 0o644 makes the copy's own 0600 observable.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                    .expect("set the corrupt fixture's source mode");
            }

            // Boot-shaped read: the plain load takes the bounded try-lock arm
            // (settings_lock_held = false) and must move the file aside.
            let prefs = UserPrefs::load();
            assert!(
                !path.exists(),
                "the plain-load arm must quarantine the unparseable file"
            );
            // The degraded read returns fallback defaults — which synthesize
            // the first-run stock row (platform-dependent default preset); the
            // honest claim is that no USER row survived a file that could not
            // be parsed. The non-empty guard keeps the `.all` below from
            // passing vacuously if the fallback ever returns an empty list.
            // (review round-5).
            assert!(
                !prefs.advanced.saved_models.is_empty(),
                "fixture contract: the degraded fallback must synthesize at \
                 least the first-run row, else the `.all` below is vacuous"
            );
            assert!(
                prefs
                    .advanced
                    .saved_models
                    .iter()
                    .all(|model| model.first_run_synthesized),
                "the degraded read returns only the synthesized first-run \
                 default, no user rows: {:?}",
                prefs.advanced.saved_models
            );
            let quarantined: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert_eq!(
                quarantined.len(),
                1,
                "exactly one quarantine file must exist: {quarantined:?}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join(&quarantined[0])).unwrap(),
                "{ definitely not json",
                "the quarantined bytes must be preserved verbatim"
            );
            // REVIEW round-7 (review, security): the corrupt bytes may hold
            // plaintext keys the sanitizer never reached (the JSON never
            // parsed) and the quarantine retention is indefinite — the
            // destination must be owner-only, not the source's (typically
            // world-readable) mode.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(dir.join(&quarantined[0]))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(
                    mode & 0o777,
                    0o600,
                    "the quarantine copy must be owner-only (found {mode:o})"
                );
            }

            // Recovery: the next transaction must be able to save.
            UserPrefs::update_transaction(|prefs| {
                prefs.advanced.saved_models.clear();
                Ok(())
            })
            .expect("the next transaction must save after the plain-load quarantine");
        });
    }

    #[test]
    fn bom_prefixed_valid_settings_load_without_quarantine() {
        with_temp_home("prefs-bom-accepted", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                &path,
                "\u{feff}{\"theme\":\"liquid-light\",\"language\":\"en\"}",
            )
            .unwrap();

            let prefs = UserPrefs::load();
            assert_eq!(
                prefs.theme,
                Theme::LiquidLight,
                "BOM-led settings must parse"
            );
            assert_eq!(prefs.language, Language::En);
            let corrupts: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert!(
                corrupts.is_empty(),
                "a BOM must not quarantine: {corrupts:?}"
            );
        });
    }

    #[test]
    fn non_object_json_quarantines_and_recovers() {
        with_temp_home("prefs-non-object-quarantine", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            for raw in ["null", "42", "[]", "\"text\"", "true"] {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, raw).unwrap();
                let prefs = UserPrefs::load();
                assert!(!path.exists(), "non-object JSON must quarantine: {raw}");
                assert!(
                    !prefs.advanced.saved_models.is_empty(),
                    "degraded load returns the stock row: {raw}"
                );
                let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
                    .unwrap()
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
                    })
                    .collect();
                assert_eq!(quarantined.len(), 1, "one quarantine copy for {raw}");
                assert_eq!(
                    std::fs::read(&quarantined[0]).unwrap(),
                    raw.as_bytes(),
                    "quarantined bytes preserved for {raw}"
                );
                std::fs::remove_file(&quarantined[0]).unwrap();
            }
        });
    }

    #[test]
    fn invalid_utf8_is_quarantined_verbatim_and_recovers() {
        with_temp_home("prefs-invalid-utf8-quarantine", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let raw = b"{\"theme\":\"dark\",\"x\":\"\xff\"}";
            std::fs::write(&path, raw).unwrap();

            let _ = UserPrefs::load();
            assert!(!path.exists(), "invalid UTF-8 must quarantine");
            let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
                })
                .collect();
            assert_eq!(quarantined.len(), 1);
            assert_eq!(
                std::fs::read(&quarantined[0]).unwrap(),
                raw,
                "invalid UTF-8 bytes must be preserved verbatim"
            );
            UserPrefs::update_transaction(|prefs| {
                prefs.theme = Theme::LiquidLight;
                Ok(())
            })
            .expect("the next transaction must save after quarantine");
        });
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_settings_quarantines_bytes_without_mutating_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        with_temp_home("prefs-symlink-quarantine", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let target = dir.join("real-settings");
            let raw = b"{ not json";
            std::fs::write(&target, raw).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
            symlink(&target, &path).unwrap();

            let _ = UserPrefs::load();
            assert!(!path.exists(), "the symlink itself must be removed");
            assert!(target.exists(), "the symlink target must be left in place");
            assert_eq!(
                std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o755,
                "the target's mode must not be chmod'ed through the symlink"
            );
            assert_eq!(std::fs::read(&target).unwrap(), raw);
            let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
                })
                .collect();
            assert_eq!(quarantined.len(), 1);
            assert!(
                !std::fs::symlink_metadata(&quarantined[0])
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "the quarantine must be a real copy, not a moved symlink"
            );
            assert_eq!(std::fs::read(&quarantined[0]).unwrap(), raw);
            assert_eq!(
                std::fs::metadata(&quarantined[0])
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        });
    }

    #[test]
    fn load_for_validation_never_quarantines() {
        with_temp_home("prefs-validation-probe", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            let corrupt_counting = || {
                std::fs::read_dir(&dir)
                    .map(|entries| {
                        entries
                            .filter_map(|entry| entry.ok())
                            .filter(|entry| {
                                entry
                                    .file_name()
                                    .to_string_lossy()
                                    .starts_with("settings.json.corrupt-")
                            })
                            .count()
                    })
                    .unwrap_or(0)
            };

            // Missing file: Some(defaults) with the stock row synthesized.
            let missing = UserPrefs::load_for_validation()
                .expect("missing settings is valid first-run state");
            assert!(missing.model_by_id("default").is_some());

            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, "{ bad").unwrap();
            assert!(
                UserPrefs::load_for_validation().is_none(),
                "corrupt syntax must defer to the transaction"
            );
            assert!(path.exists(), "validation must not quarantine");
            assert_eq!(corrupt_counting(), 0);

            std::fs::write(&path, "[]").unwrap();
            assert!(UserPrefs::load_for_validation().is_none());
            assert!(path.exists());

            std::fs::write(&path, "{\"theme\":\"liquid-light\"}").unwrap();
            let valid = UserPrefs::load_for_validation().expect("valid settings");
            assert_eq!(valid.theme, Theme::LiquidLight);
            assert_eq!(corrupt_counting(), 0);

            std::fs::write(&path, "\u{feff}{\"theme\":\"liquid-light\"}").unwrap();
            let bom = UserPrefs::load_for_validation().expect("BOM-led valid settings");
            assert_eq!(bom.theme, Theme::LiquidLight);
        });
    }

    /// 982 round-6 review P2: the read-only validation snapshot must agree
    /// with the ordinary load's memory-locale fold, or the CLI's
    /// scheduled-task create gate reads a stale `memory_enabled: true` from
    /// a legacy/hand-edited file and accepts a memory-organize task the
    /// running app itself treats as memory-disabled. The probe also stays
    /// non-persisting: the stored flags are left for the transaction.
    #[test]
    fn load_for_validation_mirrors_the_memory_locale_policy() {
        with_temp_home("prefs-validation-memory-locale", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, r#"{"language":"en","memory_enabled":true}"#).unwrap();
            let snapshot = UserPrefs::load_for_validation().expect("parseable settings");
            assert!(
                !snapshot.memory_enabled,
                "the snapshot must fold the unsupported-locale memory flag off, like load does"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                r#"{"language":"en","memory_enabled":true}"#,
                "the validation probe must not rewrite the stored flags"
            );

            // Control: a supported locale keeps the saved flag on.
            std::fs::write(&path, r#"{"language":"zh-Hans","memory_enabled":true}"#).unwrap();
            let supported = UserPrefs::load_for_validation().expect("parseable settings");
            assert!(supported.memory_enabled);
        });
    }

    /// Round-16 review P2-2 support: the validation snapshot must OBSERVE the
    /// legacy plaintext `search.api_key` without DISCLOSING it. The flag lets
    /// the CLI's read-only search probe tell a valid unmigrated legacy
    /// configuration (which the persisting paths migrate into the credential
    /// store) apart from a genuinely absent key, while the snapshot itself
    /// stays sanitized and the file stays untouched.
    #[test]
    fn load_for_validation_reports_the_legacy_search_key_without_disclosing_it() {
        with_temp_home("prefs-validation-legacy-search-key", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                r#"{"search":{"provider":"tavily","api_key":"tvly-legacy-key"}}"#,
            )
            .unwrap();

            let (snapshot, legacy_present) =
                UserPrefs::load_for_validation_with_legacy_search_key()
                    .expect("a valid legacy file snapshots");
            assert!(
                legacy_present,
                "the pre-sanitization observation must see the legacy field"
            );
            assert!(
                snapshot.search.api_key.is_none(),
                "the returned snapshot stays sanitized: the flag is an observation, never a readable key"
            );
            assert!(
                snapshot.search.credentials.is_empty(),
                "the read-only probe must not migrate the key into the credential map"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                r#"{"search":{"provider":"tavily","api_key":"tvly-legacy-key"}}"#,
                "the validation read must not touch the legacy file"
            );

            // An already-migrated file carries no legacy field: the flag is
            // false and the snapshot agrees with any other read.
            std::fs::write(&path, r#"{"theme":"liquid-dark"}"#).unwrap();
            let (snapshot, legacy_present) =
                UserPrefs::load_for_validation_with_legacy_search_key()
                    .expect("a migrated file snapshots");
            assert!(!legacy_present);
            assert_eq!(snapshot.search.provider, SearchProvider::Bing);

            // A missing file is first use, not legacy evidence: defaults with
            // the flag false.
            std::fs::remove_file(&path).unwrap();
            let (_snapshot, legacy_present) =
                UserPrefs::load_for_validation_with_legacy_search_key()
                    .expect("a missing file snapshots defaults");
            assert!(!legacy_present);
        });
    }

    /// Round-16 review P2-3: the persisting boot load migrates a legacy
    /// plaintext model key into the credential store and stamps the reference
    /// on the model record, while the read-only preflight snapshots strip the
    /// same key WITHOUT migrating (they never touch a store). The
    /// memory-organize lanes run with the preflight snapshot as their prefs,
    /// so they must adopt the migrated metadata from the boot-loaded prefs —
    /// replacing the snapshot wholesale discarded the fresh reference and the
    /// first run resolved the model keyless. Pins the exact merge: the
    /// reference/state/secret flag move over, plaintext stays gone, an
    /// already-referenced record keeps its own, and an id missing from the
    /// migrated prefs is left alone.
    #[test]
    fn validation_snapshot_adopts_the_boot_load_migrated_model_credentials() {
        use crate::platform::prefs::SettingsValidationLoad;
        with_temp_home("prefs-adopt-migrated-model-credentials", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                r#"{"advanced":{"active_model_id":"m-legacy","saved_models":[
                    {"id":"m-legacy","name":"Legacy Inline","preset":"deepseek",
                     "model":"deepseek-chat","base_url":"https://api.deepseek.com",
                     "api_key":"sk-legacy-inline-key"},
                    {"id":"m-other","name":"Already Migrated","preset":"deepseek",
                     "model":"deepseek-chat","base_url":"https://api.deepseek.com"}]}}"#,
            )
            .unwrap();

            // The boot load: persisting semantics — the inline key moves into
            // the credential store (test builds use the file fallback), the
            // reference is stamped, the plaintext is stripped, and the
            // migration persists to disk for later runs.
            let boot = UserPrefs::load();
            let migrated = boot
                .advanced
                .saved_models
                .iter()
                .find(|model| model.id == "m-legacy")
                .expect("the legacy model survives the boot load");
            assert!(
                migrated.credential_ref.is_some(),
                "the boot load must migrate the inline key into the credential store"
            );
            assert!(
                migrated.api_key.is_empty(),
                "the plaintext key must be stripped from the migrated record"
            );
            let disk = std::fs::read_to_string(&path).unwrap();
            assert!(
                !disk.contains("sk-legacy-inline-key"),
                "the persisting load must move the key off settings.json: {disk}"
            );
            assert!(
                disk.contains("credential_ref"),
                "the migrated reference must persist for subsequent runs: {disk}"
            );

            // The preflight snapshot: same file state BEFORE it was rewritten
            // would be too late now — rewrite the legacy shape again and take
            // the read-only snapshot, which must show the model keyless (no
            // store writes on that path).
            std::fs::write(
                &path,
                r#"{"advanced":{"active_model_id":"m-legacy","saved_models":[
                    {"id":"m-legacy","name":"Legacy Inline","preset":"deepseek",
                     "model":"deepseek-chat","base_url":"https://api.deepseek.com",
                     "api_key":"sk-legacy-inline-key"}]}}"#,
            )
            .unwrap();
            let snapshot = match UserPrefs::load_for_validation_detail() {
                SettingsValidationLoad::Loaded(prefs) => *prefs,
                other => panic!("a valid legacy file must snapshot: {other:?}"),
            };
            let snapshot_model = snapshot
                .advanced
                .saved_models
                .iter()
                .find(|model| model.id == "m-legacy")
                .expect("the snapshot keeps the model");
            assert!(
                snapshot_model.credential_ref.is_none() && snapshot_model.api_key.is_empty(),
                "the validation snapshot strips the key without creating a reference: {snapshot_model:?}"
            );

            // The adoption: the snapshot picks up exactly the migrated
            // metadata so the run resolves the same model with usable auth.
            let mut gate_snapshot = snapshot;
            gate_snapshot.adopt_migrated_model_credential_metadata(&boot);
            let adopted = gate_snapshot
                .advanced
                .saved_models
                .iter()
                .find(|model| model.id == "m-legacy")
                .expect("the adopted snapshot keeps the model");
            assert_eq!(
                adopted.credential_ref, migrated.credential_ref,
                "the adopted record must carry the boot load's migrated reference"
            );
            assert_eq!(adopted.credential_state, migrated.credential_state);
            assert_eq!(adopted.has_secret, migrated.has_secret);
            assert!(
                adopted.api_key.is_empty(),
                "the adoption must not resurrect plaintext key material"
            );

            // Already-referenced records keep their own metadata, and ids
            // absent from the migrated prefs are left untouched.
            let mut with_own = gate_snapshot.clone();
            let own_reference = crate::platform::credential_store::CredentialReference::for_model(
                "m-adopted-elsewhere",
            );
            let model = with_own
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == "m-legacy")
                .unwrap();
            model.credential_ref = Some(own_reference.clone());
            with_own.adopt_migrated_model_credential_metadata(&boot);
            let kept = with_own
                .advanced
                .saved_models
                .iter()
                .find(|model| model.id == "m-legacy")
                .unwrap();
            assert_eq!(
                kept.credential_ref,
                Some(own_reference),
                "an existing reference must not be overwritten"
            );
        });
    }

    /// Round-4 review: the lock-busy arm of the plain-load quarantine (the
    /// bounded try-lock timing out → skip, file stays) had no coverage. It IS
    /// injectable: holding `settings.json.lock` on a second handle makes the
    /// load's bounded try-lock wait out its 2s deadline, and the load must
    /// then leave the corrupt file in place (the safe, still-degraded
    /// lockout) instead of displacing it blind. Releasing the lock lets the
    /// next plain load quarantine normally.
    ///
    /// unix-only: the leg rides flock's same-process, per-open-file-
    /// description semantics (two fds in one process do conflict). Windows
    /// LockFileEx conflict semantics for two handles in the same process
    /// were not verified here, and a passing-by-accident Windows leg would
    /// pin nothing (round-11 finding 11).
    #[cfg(unix)]
    #[test]
    fn plain_load_with_a_busy_settings_lock_skips_the_quarantine() {
        with_temp_home("prefs-plain-load-lock-busy", || {
            let path = crate::platform::paths::settings_path();
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, "{ definitely not json").unwrap();

            // flock is per-open-file-description, so a lock held on this
            // separate handle blocks the load's bounded try-lock (same
            // process, different fd) until its deadline.
            let held = lock_settings_file().expect("hold the settings lock");

            let prefs = UserPrefs::load();
            assert!(
                path.exists(),
                "a busy lock must skip the quarantine and leave the file in place"
            );
            let quarantined: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("settings.json.corrupt-"))
                .collect();
            assert!(
                quarantined.is_empty(),
                "no quarantine file may appear while the lock is held: {quarantined:?}"
            );
            assert!(
                !prefs.advanced.saved_models.is_empty(),
                "the fallback list must be non-empty or the .all walk below is vacuous \
                 (the guard its sibling got in the round-5 fixwave)"
            );
            assert!(
                prefs
                    .advanced
                    .saved_models
                    .iter()
                    .all(|model| model.first_run_synthesized),
                "the busy-lock read still reports the degraded fallback shape"
            );

            // Release; the next plain load quarantines normally.
            drop(held);
            let _ = UserPrefs::load();
            assert!(
                !path.exists(),
                "after the lock is released the next plain load quarantines"
            );
        });
    }

    /// Round-3 review REQUIRED: the quarantine's byte re-verification call
    /// site — the property that stops a concurrent writer's fresh commit
    /// from being displaced — has no behavioral witness (a deterministic
    /// concurrent commit inside the load window is not injectable), so the
    /// call site is pinned in source. Deleting the re-verify executed GREEN
    /// across the whole prefs suite before this pin existed (round-3
    /// survivor proof), so the needle is the only guard.
    #[test]
    fn quarantine_reverify_stays_wired() {
        // Scan production code only (before the tests module): scanning full
        // include_str text would match this test's own needle literals and stay
        // green even when the production call site is deleted.
        let source = include_str!("mod.rs");
        let prod_end = source.find("mod tests {").expect("tests module present");
        let region = &source[..prod_end];
        // The `if ` prefix is load-bearing: neutralizing the check must break
        // the needle, so the pin anchors the unconditional guard, not the
        // bare call text.
        let reverify_needle = "if !disk_still_holds_the_loaded_bytes(path, bytes_at_load) {";
        let reverify_at = region.find(reverify_needle).expect(
            "quarantine_unparseable_settings must re-verify the on-disk \
             bytes before quarantining; deleting or neutralizing the re-verify \
             lets a concurrent writer's fresh commit be displaced",
        );
        // REVIEW round-4: the needle anchors the CHECK but not its
        // CONSEQUENCE — deleting only the skip inside the block (keeping the
        // guard and its eprintln as a warning-only stub) executed GREEN
        // across the suite while resurrecting the hazard: the quarantine then
        // proceeds after only a log line, displacing a concurrent writer's
        // fresh commit. The consequence is anchored too: the skip (the
        // QuarantineDisposition::None early return; round-32 982 P2 renamed
        // the former bare `return None;`) must sit between the re-verify and
        // the quarantine.
        let quarantine_at = region[reverify_at..]
            .find("quarantine_secret_file(")
            .expect("the quarantine write site present");
        let between = &region[reverify_at..reverify_at + quarantine_at];
        assert!(
            between.contains("return QuarantineDisposition::SourceChangedUnverified;"),
            "a failed re-verification must SKIP the quarantine via \
             QuarantineDisposition::SourceChangedUnverified, not just log it: a \
             warning-only stub re-opens concurrent-writer displacement, and \
             returning None would re-attach generic fix-or-remove advice"
        );
    }

    /// In-lock recovery (review P2): the on_commit_failure hook must run
    /// while both locks are still held — a restore executed after release
    /// races a concurrent writer that may have committed a newer secret for
    /// the same reference, and the stale restore would silently undo it.
    /// Also pins that recovery errors are appended to the save error,
    /// never swallowed.
    /// Round-36 review (J P2 + zhuowp P2, round eight): a MUTATION error is
    /// a transaction failure like a failed commit — the closure may already
    /// have written a keyring secret before its refusing check, so the
    /// in-lock recovery hook must fire on the mutate error too, with its
    /// failure appended to the returned error.
    #[test]
    fn recovery_hook_runs_on_a_mutation_error() {
        with_temp_home("prefs-recovery-on-mutate-err", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}").unwrap();

            let error = UserPrefs::update_transaction_with_recovery(
                |_prefs| Err("occupied destination".to_string()),
                || (),
                || Err("keyring restore failed".to_string()),
            )
            .expect_err("the mutate error must fail the transaction");
            assert!(error.contains("occupied destination"), "{error}");
            assert!(
                error.contains("credential recovery failed: keyring restore failed"),
                "the recovery failure must be appended, never swallowed: {error}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn recovery_hook_runs_while_the_locks_are_held() {
        use std::os::unix::fs::PermissionsExt;
        // with_temp_home already holds ENV_LOCK for the closure.
        with_temp_home("prefs-recovery-under-lock", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}").unwrap();

            // A read-only home fails save_unlocked AFTER the mutate closure
            // returned Ok — the recovery hook's only reachable trigger here.
            // The lock file must already exist: creating it in a read-only
            // directory would fail the LOCK ACQUISITION instead, erroring
            // before the mutate ever ran.
            std::fs::File::create(path.with_file_name("settings.json.lock"))
                .expect("pre-create the settings lock file");
            std::fs::set_permissions(
                crate::platform::paths::pinvou3_home(),
                std::fs::Permissions::from_mode(0o555),
            )
            .expect("make PINVOU3_HOME read-only");
            let ran_under_lock = std::cell::Cell::new(false);
            let error = UserPrefs::update_transaction_with_recovery(
                |_prefs| Ok(()),
                || (),
                || {
                    ran_under_lock.set(!UserPrefs::user_prefs_lock_free_for_test());
                    Err("keyring gone".to_string())
                },
            )
            .expect_err("the read-only home must fail the save");
            std::fs::set_permissions(
                crate::platform::paths::pinvou3_home(),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("restore PINVOU3_HOME permissions");

            assert!(
                ran_under_lock.get(),
                "the recovery hook must run while USER_PREFS_LOCK is held"
            );
            assert!(error.contains("save settings failed"), "{error}");
            assert!(
                error.contains("credential recovery failed: keyring gone"),
                "recovery errors must be appended, never swallowed: {error}"
            );
        });
    }

    #[test]
    fn transaction_allows_a_genuinely_missing_first_run_file() {
        // with_temp_home already holds ENV_LOCK for the closure.
        with_temp_home("prefs-first-run-allowed", || {
            // settings_path does not exist here: NotFound is not degraded.
            let result = UserPrefs::update_transaction(|prefs| {
                let _ = prefs.upsert_model(saved_record(
                    "first",
                    "glm-5",
                    "https://api.example.com/v1",
                ));
                Ok(())
            });
            assert!(
                result.is_ok(),
                "first-run creation must succeed: {result:?}"
            );
            assert!(result.unwrap().model_by_id("first").is_some());
        });
    }

    #[test]
    fn load_clears_and_persists_legacy_local_model_alias() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let temporary_home = std::env::temp_dir().join(format!(
            "pinvou3-prefs-local-alias-migration-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&temporary_home);
        std::fs::create_dir_all(&temporary_home).expect("create temporary prefs home");
        // SAFETY: holding ENV_LOCK (first line of this test); env writes in the
        // test process are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &temporary_home) };

        // Fixture must pin LocalVllm explicitly: `ModelPreset::default()` is
        // platform-aware (Linux=LocalVllm, macOS/Windows=Deepseek), so relying
        // on `migrate_models()`'s default model makes this test red on
        // non-Linux while passing the ubuntu-only `rust-test` gate.
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.push(SavedModel {
            auth_mode: None,
            id: "local-model".into(),
            name: "Local model".into(),
            alias: Some("Legacy local alias".into()),
            preset: ModelPreset::LocalVllm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "qwen36_35b_256k".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });
        prefs.advanced.active_model_id = Some("local-model".into());
        let settings_path = super::super::paths::settings_path();
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs"),
        )
        .expect("write legacy prefs");

        let loaded = UserPrefs::load();
        assert!(loaded.active_model().unwrap().alias.is_none());
        let persisted = std::fs::read_to_string(&settings_path).expect("read normalized prefs");
        assert!(!persisted.contains("Legacy local alias"));

        let _ = std::fs::remove_dir_all(&temporary_home);
        match old_home {
            // SAFETY: holding ENV_LOCK (first line of this test); restore-side
            // env writes serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    /// A settings.json written before the `chat` key existed must load with
    /// the streaming fade-in at its default-on value: the struct-level
    /// `#[serde(default)]` on `UserPrefs` backfills the whole missing
    /// sub-struct, so old files stay readable without a migration.
    #[test]
    fn load_backfills_chat_streaming_animation_when_the_key_is_missing() {
        with_temp_home("pinvou3-prefs-chat-key-missing-default", || {
            let settings_path = super::super::paths::settings_path();
            // Build the fixture from a real serialization so every other field
            // keeps its on-disk shape, then drop the sub-struct the pre-`chat`
            // builds never wrote. A non-default sentinel field stays in the
            // file: if the load below ever fell back to whole-file defaults
            // (parse failure), the sentinel would read false and the
            // assertion would expose the fallback masquerading as a backfill.
            let mut document =
                serde_json::to_value(UserPrefs::default()).expect("serialize default prefs");
            let object = document
                .as_object_mut()
                .expect("prefs serialize to a JSON object");
            object.insert(
                "voice_shortcut_enabled".into(),
                serde_json::Value::Bool(true),
            );
            object.remove("chat");
            std::fs::write(
                &settings_path,
                serde_json::to_string_pretty(&document).expect("serialize legacy prefs"),
            )
            .expect("write legacy prefs");

            let loaded = UserPrefs::load();
            assert!(
                loaded.voice_shortcut_enabled,
                "sentinel must survive the load: a whole-file default fallback would reset it"
            );
            assert!(
                loaded.chat.streaming_animation,
                "missing chat key must fall back to the default-on streaming animation"
            );
        });
    }

    /// Forward compatibility inside the `chat` object: a future build may
    /// persist fields this build does not know. Unknown keys are ignored
    /// (no `deny_unknown_fields` on `ChatPrefs`) and the missing known field
    /// is backfilled by `#[serde(default)]`, so the load must succeed with
    /// the default-on value rather than failing on the unrecognized key.
    #[test]
    fn load_tolerates_unknown_fields_inside_the_chat_object() {
        with_temp_home("pinvou3-prefs-chat-unknown-inner-field", || {
            let settings_path = super::super::paths::settings_path();
            let mut document =
                serde_json::to_value(UserPrefs::default()).expect("serialize default prefs");
            let object = document
                .as_object_mut()
                .expect("prefs serialize to a JSON object");
            // Same sentinel contract as the missing-key test above: proves the
            // load parsed the file instead of falling back to all-defaults.
            object.insert(
                "voice_shortcut_enabled".into(),
                serde_json::Value::Bool(true),
            );
            object.insert(
                "chat".into(),
                serde_json::json!({ "some_future_field": "unused by this build" }),
            );
            std::fs::write(
                &settings_path,
                serde_json::to_string_pretty(&document).expect("serialize fixture prefs"),
            )
            .expect("write fixture prefs");

            let loaded = UserPrefs::load();
            assert!(
                loaded.voice_shortcut_enabled,
                "sentinel must survive the load: a whole-file default fallback would reset it"
            );
            assert!(
                loaded.chat.streaming_animation,
                "a chat object without the known field must backfill the default-on value"
            );
        });
    }

    /// Round-41 review: the load-time normalization persist writes the whole
    /// document from this load's snapshot, so it must not land unlocked while
    /// another process holds settings.json.lock mid-`update_transaction` —
    /// the stale snapshot would revert that writer's committed fields. With
    /// the lock held past the bounded wait, the persist is SKIPPED (the
    /// legacy value survives on disk and the migration re-runs on the next
    /// unlocked load) instead of writing the stale document.
    #[test]
    fn load_skips_the_normalization_persist_while_the_settings_lock_is_held() {
        with_temp_home("pinvou3-prefs-normalization-lock-skip", || {
            // Same legacy-local-alias fixture as the persisting twin above: load()
            // observes a normalization change and wants to persist it.
            let prefs = legacy_local_alias_prefs();
            let settings_path = super::super::paths::settings_path();
            let legacy_bytes =
                serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs");
            std::fs::write(&settings_path, &legacy_bytes).expect("write legacy prefs");

            // Hold the settings.json.lock the way a concurrent `update_transaction`
            // on the other surface would, for longer than the bounded persist's
            // wait, and keep the guard across the load.
            let lock_path = settings_path.with_file_name("settings.json.lock");
            let held = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open settings lock file");
            held.lock().expect("hold the settings lock");

            let loaded = UserPrefs::load();
            // The in-memory value is still normalized (the migration is local);
            // what must NOT happen is the whole-document persist of the stale
            // snapshot over the concurrent writer's head.
            assert!(loaded.active_model().unwrap().alias.is_none());
            let persisted = std::fs::read_to_string(&settings_path).expect("read legacy prefs");
            assert_eq!(
                persisted, legacy_bytes,
                "the normalization persist must be skipped while the settings lock is held"
            );

            drop(held);
        });
    }

    /// Round-43 review: the normalization persist re-validates under the
    /// settings lock — a field commit that landed entirely inside this
    /// load's read→lock window must be detected (skip), and an unchanged
    /// disk must stay writable. Without the re-validation the whole-document
    /// stale-snapshot write silently reverts the committed fields.
    #[test]
    fn disk_still_holds_the_loaded_snapshot_detects_a_concurrent_commit() {
        let root = std::env::temp_dir().join(format!(
            "pinvou3-prefs-snapshot-revalidate-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temporary prefs root");
        let path = root.join("settings.json");
        let loaded = Some("{\"theme\":\"dark\"}".to_string());

        std::fs::write(&path, loaded.as_ref().unwrap()).expect("write loaded snapshot");
        assert!(disk_still_holds_the_loaded_snapshot(&path, &loaded));

        // A concurrent writer committed different bytes inside the window.
        std::fs::write(&path, "{\"theme\":\"liquid-dark\"}").expect("write committed field");
        assert!(
            !disk_still_holds_the_loaded_snapshot(&path, &loaded),
            "a committed field change must make the stale-snapshot persist skip"
        );

        // The file vanishing since load counts as changed too.
        std::fs::remove_file(&path).expect("remove settings file");
        assert!(!disk_still_holds_the_loaded_snapshot(&path, &loaded));

        // A load that saw no file at all may still write when none appeared.
        assert!(disk_still_holds_the_loaded_snapshot(&path, &None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Round-44 review: pin the re-validation at its call site. A field
    /// commit that lands entirely inside this load's read→lock window (the
    /// lock is already held when the load's initial read happens, the commit
    /// lands while the load waits, then the lock frees) must be detected by
    /// the under-lock re-read and skipped — deleting the
    /// `disk_still_holds_the_loaded_snapshot` gate at the persist call site
    /// would silently revert the committed field with the stale snapshot.
    #[test]
    fn normalization_persist_skips_when_a_commit_lands_inside_the_read_to_lock_window() {
        with_temp_home("pinvou3-prefs-window-commit-skip", || {
            // Same legacy-local-alias fixture as the persisting twin: load()
            // observes a normalization change and wants to persist it.
            let prefs = legacy_local_alias_prefs();
            let settings_path = super::super::paths::settings_path();
            let legacy_bytes =
                serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs");
            std::fs::write(&settings_path, &legacy_bytes).expect("write legacy prefs");

            // The concurrent writer takes the lock BEFORE the load starts,
            // commits a renamed model while the load blocks on the lock, then
            // releases. The load's initial read necessarily happened before the
            // commit; only the under-lock re-read can tell the two snapshots
            // apart and skip the stale-snapshot persist.
            let committed_bytes = {
                let mut value: serde_json::Value =
                    serde_json::from_str(&legacy_bytes).expect("parse legacy prefs");
                value["advanced"]["saved_models"][0]["name"] =
                    serde_json::Value::String("Renamed by the concurrent writer".into());
                serde_json::to_string_pretty(&value).expect("serialize committed prefs")
            };
            let lock_path = settings_path.with_file_name("settings.json.lock");
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
            let writer = {
                let settings_path = settings_path.clone();
                let committed_bytes = committed_bytes.clone();
                std::thread::spawn(move || {
                    let held = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .open(&lock_path)
                        .expect("open settings lock file");
                    held.lock().expect("hold the settings lock");
                    ready_tx.send(()).expect("signal the lock is held");
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    std::fs::write(&settings_path, &committed_bytes).expect("commit the field");
                    drop(held);
                })
            };
            ready_rx.recv().expect("the writer holds the lock");
            UserPrefs::load();
            writer.join().expect("the writer thread finishes");

            let persisted = std::fs::read_to_string(&settings_path).expect("read settings");
            assert_eq!(
                persisted, committed_bytes,
                "the commit that landed inside the read→lock window must survive the \
                 normalization persist (the re-validation must skip on drift)"
            );
        });
    }

    /// Round-42 review (extends round-41 M1 to the read lane): the
    /// load-time normalization persist must not land when the credential
    /// migration failed. The search arm sets `settings_sanitized` before the
    /// keychain move, so a broken store still reports a change; persisting
    /// would run `save_unlocked`'s unconditional sanitize and erase the
    /// plaintext key from its only durable location — through a pure
    /// `UserPrefs::load()` (every `models list/show/test`, `settings get`
    /// read). The persist is skipped instead and re-runs once the store
    /// works; settings.json keeps both the legacy plaintext key and the
    /// unrelated pending normalization.
    #[test]
    fn load_skips_the_normalization_persist_when_credential_migration_failed() {
        with_temp_home("pinvou3-prefs-migration-fail-skip", || {
            let _restore = crate::platform::test_support::EnvRestore::capture(&[
                "CODEWHALE_SECRET_BACKEND",
                // A relative credential home makes the facade's file store
                // refuse writes (same degradation the CLI write-lane contract
                // test uses).
                "CODEWHALE_HOME",
                "HOME",
                "DEEPSEEK_API_KEY",
            ]);
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized
            // in-process.
            unsafe { std::env::set_var("CODEWHALE_SECRET_BACKEND", "file") };
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized
            // in-process.
            unsafe { std::env::set_var("CODEWHALE_HOME", "relative-broken-home") };
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized
            // in-process.
            unsafe { std::env::set_var("HOME", "relative-broken-home") };
            // SAFETY: with_temp_home holds ENV_LOCK; env writes serialized in-process.
            unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };

            // Same legacy-local-alias fixture as the persisting twins (a real
            // normalization change independent of the keychain) plus a legacy
            // plaintext model key with no stored reference: the migration arm
            // attempts the keychain move and fails.
            let prefs = legacy_local_alias_prefs();
            let settings_path = super::super::paths::settings_path();
            let legacy_bytes =
                serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs");
            // `SavedModel::api_key` is `skip_serializing`, so the legacy plaintext
            // key must be injected as a value-level edit of the known-good
            // document (same fixture technique as the CLI write-lane contract
            // test) — that IS the legacy on-disk shape this migration scrubs.
            let mut document: serde_json::Value =
                serde_json::from_str(&legacy_bytes).expect("parse legacy prefs");
            document["advanced"]["saved_models"][0]["api_key"] =
                serde_json::Value::String("sk-legacy-plaintext-r42".to_owned());
            let legacy_bytes =
                serde_json::to_string_pretty(&document).expect("serialize legacy prefs with key");
            std::fs::write(&settings_path, &legacy_bytes).expect("write legacy prefs");

            let loaded = UserPrefs::load();
            // The in-memory record is still marked unavailable (the store said
            // so); what must NOT happen is the whole-document persist that
            // sanitizes the plaintext key out of its only durable copy.
            let persisted = std::fs::read_to_string(&settings_path).expect("read legacy prefs");
            assert!(
                persisted.contains("sk-legacy-plaintext-r42"),
                "a failed credential migration must keep the legacy plaintext key on disk: \
                 {persisted}"
            );
            assert!(
                persisted.contains("Legacy local alias"),
                "the whole normalization persist must be skipped on a failed migration: {persisted}"
            );
            assert!(loaded.active_model().unwrap().alias.is_none());
        });
    }

    /// Kimi K3.1 spellings are always-reasoning on the vendor wire (depth
    /// via top-level reasoning_effort; `thinking:{type:"disabled"}` is
    /// rejected) and the base's exact-K3 shapers only learn bare k3, so any
    /// stored effort — notably an "off" saved through the generic off/high
    /// switch the catalog used to offer — would wire an illegal shape. The
    /// load-path normalization drops the field (documented omission resolves
    /// to the endpoint-specific vendor default — `high` on the Kimi Code
    /// coding lane, `max` on the platform-API surface); non-K3.1 records are
    /// untouched.
    #[test]
    fn normalize_drops_stored_effort_for_kimi_k31_models() {
        let base = SavedModel {
            auth_mode: None,
            id: "m1".into(),
            name: "m1".into(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: Some("off".into()),
            model: "kimi-k3.1-pro".into(),
            base_url: "https://api.moonshot.cn/v1".into(),
            provider_kind: None,
            vendor: Some("kimi".into()),
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };

        for spelling in [
            "kimi-k3.1-pro",
            "kimi-k3.1-pro-highspeed",
            "k3.1-pro",
            "k3.1-pro-highspeed",
            "KIMI-K3.1-PRO",
            // The `[1m]` declaration forms are the same K3.1 models
            // (k3.1-pro[1m] is the documented Kimi Code declaration and the
            // ACP Kimi Code datalist entry; kimi-k3.1-pro[1m] its prefixed
            // composite) — the stored-effort drop must cover them too, or a
            // stored "off" picked through the generic ladder would wire the
            // vendor-rejected disable shape (2026-11-04 review round 4).
            "k3.1-pro[1m]",
            "kimi-k3.1-pro[1m]",
            "K3.1-PRO[1M]",
            // The highspeed [1m] composites (round-9 review: the loop
            // previously covered only the two non-highspeed composites;
            // the matcher handles them via the same single-suffix strip).
            "k3.1-pro-highspeed[1m]",
            "kimi-k3.1-pro-highspeed[1m]",
        ] {
            let mut record = base.clone();
            record.model = spelling.into();
            record.normalize_route_limits();
            assert_eq!(
                record.reasoning_effort, None,
                "stored effort is dropped for K3.1 spelling {spelling}"
            );
        }

        // Legacy migrated records may carry an EMPTY vendor on the official
        // endpoint: the resolved route plus the model spelling is the
        // contract, so the drop applies there too (2026-11-04 review
        // round 3 — the vendor stamp alone missed these).
        let mut legacy = base.clone();
        legacy.vendor = None;
        legacy.normalize_route_limits();
        assert_eq!(
            legacy.reasoning_effort, None,
            "an empty-vendor record on the official moonshot endpoint is still K3.1"
        );
        let mut aliased = base.clone();
        aliased.vendor = Some("moonshot".into());
        aliased.normalize_route_limits();
        assert_eq!(
            aliased.reasoning_effort, None,
            "the moonshot vendor alias on the official endpoint is still K3.1"
        );

        // The `[1m]` suffix is only tolerated for K3.1 ids: bracket forms of
        // NON-K3.1 spellings (k3[1m] / kimi-k3[1m]) strip to non-K3.1 models
        // and keep their own contract — a stored value survives (2026-11-04
        // review round 4).
        for spelling in ["k3[1m]", "kimi-k3[1m]"] {
            let mut record = base.clone();
            record.model = spelling.into();
            record.normalize_route_limits();
            assert_eq!(
                record.reasoning_effort,
                Some("off".into()),
                "non-K3.1 bracket spelling {spelling} keeps its stored effort"
            );
        }

        // A custom relay endpoint with NO kimi vendor stamp keeps its
        // existing contract (effort passthrough) — only the vendor's own
        // routes (or a stamped record) carry the K3.1 thinking rejection.
        let mut relay = base.clone();
        relay.vendor = None;
        relay.base_url = "https://relay.example/v1".into();
        relay.normalize_route_limits();
        assert_eq!(
            relay.reasoning_effort,
            Some("off".into()),
            "an unstamped relay endpoint keeps the stored effort (its own contract)"
        );

        // The vendor STAMP arm alone (non-official base) also carries the
        // contract — the main loop above exercises stamp+route combined, so
        // pin the stamp arm in isolation, including the case/whitespace
        // folding of the stamp value (2026-11-05 review).
        for vendor_stamp in ["kimi", "Kimi", "MOONSHOT", " moonshot "] {
            let mut stamped_relay = base.clone();
            stamped_relay.vendor = Some(vendor_stamp.into());
            stamped_relay.base_url = "https://relay.example/v1".into();
            stamped_relay.normalize_route_limits();
            assert_eq!(
                stamped_relay.reasoning_effort, None,
                "a kimi-stamped relay record drops the stored K3.1 effort (stamp arm alone; vendor {vendor_stamp:?})"
            );
        }

        // The BARE official moonshot hosts (no path) dial the same
        // documented endpoint as their `/v1` spelling — the client
        // normalizes a version-less base URL by appending `/v1`
        // (foundation `is_exact_moonshot_platform_route` +
        // `is_bare_https_authority`). The path-only gate let a bare-host
        // K3.1 record keep a stored "off" that reached the wire as the
        // vendor-rejected disable shape. Trailing slashes and the ASCII
        // case of scheme/authority are insignificant. The unstamped vendor
        // exercises the ROUTE arm — a stamp would attach regardless.
        for bare in [
            "https://api.moonshot.ai",
            "https://api.moonshot.cn/",
            "https://api.moonshot.cn///",
            "HTTPS://API.MOONSHOT.AI",
        ] {
            let mut bare_host = base.clone();
            bare_host.vendor = None;
            bare_host.base_url = bare.into();
            bare_host.normalize_route_limits();
            assert_eq!(
                bare_host.reasoning_effort, None,
                "a bare-host {bare} K3.1 record gets the stored-effort drop (same dialed endpoint as its /v1 spelling)"
            );
        }

        // Bare hosts and neighbors OUTSIDE the moonshot platform family
        // keep the stored effort on an unstamped record: a different
        // provider's bare official host (MiniMax), the bare Kimi Code host
        // (the foundation grants no bare arms there), an explicit default
        // port, and a path-bearing neighbor all stay fail-closed.
        for outside in [
            "https://api.minimax.io",
            "https://api.kimi.com",
            "https://api.moonshot.ai:443",
            "https://api.moonshot.ai/v2",
        ] {
            let mut record = base.clone();
            record.vendor = None;
            record.base_url = outside.into();
            record.normalize_route_limits();
            assert_eq!(
                record.reasoning_effort,
                Some("off".into()),
                "an unstamped record at {outside} is outside the moonshot platform family and keeps its stored effort"
            );
        }

        // A non-K3.1 kimi record (K3 rides the exact tiered route with its
        // own off→low equivalence) keeps its stored effort.
        let mut k3 = base.clone();
        k3.model = "kimi-k3".into();
        k3.reasoning_effort = Some("off".into());
        k3.normalize_route_limits();
        assert_eq!(k3.reasoning_effort, Some("off".into()));
    }

    /// Round-11 finding 10: the official Kimi route gate mirrors the
    /// foundation's `is_exact_https_route` — the PATH is case-sensitive (a
    /// differently-cased path is a neighboring relay route, not the official
    /// endpoint; the former whole-URL ASCII lowercase attached it here and
    /// nowhere else, while the frontend mirror and the foundation never
    /// did), the authority folds ASCII case, ALL trailing slashes are
    /// insignificant, and the overseas alias `api.kimi.ai/coding/v1` is an
    /// official route like `api.kimi.com/coding/v1`. The bare moonshot
    /// platform hosts (no path) attach like the foundation's
    /// `is_bare_https_authority` arms — the client appends `/v1` to a
    /// version-less base — while the bare Kimi Code host and an explicit
    /// default port stay fail-closed.
    #[test]
    fn official_kimi_route_gate_keeps_path_case_sensitive() {
        let unstamped: Option<String> = None;
        for url in [
            "https://api.kimi.com/coding/v1",
            "https://api.kimi.ai/coding/v1",
            "https://api.moonshot.ai/v1",
            "https://api.moonshot.cn/v1",
            // Scheme and AUTHORITY fold; the path stays exact.
            "HTTPS://API.KIMI.AI/coding/v1",
            "https://api.moonshot.cn/v1//",
            "https://api.kimi.com/coding/v1///",
            // The bare-host arms (foundation is_bare_https_authority):
            // whitespace-trimmed, trailing-slash-insensitive, authority
            // ASCII case-folds, no path.
            "https://api.moonshot.ai",
            "https://api.moonshot.cn/",
            "https://api.moonshot.ai///",
            "HTTPS://API.MOONSHOT.CN",
            "  https://api.moonshot.cn  ",
        ] {
            assert!(
                is_moonshot_k31_route(&unstamped, url, "k3.1-pro"),
                "{url} must attach the K3.1 route contract"
            );
        }
        for url in [
            "https://api.kimi.com/CODING/V1",
            "https://api.kimi.ai/CODING/v1",
            "https://api.moonshot.cn/V1",
            "https://api.kimi.com/coding/v1/extra",
            // No bare arm outside the moonshot platform hosts: the bare
            // Kimi Code host and an explicit default port stay fail-closed
            // (foundation is_exact_kimi_code_route has no bare arms; ports
            // are outside is_bare_https_authority).
            "https://api.kimi.com",
            "https://api.kimi.ai/",
            "https://api.moonshot.ai:443",
            "https://api.moonshot.ai/v2",
            "http://api.moonshot.ai",
        ] {
            assert!(
                !is_moonshot_k31_route(&unstamped, url, "k3.1-pro"),
                "{url} must not attach: path case stays exact / the neighbor spelling stays fail-closed (foundation is_exact_https_route + is_bare_https_authority)"
            );
        }
        // The vendor-stamp arm attaches regardless of the URL — the gate
        // change must not narrow the documented widening.
        let stamped = Some("kimi".to_string());
        assert!(is_moonshot_k31_route(
            &stamped,
            "https://relay.example/v1",
            "k3.1-pro"
        ));
    }

    /// LocalVllm no longer forces a 24K output (stays None when not
    /// explicitly configured; declared uniformly by the runtime window
    /// tiers); the operator-owned predicate covers both local and custom
    /// endpoints and excludes the coding_plan official entry.
    #[test]
    fn normalize_keeps_local_output_unset_and_operator_owned_detection() {
        let mut local = SavedModel {
            auth_mode: None,
            id: "m1".into(),
            name: "m1".into(),
            alias: None,
            preset: ModelPreset::LocalVllm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "qwen36_35b_256k".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        local.normalize_route_limits();
        assert_eq!(
            local.context_window_tokens,
            Some(262_144),
            "the qwen36_35b_256k window fallback is kept"
        );
        assert_eq!(
            local.max_output_tokens, None,
            "local models no longer force a 24K output; unset stays None"
        );
        assert!(local.is_operator_owned_endpoint());

        // A user's explicitly configured output limit (including the
        // positive-value filter) is kept verbatim.
        let mut explicit = local.clone();
        explicit.max_output_tokens = Some(32_768);
        explicit.normalize_route_limits();
        assert_eq!(explicit.max_output_tokens, Some(32_768));

        // A machine-written legacy local 24K (normalize force + settings
        // page prefill) counts as legacy unset and is normalized to None to
        // take the window tiers; 24576 on non-LocalVllm endpoints is
        // explicit input and is kept verbatim.
        let mut legacy = local.clone();
        legacy.max_output_tokens = Some(24_576);
        legacy.normalize_route_limits();
        assert_eq!(
            legacy.max_output_tokens, None,
            "a legacy machine-written local 24K is normalized to unset and takes the window tiers"
        );
        let mut custom_legacy = legacy.clone();
        custom_legacy.preset = ModelPreset::OpenaiCompatible;
        custom_legacy.provider_kind = Some("custom".into());
        custom_legacy.max_output_tokens = Some(24_576);
        custom_legacy.normalize_route_limits();
        assert_eq!(
            custom_legacy.max_output_tokens,
            Some(24_576),
            "24576 on a custom endpoint is explicit input and is not migrated"
        );

        let mut custom = local.clone();
        custom.preset = ModelPreset::OpenaiCompatible;
        custom.provider_kind = Some("custom".into());
        assert!(custom.is_operator_owned_endpoint());

        // A null provider_kind normalizes to custom for the OpenaiResponses
        // preset too (same custom-endpoint class as OpenaiCompatible), so
        // hand-written or migrated rows keep the operator-owned declaration
        // instead of being re-classified as official API (which would drop
        // the window-tier output declaration for aggregator ids).
        let mut responses = local.clone();
        responses.preset = ModelPreset::OpenaiResponses;
        responses.provider_kind = None;
        responses.normalize_provider_metadata();
        assert_eq!(
            responses.provider_kind.as_deref(),
            Some("custom"),
            "openai_responses records normalize to the custom provider kind"
        );
        assert!(responses.is_operator_owned_endpoint());

        // coding_plan is not operator-owned even on the OpenaiCompatible
        // preset.
        let mut plan = custom.clone();
        plan.provider_kind = Some("coding_plan".into());
        assert!(!plan.is_operator_owned_endpoint());

        // Official cloud presets are not operator-owned.
        let mut cloud = local;
        cloud.preset = ModelPreset::Deepseek;
        assert!(!cloud.is_operator_owned_endpoint());
    }

    /// reasoning_effort 归一为底座 `ReasoningEffort::parse_strict` 认识的规范档位：
    /// 非法值置 None（避免被底座静默回退成 Max），合法别名规范化为对应档位
    /// （对齐 `as_setting()`，避免 wire 层 `apply_reasoning_effort` 静默丢弃）。
    #[test]
    fn normalize_reasoning_effort_canonicalizes_aliases_and_rejects_unknown() {
        let base = SavedModel {
            auth_mode: None,
            id: "m1".into(),
            name: "m1".into(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "m1".into(),
            base_url: "https://example.invalid/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        let mut invalid = base.clone();
        invalid.reasoning_effort = Some("turbo".into());
        invalid.normalize_route_limits();
        assert_eq!(
            invalid.reasoning_effort, None,
            "非法档位应置 None 而非交给底座静默回退 Max"
        );

        for (alias, canonical) in [
            ("off", "off"),
            ("disabled", "off"),
            ("none", "off"),
            ("false", "off"),
            ("low", "low"),
            ("minimum", "low"),
            ("minimal", "low"),
            ("light", "low"),
            ("medium", "medium"),
            ("mid", "medium"),
            ("high", "high"),
            ("auto", "auto"),
            ("automatic", "auto"),
            ("max", "max"),
            ("maximum", "max"),
            ("xhigh", "max"),
            ("ultra", "max"),
            ("ultracode", "max"),
        ] {
            let mut m = base.clone();
            m.reasoning_effort = Some(alias.into());
            m.normalize_route_limits();
            assert_eq!(
                m.reasoning_effort.as_deref(),
                Some(canonical),
                "别名 {alias} 应规范化为 {canonical}"
            );
        }
    }

    /// The normalizer trio's ORDER is part of the contract now that
    /// `normalize_record` is the single definition three call sites
    /// share: `normalize_provider_metadata` strips the
    /// `/chat/completions` suffix and stamps the coding-plan vendor
    /// BEFORE `normalize_route_limits` reads `vendor`/`base_url` for the
    /// K3.1 contract. Running the limits first would let an unstamped,
    /// suffixed record keep a stored `off` on a K3.1 id `- ` the illegal
    /// disable shape that arm exists to prevent. Red on: swapping the two
    /// calls inside `normalize_record` (or routing a site around it).
    #[test]
    fn normalize_record_runs_provider_metadata_before_route_limits() {
        let mut record = SavedModel {
            auth_mode: None,
            id: "m1".into(),
            name: "m1".into(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: Some("off".into()),
            model: "kimi-k3.1-pro".into(),
            base_url: "https://api.kimi.com/coding/v1/chat/completions".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        };
        record.normalize_record();
        assert_eq!(
            record.vendor.as_deref(),
            Some("kimi"),
            "the coding-plan endpoint must be identified and vendor-stamped"
        );
        assert_eq!(
            record.reasoning_effort, None,
            "the K3.1 effort drop must see the metadata-stamped vendor/base_url"
        );
    }

    /// 旧版 settings.json（无 reasoning_effort 字段）必须反序列化成功且字段为 None。
    #[test]
    fn saved_model_missing_reasoning_effort_field_defaults_to_none() {
        let json = r#"{"id":"m1","name":"m1","preset":"openai_compatible","model":"gpt-5.4-mini","base_url":"https://api.openai.com/v1"}"#;
        let model: SavedModel = serde_json::from_str(json).expect("旧数据必须能反序列化");
        assert_eq!(model.reasoning_effort, None);
    }

    #[test]
    fn voice_shortcut_enabled_defaults_off_and_round_trips() {
        // Older settings.json lacks the field: the serde container-level
        // default falls back to false (off by default).
        let legacy = UserPrefs::parse_settings(Some(r#"{"theme":"genesis"}"#), Some("zh-CN"));
        assert!(!legacy.voice_shortcut_enabled);
        let enabled = UserPrefs::parse_settings(
            Some(r#"{"theme":"genesis","voice_shortcut_enabled":true}"#),
            Some("zh-CN"),
        );
        assert!(enabled.voice_shortcut_enabled);
        let serialized = serde_json::to_string(&enabled).expect("UserPrefs serialize");
        assert!(serialized.contains("\"voice_shortcut_enabled\":true"));
    }

    #[test]
    fn global_shortcut_defaults_and_round_trip() {
        // Older settings.json lacks both fields: enabled falls back to the
        // container-level `#[serde(default)]` (false — opt-in, no silent
        // system-wide combo grab), while the accelerator keeps its per-field
        // serde default (the CmdOrCtrl alias), never an empty string.
        let legacy = UserPrefs::parse_settings(Some(r#"{"theme":"genesis"}"#), Some("zh-CN"));
        assert!(!legacy.global_shortcut_enabled);
        assert_eq!(
            legacy.global_shortcut_accelerator,
            DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR
        );
        // No file at all (fresh install via `defaults_for_system_locale`):
        // same outcome — the accelerator default must be applied explicitly
        // there, since the struct-update spread bypasses the per-field serde
        // defaults.
        let no_file = UserPrefs::parse_settings(None, Some("zh-CN"));
        assert!(!no_file.global_shortcut_enabled);
        assert_eq!(
            no_file.global_shortcut_accelerator,
            DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR
        );
        // Corrupt JSON routes through the same locale-defaults constructor —
        // exercise that arm directly so both callers of the fallback stay
        // pinned for the shortcut fields.
        let corrupt = UserPrefs::parse_settings(Some("{ not json"), Some("zh-CN"));
        assert!(!corrupt.global_shortcut_enabled);
        assert_eq!(
            corrupt.global_shortcut_accelerator,
            DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR
        );
        // Explicit values survive a load and serialize verbatim (the command
        // stores the plugin's canonical display form, e.g. control+alt+KeyP).
        let explicit = UserPrefs::parse_settings(
            Some(
                r#"{"theme":"genesis","global_shortcut_enabled":false,"global_shortcut_accelerator":"control+alt+KeyF9"}"#,
            ),
            Some("zh-CN"),
        );
        assert!(!explicit.global_shortcut_enabled);
        assert_eq!(explicit.global_shortcut_accelerator, "control+alt+KeyF9");
        let serialized = serde_json::to_string(&explicit).expect("UserPrefs serialize");
        assert!(serialized.contains("\"global_shortcut_enabled\":false"));
        assert!(serialized.contains("\"global_shortcut_accelerator\":\"control+alt+KeyF9\""));
    }

    #[test]
    fn computer_use_enabled_defaults_off_and_round_trips() {
        // Older settings.json lacks the field: the serde container-level
        // default falls back to false (off by default). The virtual-display
        // preference defaults the other way (TRUE — "whenever possible";
        // opting out is the explicit user action), via the field-level
        // `default_true` serde fn that also covers a computer_use object
        // with only `enabled`.
        let legacy = UserPrefs::parse_settings(Some(r#"{"theme":"genesis"}"#), Some("zh-CN"));
        assert!(!legacy.computer_use.enabled);
        assert!(legacy.computer_use.prefer_virtual_display);
        let enabled = UserPrefs::parse_settings(
            Some(r#"{"theme":"genesis","computer_use":{"enabled":true}}"#),
            Some("zh-CN"),
        );
        assert!(enabled.computer_use.enabled);
        assert!(enabled.computer_use.prefer_virtual_display);
        let serialized = serde_json::to_string(&enabled).expect("UserPrefs serialize");
        assert!(serialized.contains("\"computer_use\":{\"enabled\":true"));
        // An explicit opt-out parses and round-trips verbatim (the pref must
        // not be resurrected by an unrelated settings write).
        let opted_out = UserPrefs::parse_settings(
            Some(
                r#"{"theme":"genesis","computer_use":{"enabled":true,"prefer_virtual_display":false}}"#,
            ),
            Some("zh-CN"),
        );
        assert!(opted_out.computer_use.enabled);
        assert!(!opted_out.computer_use.prefer_virtual_display);
        let serialized = serde_json::to_string(&opted_out).expect("UserPrefs serialize");
        assert!(
            serialized
                .contains("\"computer_use\":{\"enabled\":true,\"prefer_virtual_display\":false}"),
            "the explicit opt-out must round-trip verbatim: {serialized}"
        );
        // Fresh-install default: enabled off, virtual preferred on.
        let fresh = UserPrefs::default();
        assert!(!fresh.computer_use.enabled);
        assert!(fresh.computer_use.prefer_virtual_display);
    }

    #[test]
    fn migrate_creates_default_model_for_fresh_prefs() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        assert_eq!(prefs.advanced.saved_models.len(), 1);
        let m = &prefs.advanced.saved_models[0];
        // 默认预设平台感知(Linux→LocalVllm,macOS/Windows→Deepseek),见 ModelPreset::default()。
        // 各平台默认模型/上下文随之不同,这里按平台分别断言。
        let expected_preset = ModelPreset::default();
        assert_eq!(m.preset, expected_preset);
        assert_eq!(m.model, expected_preset.default_model());
        assert_eq!(prefs.advanced.active_model_id.as_deref(), Some("default"));
        assert_eq!(prefs.active_model().map(|m| m.id.as_str()), Some("default"));
    }

    #[test]
    fn migrate_is_idempotent_and_preserves_custom() {
        let mut prefs = UserPrefs::default();
        prefs.advanced.model_preset = Some(ModelPreset::Deepseek);
        prefs.advanced.custom_model_name = Some("deepseek-v4-flash".into());
        prefs.advanced.custom_api_key = Some("sk-x".into());
        prefs.migrate_models();
        let snapshot = prefs.advanced.saved_models.clone();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].preset, ModelPreset::Deepseek);
        assert_eq!(snapshot[0].model, "deepseek-v4-flash");
        assert_eq!(snapshot[0].base_url, "https://api.deepseek.com");
        assert_eq!(snapshot[0].api_key, "sk-x");
        // 再次迁移幂等
        prefs.migrate_models();
        assert_eq!(prefs.advanced.saved_models, snapshot);
    }

    #[test]
    fn coding_plan_endpoint_alias_is_normalized_with_metadata() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            id: "glm-coding".into(),
            name: "GLM-5-Turbo".into(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "glm-5-turbo".into(),
            base_url: "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions/".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: Some("full_chat_completions".into()),
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });

        let model = prefs.model_by_id("glm-coding").expect("coding model");
        assert_eq!(
            model.base_url,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
        assert_eq!(
            model.provider_kind.as_deref(),
            Some(MODEL_PROVIDER_KIND_CODING_PLAN)
        );
        assert_eq!(model.vendor.as_deref(), Some("glm"));
        assert!(model.endpoint_mode.is_none());
    }

    #[test]
    fn normal_glm_api_is_not_migrated_to_coding_plan() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            id: "glm-api".into(),
            name: "GLM API".into(),
            alias: None,
            preset: ModelPreset::Glm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "glm-5.2".into(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });

        let model = prefs.model_by_id("glm-api").expect("glm model");
        assert_eq!(model.base_url, "https://open.bigmodel.cn/api/paas/v4");
        assert_eq!(
            model.provider_kind.as_deref(),
            Some(MODEL_PROVIDER_KIND_OFFICIAL_API)
        );
        assert!(model.vendor.is_none());
    }

    #[test]
    fn legacy_minimax_chat_domain_is_rewritten() {
        assert_eq!(
            migrated_minimax_base_url("https://api.minimax.chat").as_deref(),
            Some("https://api.minimaxi.com")
        );
        assert_eq!(
            migrated_minimax_base_url("https://API.MINIMAX.CHAT/v1").as_deref(),
            Some("https://api.minimaxi.com/v1")
        );

        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            id: "minimax-api".into(),
            name: "MiniMax".into(),
            alias: None,
            preset: ModelPreset::Minimax,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "MiniMax-M3".into(),
            base_url: "https://api.minimax.chat/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });

        let model = prefs.model_by_id("minimax-api").expect("minimax model");
        assert_eq!(model.base_url, "https://api.minimaxi.com/v1");
    }

    /// auth_mode 归一：底座 `auth_mode_disables_api_key` 认可的 no-auth 同义词
    /// 统一存 "none"（大小写/首尾空白容忍）；未知档位与空串清空（落回默认的
    /// provider/端点鉴权规则），防止手改 settings.json 写入无效档位后行为不可
    /// 预期；None 原样保留。
    #[test]
    fn auth_mode_normalizes_to_the_none_family_or_clears() {
        let build = |auth_mode: Option<&str>| {
            let mut prefs = UserPrefs::default();
            let mut model = SavedModel {
                auth_mode: None,
                id: "auth-mode-model".into(),
                name: "auth mode".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "gateway-model".into(),
                base_url: "https://gateway.example.com/v1".into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            };
            model.auth_mode = auth_mode.map(str::to_string);
            let _ = prefs.upsert_model(model);
            prefs
        };

        for synonym in [
            "none",
            "NONE",
            " no-auth ",
            "OFF",
            "Disabled",
            "no_auth",
            "anonymous",
        ] {
            let prefs = build(Some(synonym));
            assert_eq!(
                prefs
                    .model_by_id("auth-mode-model")
                    .expect("model")
                    .auth_mode
                    .as_deref(),
                Some("none"),
                "no-auth 同义词 {synonym:?} 必须归一为 \"none\""
            );
        }
        for invalid in [Some("api_key"), Some("oauth"), Some(""), Some("   "), None] {
            let prefs = build(invalid);
            assert_eq!(
                prefs
                    .model_by_id("auth-mode-model")
                    .expect("model")
                    .auth_mode,
                None,
                "非免鉴权档位 {invalid:?} 必须清空（落回默认鉴权规则）"
            );
        }
    }

    /// 托管入口(coding_plan)的鉴权由平台管理,不接收免鉴权声明:按 URL 归类为
    /// 托管端点的记录即使带着 auth_mode="none"(手改 settings.json)也在归一
    /// 时清空,避免 UI 隐藏开关的托管条目带着声明走进引擎后逐轮 401。非托管
    /// 端点的免鉴权声明不受影响。
    #[test]
    fn coding_plan_records_clear_keyless_declaration() {
        let build = |base_url: &str, auth_mode: Option<&str>| {
            let mut prefs = UserPrefs::default();
            let mut model = SavedModel {
                auth_mode: None,
                id: "auth-mode-plan".into(),
                name: "auth mode plan".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "plan-model".into(),
                base_url: base_url.into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            };
            model.auth_mode = auth_mode.map(str::to_string);
            let _ = prefs.upsert_model(model);
            prefs
        };

        let plan = build("https://coding.dashscope.aliyuncs.com/v1", Some("none"));
        let plan_model = plan.model_by_id("auth-mode-plan").expect("model");
        assert_eq!(
            plan_model.provider_kind.as_deref(),
            Some(MODEL_PROVIDER_KIND_CODING_PLAN),
            "用例前置:该 URL 必须被归类为托管入口"
        );
        assert_eq!(plan_model.auth_mode, None, "托管入口不得携带免鉴权声明");

        let custom = build("https://gateway.example.com/v1", Some("none"));
        assert_eq!(
            custom
                .model_by_id("auth-mode-plan")
                .expect("model")
                .auth_mode
                .as_deref(),
            Some("none"),
            "非托管端点的免鉴权声明必须保留"
        );
    }

    /// 手改的免鉴权声明在 local_vllm 上同样不可在 UI 关闭(设置页不渲染该
    /// 开关,本地无凭据豁免已按 provider/环回规则内置),load/upsert 归一时
    /// 一并清空;云端自定义端点的声明不受影响。
    #[test]
    fn local_vllm_records_clear_keyless_declaration() {
        let build = |preset: ModelPreset, auth_mode: Option<&str>| {
            let mut prefs = UserPrefs::default();
            let mut model = SavedModel {
                auth_mode: None,
                id: "auth-mode-local".into(),
                name: "auth mode local".into(),
                alias: None,
                preset,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "local-model".into(),
                base_url: "http://127.0.0.1:8000/v1".into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            };
            model.auth_mode = auth_mode.map(str::to_string);
            let _ = prefs.upsert_model(model);
            prefs
        };

        let local = build(ModelPreset::LocalVllm, Some("none"));
        assert_eq!(
            local
                .model_by_id("auth-mode-local")
                .expect("model")
                .auth_mode,
            None,
            "本地档不得携带免鉴权声明(设置页无法关闭的声明会让鉴权 vLLM 逐轮 401)"
        );

        let cloud = build(ModelPreset::OpenaiCompatible, Some("none"));
        assert_eq!(
            cloud
                .model_by_id("auth-mode-local")
                .expect("model")
                .auth_mode
                .as_deref(),
            Some("none"),
            "云端自定义端点的免鉴权声明必须保留"
        );
    }

    /// 手改 settings.json 的 auth_mode 必须在 load 时归一并持久化:同义词统一
    /// 为 "none" 且落盘,未知档位清空。upsert 与 load 共享同一归一函数,但
    /// load 路径的触发与「归一差异才持久化」的门槛是独立行为,单独钉住。
    #[test]
    fn load_normalizes_and_persists_auth_mode_declaration() {
        with_temp_home("pinvou3-prefs-auth-mode-load", || {
            let mut prefs = UserPrefs::default();
            prefs.advanced.saved_models.clear();
            let mut model = SavedModel {
                auth_mode: None,
                id: "keyless-load".into(),
                name: "Keyless".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "gateway-model".into(),
                base_url: "https://gateway.example.com/v1".into(),
                provider_kind: Some(MODEL_PROVIDER_KIND_OFFICIAL_API.into()),
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            };
            model.auth_mode = Some(" No-Auth ".into());
            prefs.advanced.saved_models.push(model);
            prefs.advanced.active_model_id = Some("keyless-load".into());
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize hand-edited prefs"),
            )
            .expect("write hand-edited prefs");

            let loaded = UserPrefs::load();
            assert_eq!(
                loaded
                    .model_by_id("keyless-load")
                    .expect("model")
                    .auth_mode
                    .as_deref(),
                Some("none"),
                "load 必须把同义词档位归一为 \"none\""
            );
            let persisted = std::fs::read_to_string(&path).expect("reread persisted prefs");
            assert!(
                persisted.contains("\"auth_mode\": \"none\""),
                "归一结果必须落盘"
            );
            assert!(!persisted.contains("No-Auth"), "原始手改档位不得残留");
        });
    }

    /// 手改 auth_mode 为非字符串 JSON 值(数字/布尔等)不得拖垮整份
    /// settings.json:字段级 deserialize 容错把它按未声明处理,已存记录与
    /// 偏好原样保留;随后的 update_transaction 也必须把真实文档(而非解析
    /// 失败时的默认快照)写回磁盘——否则任何一次保存都会抹掉全部已存模型。
    #[test]
    fn wrong_typed_auth_mode_degrades_to_unset_without_document_loss() {
        with_temp_home("pinvou3-prefs-auth-mode-wrong-type", || {
            let mut prefs = UserPrefs::default();
            prefs.advanced.saved_models.clear();
            let model = SavedModel {
                auth_mode: None,
                id: "keyless-wrong-type".into(),
                name: "Keyless".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "gateway-model".into(),
                base_url: "https://gateway.example.com/v1".into(),
                provider_kind: Some(MODEL_PROVIDER_KIND_OFFICIAL_API.into()),
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            };
            prefs.advanced.saved_models.push(model);
            prefs.advanced.active_model_id = None;
            let path = super::super::paths::settings_path();
            // 结构体字面量写不出「auth_mode: 0」这个状态:序列化后向 JSON
            // 注入非字符串值,模拟手改 settings.json。
            let mut raw = serde_json::to_value(&prefs).expect("serialize prefs");
            raw.get_mut("advanced")
                .and_then(|advanced| advanced.get_mut("saved_models"))
                .and_then(|models| models.as_array_mut())
                .and_then(|models| models.first_mut())
                .and_then(|model| model.as_object_mut())
                .expect("saved_models array with a model object")
                .insert("auth_mode".into(), serde_json::Value::from(0));
            std::fs::write(
                &path,
                serde_json::to_string(&raw).expect("serialize raw prefs"),
            )
            .expect("write hand-edited prefs");

            let loaded = UserPrefs::load();
            assert_eq!(
                loaded.advanced.saved_models.len(),
                1,
                "非字符串 auth_mode 不得让整份 settings.json 解析失败(否则退化到默认快照,已存模型消失)"
            );
            assert_eq!(
                loaded
                    .model_by_id("keyless-wrong-type")
                    .expect("model survives the wrong-typed auth_mode")
                    .auth_mode,
                None,
                "非字符串 auth_mode 必须按未声明处理"
            );

            // 后续保存必须基于真实文档落盘:若此处仍从默认快照写回,下面的
            // 记录就会从磁盘上消失(整文档解析失败类的真实破坏面)。
            let updated = UserPrefs::update_transaction(|prefs| {
                prefs.advanced.active_model_id = Some("keyless-wrong-type".into());
                Ok(())
            })
            .expect("update after lenient parse");
            assert_eq!(
                updated
                    .model_by_id("keyless-wrong-type")
                    .expect("model survives the transaction")
                    .name,
                "Keyless",
                "事务落盘必须携带真实已存记录"
            );
            let persisted = std::fs::read_to_string(&path).expect("reread persisted prefs");
            assert!(
                persisted.contains("keyless-wrong-type"),
                "后续保存不得把已存模型抹掉"
            );
            assert!(
                persisted.contains("\"active_model_id\": \"keyless-wrong-type\""),
                "事务改动必须落盘"
            );
        });
    }

    #[test]
    fn load_persists_legacy_minimax_domain_migration() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-prefs-minimax-domain-migration-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temporary prefs home");
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.push(SavedModel {
            auth_mode: None,
            id: "minimax-api".into(),
            name: "MiniMax".into(),
            alias: None,
            preset: ModelPreset::Minimax,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "MiniMax-M3".into(),
            base_url: "https://api.minimax.chat".into(),
            provider_kind: Some(MODEL_PROVIDER_KIND_OFFICIAL_API.into()),
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });
        prefs.advanced.active_model_id = Some("minimax-api".into());
        let path = super::super::paths::settings_path();
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs"),
        )
        .expect("write legacy prefs");

        let loaded = UserPrefs::load();
        assert_eq!(
            loaded.active_model().map(|model| model.base_url.as_str()),
            Some("https://api.minimaxi.com")
        );
        let persisted = std::fs::read_to_string(&path).expect("read migrated prefs");
        assert!(!persisted.contains("api.minimax.chat"));
        assert!(persisted.contains("api.minimaxi.com"));

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    /// The local 24576 legacy-sentinel migration must be persisted at load
    /// time (round-2 review MAJOR: it once only changed memory, the save
    /// gate saw no change, and the machine-written 24K stayed in
    /// settings.json forever). Also pins: 24576 on non-LocalVllm endpoints
    /// is explicit input the migration must not touch.
    #[test]
    fn load_persists_legacy_local_output_sentinel_migration() {
        with_temp_home("pinvou3-prefs-local-output-sentinel", || {
            let mut prefs = UserPrefs::default();
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "legacy-local".into(),
                name: "Legacy Local".into(),
                alias: None,
                preset: ModelPreset::LocalVllm,
                context_window_tokens: Some(262_144),
                // The machine-written 24K from older normalize + settings page
                // prefill: must be migrated away and persisted.
                max_output_tokens: Some(24_576),
                reasoning_effort: None,
                model: "qwen36_35b_256k".into(),
                base_url: "http://127.0.0.1:8000/v1".into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "custom-explicit".into(),
                name: "Custom Explicit".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                // 24576 on a custom endpoint is explicit input: must be kept
                // verbatim.
                max_output_tokens: Some(24_576),
                reasoning_effort: None,
                model: "custom-model".into(),
                base_url: "https://gateway.example.com/v1".into(),
                provider_kind: Some(MODEL_PROVIDER_KIND_CUSTOM.into()),
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            prefs.advanced.active_model_id = Some("legacy-local".into());
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs"),
            )
            .expect("write legacy prefs");

            let loaded = UserPrefs::load();
            let legacy_local = loaded
                .model_by_id("legacy-local")
                .expect("legacy local model");
            assert_eq!(
                legacy_local.max_output_tokens, None,
                "the legacy in-memory 24K must already be normalized to unset"
            );
            let custom = loaded.model_by_id("custom-explicit").expect("custom model");
            assert_eq!(
                custom.max_output_tokens,
                Some(24_576),
                "the explicit 24576 on the custom endpoint must not be migrated"
            );

            // Key assertion: the normalization was written back to disk (not
            // just changed in memory).
            let persisted: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read migrated prefs"))
                    .expect("parse migrated prefs");
            let models = persisted["advanced"]["saved_models"]
                .as_array()
                .expect("saved_models array");
            let legacy_on_disk = models
                .iter()
                .find(|model| model["id"] == "legacy-local")
                .expect("legacy local on disk");
            assert!(
                legacy_on_disk["max_output_tokens"].is_null(),
                "the legacy on-disk 24K must be cleared, got {}",
                legacy_on_disk["max_output_tokens"]
            );
            let custom_on_disk = models
                .iter()
                .find(|model| model["id"] == "custom-explicit")
                .expect("custom on disk");
            assert_eq!(custom_on_disk["max_output_tokens"], 24_576);
            // PINVOU3_HOME restoration and temporary home reclamation are
            // handled by `with_temp_home`'s Drop (also on assertion/panic
            // paths); no hand-written restore block here.
        });
    }

    /// The K3.1 stored-effort drop must persist through a load-only session,
    /// not just the next explicit save: the drop flag feeds the
    /// `normalization_changed` gate like every other load-path rewrite
    /// (2026-11-05 review M1). One official-route K3.1 record (empty vendor —
    /// the migrated-record shape) must lose the effort on disk; one unstamped
    /// relay record carrying the same model id must keep its effort verbatim.
    #[test]
    fn load_persists_k31_effort_drop() {
        with_temp_home("pinvou3-prefs-k31-effort-drop", || {
            let mut prefs = UserPrefs::default();
            // Already-migrated fixture (review 5783312297): the unrelated
            // #622 migration independently triggers a save, which would let
            // the disk assertion pass even without the K3.1 drop flag.
            // Settling it here isolates this regression to the
            // saved-models drift detection.
            prefs.local_thinking_default_migrated = true;
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "k31-official".into(),
                name: "K3.1 Official".into(),
                alias: None,
                preset: ModelPreset::Kimi,
                context_window_tokens: None,
                max_output_tokens: None,
                // A stored tier the older builds could write: the vendor
                // rejects the shape for K3.1, so the drop must clear it and
                // the load lane must persist the cleared value.
                reasoning_effort: Some("off".into()),
                model: "kimi-k3.1-pro".into(),
                base_url: "https://api.moonshot.cn/v1".into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "k31-relay".into(),
                name: "K3.1 Relay".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                // The unstamped-relay passthrough negative: same model id on
                // a custom endpoint keeps the contract it was saved with.
                reasoning_effort: Some("high".into()),
                model: "kimi-k3.1-pro".into(),
                base_url: "https://relay.example.com/v1".into(),
                provider_kind: Some(MODEL_PROVIDER_KIND_CUSTOM.into()),
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "k31-suffixed".into(),
                name: "K3.1 Suffixed Route".into(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                // The raw URL carries the full endpoint path users paste;
                // the drop arm only matches after provider-metadata
                // normalization strips the suffix, so this shape is the one
                // the removed raw pre-check missed (round-8 review) — the
                // snapshot-diff detection must keep covering it, and this
                // pins the strip_chat_completions_suffix integration into
                // normalize_provider_metadata (previously untested).
                reasoning_effort: Some("off".into()),
                model: "kimi-k3.1-pro".into(),
                base_url: "https://api.moonshot.cn/v1/chat/completions".into(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: ImageCapabilityOverride::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            prefs.advanced.active_model_id = Some("k31-official".into());
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize k31 prefs"),
            )
            .expect("write k31 prefs");

            let loaded = UserPrefs::load();
            let official = loaded
                .model_by_id("k31-official")
                .expect("official k31 model");
            assert_eq!(
                official.reasoning_effort, None,
                "the in-memory stored K3.1 effort must already be dropped"
            );
            let relay = loaded.model_by_id("k31-relay").expect("relay k31 model");
            assert_eq!(
                relay.reasoning_effort,
                Some("high".into()),
                "the unstamped relay record must keep its effort passthrough"
            );
            let suffixed = loaded
                .model_by_id("k31-suffixed")
                .expect("suffixed k31 model");
            assert_eq!(
                suffixed.reasoning_effort, None,
                "the suffixed official-route record must drop in memory"
            );
            assert_eq!(
                suffixed.base_url, "https://api.moonshot.cn/v1",
                "the suffix must be stripped by provider-metadata normalization"
            );

            // Key assertion: the drop was written back to disk (not just
            // changed in memory) by the load-only session.
            let persisted: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read migrated prefs"))
                    .expect("parse migrated prefs");
            let models = persisted["advanced"]["saved_models"]
                .as_array()
                .expect("saved_models array");
            let official_on_disk = models
                .iter()
                .find(|model| model["id"] == "k31-official")
                .expect("official k31 on disk");
            assert!(
                official_on_disk["reasoning_effort"].is_null(),
                "the on-disk stored K3.1 effort must be cleared by the load-only session, got {}",
                official_on_disk["reasoning_effort"]
            );
            let relay_on_disk = models
                .iter()
                .find(|model| model["id"] == "k31-relay")
                .expect("relay k31 on disk");
            assert_eq!(relay_on_disk["reasoning_effort"], "high");
            let suffixed_on_disk = models
                .iter()
                .find(|model| model["id"] == "k31-suffixed")
                .expect("suffixed k31 on disk");
            assert!(
                suffixed_on_disk["reasoning_effort"].is_null(),
                "the on-disk suffixed-record effort must be cleared by the load-only session"
            );
            // PINVOU3_HOME restoration and temporary home reclamation are
            // handled by `with_temp_home`'s Drop (also on assertion/panic
            // paths); no hand-written restore block here.
        });
    }

    /// The legacy-local-alias fixture shared by the normalization-persist
    /// tests: one LocalVllm model still carrying the hand-written alias the
    /// normalization strips, pinned active — load() observes a real
    /// normalization change (independent of the keychain) and wants to
    /// persist it.
    fn legacy_local_alias_prefs() -> UserPrefs {
        let mut prefs = UserPrefs::default();
        prefs.advanced.saved_models.push(SavedModel {
            auth_mode: None,
            id: "local-model".into(),
            name: "Local model".into(),
            alias: Some("Legacy local alias".into()),
            preset: ModelPreset::LocalVllm,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "qwen36_35b_256k".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });
        prefs.advanced.active_model_id = Some("local-model".into());
        prefs
    }

    /// Pure mapper pin: both migration and non-migration credential failures
    /// share the `From<CredentialErrorKind>` classification.
    #[test]
    fn migration_failure_refusal_maps_kinds_like_write_failures() {
        use crate::platform::credential_store::CredentialErrorKind as K;
        assert_eq!(
            migration_failure_refusal(Some(K::KeyringUnreachable)),
            SettingsRefusal::KeyringUnreachable
        );
        assert_eq!(
            migration_failure_refusal(Some(K::Other)),
            SettingsRefusal::CredentialWriteFailed
        );
        assert_eq!(
            migration_failure_refusal(Some(K::StoreUnavailable)),
            SettingsRefusal::CredentialStoreUnavailable
        );
        assert_eq!(
            migration_failure_refusal(None),
            SettingsRefusal::CredentialStoreUnavailable
        );
    }

    fn legacy_plaintext_models_prefs(ids: &[&str]) -> UserPrefs {
        let mut prefs = UserPrefs::default();
        for id in ids {
            let mut model = legacy_model_fixture(
                id,
                ModelPreset::Deepseek,
                "https://api.deepseek.com",
                None,
                None,
            );
            model.api_key = format!("sk-legacy-plaintext-{id}");
            prefs.advanced.saved_models.push(model);
        }
        prefs.advanced.active_model_id = ids.first().map(|id| (*id).to_string());
        prefs
    }

    /// Regression pin for the migration `first_error_kind` recording (the
    /// classified transaction gate maps it through `From<CredentialErrorKind>`
    /// to the refusal code). Deleting any `first_error_kind` assignment in
    /// `migrate_plaintext_api_keys_with_store` leaves this test red: the kind
    /// would be `None` and degrade to `credential_store_unavailable`.
    #[test]
    fn migration_records_first_error_kind_and_first_failure_wins() {
        use crate::platform::credential_store::{
            CredentialError, CredentialErrorKind as K, RecordingCredentialStore,
        };

        for kind in [K::Other, K::KeyringUnreachable] {
            let store = RecordingCredentialStore::new();
            store.fail_set_with(CredentialError::with_kind(
                "injected migration failure",
                kind,
            ));
            let mut prefs = legacy_plaintext_models_prefs(&["legacy-a", "legacy-b"]);

            let result = prefs.migrate_plaintext_api_keys_with_store(&store);

            assert_eq!(
                result.failed_model_ids,
                vec!["legacy-a", "legacy-b"],
                "both legacy models must fail migration: {result:?}"
            );
            assert!(
                result.has_failures(),
                "failed models must flip has_failures"
            );
            assert_eq!(
                result.first_error_kind,
                Some(kind),
                "the migration must record the failing store kind"
            );
        }

        // Different kinds across records: the FIRST failure's kind is kept.
        let store = RecordingCredentialStore::new();
        store.fail_set_queue([
            CredentialError::with_kind("first failure", K::Other),
            CredentialError::with_kind("second failure", K::KeyringUnreachable),
        ]);
        let mut prefs = legacy_plaintext_models_prefs(&["legacy-first", "legacy-second"]);

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert!(result.has_failures());
        assert_eq!(
            result.failed_model_ids,
            vec!["legacy-first", "legacy-second"]
        );
        assert_eq!(
            result.first_error_kind,
            Some(K::Other),
            "the first failing model's kind must win, not be overwritten"
        );
    }

    /// Partial-migration state pin (round-3 review note): one record's
    /// `store.set` fails and the migration CONTINUES, so a later record still
    /// migrates — the composition the in-transaction gate exists for. The
    /// closure below mirrors the production in-transaction shape
    /// (`prepare_prefs_for_save`: migrate with the caller's store, refuse the
    /// whole save on any failure — the load-time gate at the classified
    /// transaction head enforces the same contract for the disk-loaded
    /// records). The plaintext records enter inside the closure because the
    /// transaction's own load-time migration (real `SystemCredentialStore`)
    /// would otherwise consume them before the injected store can fault.
    #[test]
    fn partial_migration_strands_an_orphan_and_refuses_the_file_write() {
        use crate::platform::credential_store::{
            CredentialError, CredentialErrorKind as K, RecordingCredentialStore,
        };

        with_temp_home("prefs-partial-migration-orphan", || {
            // Minimal settings.json whose bytes must survive the aborted
            // transaction untouched.
            let settings_file = crate::platform::paths::settings_path();
            std::fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
            std::fs::write(&settings_file, b"{}\n").unwrap();
            let before = std::fs::read(&settings_file).unwrap();

            let store = RecordingCredentialStore::new();
            // The queued list makes the FIRST model's set fail; the migration
            // keeps going and the SECOND model still migrates — exactly the
            // partial state a whole-file save would destroy.
            store.fail_set_queue([CredentialError::with_kind(
                "injected first-model migration failure",
                K::Other,
            )]);
            let migrated = std::cell::RefCell::new(None::<CredentialMigrationResult>);

            let error = UserPrefs::update_transaction_with_recovery_classified(
                |current| {
                    current.advanced.saved_models =
                        legacy_plaintext_models_prefs(&["m-first", "m-second"])
                            .advanced
                            .saved_models;
                    let migration = current.migrate_plaintext_api_keys_with_store(&store);
                    let refused = migration.has_failures();
                    *migrated.borrow_mut() = Some(migration);
                    if refused {
                        return Err(CREDENTIAL_STORE_UNAVAILABLE_ERROR.to_string());
                    }
                    Ok(())
                },
                || {},
                || Ok(()),
            )
            .expect_err("a partial migration must abort the whole transaction");

            assert_eq!(
                error.message, CREDENTIAL_STORE_UNAVAILABLE_ERROR,
                "the gate refuses the whole save, not just the failed record: {}",
                error.message
            );

            let migration = migrated
                .borrow()
                .clone()
                .expect("the closure must report its migration result");
            assert_eq!(
                migration.failed_model_ids,
                vec!["m-first".to_string()],
                "only the failing model is recorded as failed: {migration:?}"
            );
            assert!(migration.has_failures());
            assert_eq!(
                migration.first_error_kind,
                Some(K::Other),
                "first_error_kind must equal the failed model's store kind"
            );

            // The post-failure migration stranded an orphan: m-second's secret
            // reached the store, but the refused transaction never persisted a
            // record pointing at it.
            assert_eq!(
                CredentialStore::get_authoritative(
                    &store,
                    &CredentialReference::for_model("m-second")
                )
                .expect("authoritative read after the refusal")
                .as_deref(),
                Some("sk-legacy-plaintext-m-second"),
                "the already-migrated secret remains in the store as an orphan"
            );
            assert_eq!(
                CredentialStore::get_authoritative(
                    &store,
                    &CredentialReference::for_model("m-first")
                )
                .expect("authoritative read for the failed record"),
                None,
                "the failed model's secret never reached the store"
            );

            assert_eq!(
                std::fs::read(&settings_file).unwrap(),
                before,
                "the gate aborts before any file write: settings.json stays byte-identical"
            );
        });
    }

    /// End-to-end classified-transaction pin through the REAL
    /// `SystemCredentialStore`: a temp `CODEWHALE_HOME` with an explicit file
    /// backend and a corrupt `secrets/secrets.json` makes migration fail with
    /// `CredentialErrorKind::Other` (JSON/permission error -> store
    /// write-failed family). The gate must map `first_error_kind` to
    /// `credential_write_failed`; without the `first_error_kind` read the
    /// fallback would be `credential_store_unavailable` (None), so this test
    /// distinguishes the recording wiring. (A broken relative
    /// `CODEWHALE_HOME` maps `SecretsError::ReadOnly` to `StoreUnavailable`,
    /// which collapses to the same fallback and therefore cannot pin it.)
    #[test]
    fn classified_transaction_maps_real_migration_file_failure_to_credential_write_failed() {
        with_temp_home("prefs-migration-classified-other", || {
            let _restore = crate::platform::test_support::EnvRestore::capture(&[
                "CODEWHALE_SECRET_BACKEND",
                "DEEPSEEK_SECRET_BACKEND",
                "CODEWHALE_HOME",
                "DEEPSEEK_API_KEY",
            ]);
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are serialized
            // in-process.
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

            let mut doc = serde_json::to_value(legacy_local_alias_prefs()).unwrap();
            doc["advanced"]["saved_models"][0]["api_key"] =
                serde_json::json!("synthetic-legacy-test-key");
            let path = crate::platform::paths::settings_path();
            std::fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

            let error = UserPrefs::update_transaction_with_recovery_classified(
                |_prefs| unreachable!("migration gate must refuse before mutation"),
                || {},
                || Ok(()),
            )
            .expect_err("the failed migration must abort the classified transaction");

            assert_eq!(
                error.refusal,
                Some(SettingsRefusal::CredentialWriteFailed),
                "a real file-store migration failure (kind Other) must map to credential_write_failed"
            );
            assert!(
                error.message.contains(CREDENTIAL_STORE_UNAVAILABLE_ERROR),
                "the generic migration refusal message stays unchanged: {}",
                error.message
            );
        });
    }

    #[test]
    fn validation_snapshot_runs_pure_local_thinking_and_plaintext_sanitize_steps() {
        let mut model = legacy_model_fixture(
            "local-migration-m",
            ModelPreset::LocalVllm,
            "http://127.0.0.1:8000/v1",
            None,
            Some("off"),
        );
        model.api_key = "sk-plain-model-value".to_string();
        let mut prefs = UserPrefs::default();
        prefs.local_thinking_default_migrated = false;
        prefs.advanced.saved_models = vec![model];
        prefs.search.api_key = Some("sk-plain-search-value".to_string());

        let mut raw = serde_json::to_value(&prefs).expect("serialize fixture");
        raw["local_thinking_default_migrated"] = serde_json::json!(false);
        raw["advanced"]["saved_models"][0]["api_key"] = serde_json::json!("sk-plain-model-value");
        raw["search"]["api_key"] = serde_json::json!("sk-plain-search-value");
        let raw_text = serde_json::to_string(&raw).expect("serialize raw text");

        let snapshot = UserPrefs::validation_prefs_from_text(Some(&raw_text))
            .expect("valid fixture parses for validation");
        assert!(
            snapshot.local_thinking_default_migrated,
            "local-thinking migration flag is folded in memory"
        );
        assert_eq!(
            snapshot.advanced.saved_models[0].reasoning_effort, None,
            "machine-written local off is migrated in validation snapshot like load()"
        );
        assert!(
            snapshot.advanced.saved_models[0].api_key.is_empty(),
            "model plaintext api_key is stripped from validation snapshot"
        );
        assert!(
            snapshot.search.api_key.is_none(),
            "search plaintext api_key is stripped from validation snapshot"
        );
    }

    /// SavedModel fixture with only the fields the legacy-thinking-off
    /// migration reads; everything else at neutral defaults.
    fn legacy_model_fixture(
        id: &str,
        preset: ModelPreset,
        base_url: &str,
        vendor: Option<&str>,
        reasoning_effort: Option<&str>,
    ) -> SavedModel {
        SavedModel {
            auth_mode: None,
            id: id.into(),
            name: id.into(),
            alias: None,
            preset,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: reasoning_effort.map(str::to_string),
            model: "qwen3-32b".into(),
            base_url: base_url.into(),
            provider_kind: Some(
                match preset {
                    ModelPreset::OpenaiCompatible => MODEL_PROVIDER_KIND_CUSTOM,
                    _ => MODEL_PROVIDER_KIND_OFFICIAL_API,
                }
                .into(),
            ),
            vendor: vendor.map(str::to_string),
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        }
    }

    /// Pins each arm of the migration predicate individually, so a one-line
    /// relaxation cannot slip past the end-to-end load test (whose fixtures
    /// only exercise the arms on records the old UI could produce):
    /// LocalVllm strips regardless of base URL — yet the official-DeepSeek
    /// keep wins first — and the OpenaiCompatible strip requires a
    /// non-coding-plan kind, an empty vendor, and a local route.
    #[test]
    fn legacy_machine_written_local_thinking_off_predicate_arms() {
        let strips = |preset, base_url: &str, vendor: Option<&str>| {
            legacy_model_fixture("m", preset, base_url, vendor, Some("off"))
                .legacy_machine_written_local_thinking_off()
        };
        // LocalVllm: machine-written for every record, public URL included…
        assert!(strips(
            ModelPreset::LocalVllm,
            "http://127.0.0.1:8000/v1",
            None
        ));
        assert!(strips(
            ModelPreset::LocalVllm,
            "https://relay.example.com/v1",
            None
        ));
        // …but the official DeepSeek URL keep wins even for LocalVllm.
        assert!(!strips(
            ModelPreset::LocalVllm,
            "https://api.deepseek.com",
            None
        ));
        // OpenaiCompatible: local route with an empty vendor strips…
        assert!(strips(
            ModelPreset::OpenaiCompatible,
            "http://192.168.1.20:11434/v1",
            None
        ));
        // …a known vendor keeps even on a local route…
        assert!(!strips(
            ModelPreset::OpenaiCompatible,
            "http://192.168.1.20:11434/v1",
            Some("glm")
        ));
        // …a coding-plan kind keeps even on a local route…
        let mut coding_plan = legacy_model_fixture(
            "plan",
            ModelPreset::OpenaiCompatible,
            "http://127.0.0.1:8317/v1",
            None,
            Some("off"),
        );
        coding_plan.provider_kind = Some(MODEL_PROVIDER_KIND_CODING_PLAN.into());
        assert!(!coding_plan.legacy_machine_written_local_thinking_off());
        // …and only the exact machine-written value strips.
        let low = legacy_model_fixture(
            "m",
            ModelPreset::OpenaiCompatible,
            "http://192.168.1.20:11434/v1",
            None,
            Some("low"),
        );
        assert!(!low.legacy_machine_written_local_thinking_off());
    }

    /// #622: the settings page machine-wrote the local default `off` into
    /// every form-saved local record. The first post-#622 load must strip
    /// those (in memory AND on disk) while keeping every `off` the old form
    /// could not have written (public custom endpoints, vendor-tagged cloud
    /// routes, official cloud presets).
    #[test]
    fn load_migrates_legacy_local_thinking_off() {
        with_temp_home("pinvou3-prefs-legacy-thinking-off", || {
            let mut prefs = UserPrefs::default();
            // Machine-written population: must be stripped.
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "local-vllm",
                ModelPreset::LocalVllm,
                "http://127.0.0.1:8000/v1",
                None,
                Some("off"),
            ));
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "lan-endpoint",
                ModelPreset::OpenaiCompatible,
                "http://192.168.1.20:11434/v1",
                None,
                Some("off"),
            ));
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "docker-local",
                ModelPreset::OpenaiCompatible,
                "http://host.docker.internal:8080/v1",
                None,
                Some("off"),
            ));
            // Explicit populations: must be kept verbatim.
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "public-custom",
                ModelPreset::OpenaiCompatible,
                "https://gateway.example.com/v1",
                None,
                Some("off"),
            ));
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "vendor-glm",
                ModelPreset::OpenaiCompatible,
                "https://api.z.ai/api/paas/v4",
                Some("glm"),
                Some("off"),
            ));
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "cloud-deepseek",
                ModelPreset::Deepseek,
                "https://api.deepseek.com",
                None,
                Some("off"),
            ));
            prefs.advanced.active_model_id = Some("local-vllm".into());
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize legacy prefs"),
            )
            .expect("write legacy prefs");

            let loaded = UserPrefs::load();
            let effort_of = |id: &str| {
                loaded
                    .model_by_id(id)
                    .unwrap_or_else(|| panic!("model {id}"))
                    .reasoning_effort
                    .clone()
            };
            assert_eq!(effort_of("local-vllm"), None, "machine-written local off");
            assert_eq!(effort_of("lan-endpoint"), None, "LAN local off");
            assert_eq!(effort_of("docker-local"), None, "docker-alias local off");
            assert_eq!(
                effort_of("public-custom"),
                Some("off".into()),
                "public custom endpoint could not receive tiers pre-#622: off is explicit"
            );
            assert_eq!(
                effort_of("vendor-glm"),
                Some("off".into()),
                "vendor routes resolved to cloud providers with default high: off is explicit"
            );
            assert_eq!(
                effort_of("cloud-deepseek"),
                Some("off".into()),
                "official cloud presets always defaulted high: off is explicit"
            );

            // Key assertion: the migration (stripped values AND the marker) was
            // written back to disk, not just changed in memory.
            let persisted: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read migrated prefs"))
                    .expect("parse migrated prefs");
            assert_eq!(
                persisted["local_thinking_default_migrated"], true,
                "the marker must land on disk at the migrating load"
            );
            let models = persisted["advanced"]["saved_models"]
                .as_array()
                .expect("saved_models array");
            let local_on_disk = models
                .iter()
                .find(|model| model["id"] == "local-vllm")
                .expect("local model on disk");
            assert!(
                local_on_disk["reasoning_effort"].is_null(),
                "machine-written local off must be cleared on disk"
            );
            let vendor_on_disk = models
                .iter()
                .find(|model| model["id"] == "vendor-glm")
                .expect("vendor model on disk");
            assert_eq!(vendor_on_disk["reasoning_effort"], "off");
        });
    }

    /// Once the marker is set, a stored local `off` is an explicit
    /// post-upgrade choice: later loads must never strip it again.
    #[test]
    fn load_marker_blocks_second_thinking_off_migration() {
        with_temp_home("pinvou3-prefs-thinking-off-marker", || {
            let mut prefs = UserPrefs::default();
            prefs.local_thinking_default_migrated = true;
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "explicit-off",
                ModelPreset::LocalVllm,
                "http://127.0.0.1:8000/v1",
                None,
                Some("off"),
            ));
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize marked prefs"),
            )
            .expect("write marked prefs");

            let loaded = UserPrefs::load();
            assert_eq!(
                loaded
                    .model_by_id("explicit-off")
                    .expect("explicit off model")
                    .reasoning_effort,
                Some("off".into()),
                "an off saved after the migrating load is an explicit choice"
            );
        });
    }

    /// A settings file with no local models at all still gets its marker
    /// persisted at the first post-#622 load — otherwise a local model
    /// added (and explicitly set to off) after the upgrade would be
    /// stripped by the next load.
    #[test]
    fn load_persists_thinking_marker_without_local_models() {
        with_temp_home("pinvou3-prefs-thinking-marker-cloud-only", || {
            let mut prefs = UserPrefs::default();
            prefs.advanced.saved_models.push(legacy_model_fixture(
                "cloud-only",
                ModelPreset::Deepseek,
                "https://api.deepseek.com",
                None,
                Some("high"),
            ));
            let path = super::super::paths::settings_path();
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&prefs).expect("serialize prefs"),
            )
            .expect("write prefs");

            let loaded = UserPrefs::load();
            assert!(
                loaded.local_thinking_default_migrated,
                "marker set in memory even with nothing to migrate"
            );
            let persisted: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read prefs"))
                    .expect("parse prefs");
            assert_eq!(
                persisted["local_thinking_default_migrated"], true,
                "marker-only change must still be persisted"
            );
        });
    }

    #[test]
    fn remove_active_model_falls_back_to_first() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            id: "m2".into(),
            name: "Kimi".into(),
            alias: None,
            preset: ModelPreset::Kimi,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "kimi-k2.6".into(),
            base_url: "https://api.moonshot.cn/v1".into(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: None,
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });
        prefs.advanced.active_model_id = Some("m2".into());
        prefs.remove_model("m2");
        assert_eq!(prefs.advanced.active_model_id.as_deref(), Some("default"));
        assert!(prefs.model_by_id("m2").is_none());
    }

    #[test]
    fn saved_model_api_key_is_not_serialized() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        prefs.advanced.saved_models[0].api_key = "sk-test-secret-1234567890".into();
        prefs.advanced.custom_api_key = Some("sk-legacy-secret-1234567890".into());

        let json = serde_json::to_string(&prefs).unwrap();

        assert!(!json.contains("sk-test-secret"));
        assert!(!json.contains("sk-legacy-secret"));
        assert!(!json.contains("custom_api_key"));
    }

    #[test]
    fn saved_model_image_fields_default_for_legacy_json() {
        // 旧 settings.json 没有 image_capability_override / vision_model_id:
        // serde default 保证无感迁移 → Pinvou / None(设计 §6.3,阶段 C)。
        let legacy = r#"{
            "id": "m1",
            "name": "DeepSeek 线上",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com"
        }"#;
        let model: SavedModel = serde_json::from_str(legacy).expect("legacy SavedModel json");
        assert_eq!(
            model.image_capability_override,
            ImageCapabilityOverride::Pinvou
        );
        assert!(model.vision_model_id.is_none());

        // 显式值能序列化往返;vision_model_id 为 None 时不写入(保持 settings.json 干净)。
        let mut overridden = model.clone();
        overridden.image_capability_override = ImageCapabilityOverride::Enabled;
        overridden.vision_model_id = Some("vision-1".into());
        let json = serde_json::to_string(&overridden).unwrap();
        let back: SavedModel = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.image_capability_override,
            ImageCapabilityOverride::Enabled
        );
        assert_eq!(back.vision_model_id.as_deref(), Some("vision-1"));

        let json = serde_json::to_string(&model).unwrap();
        assert!(!json.contains("vision_model_id"));
    }

    #[test]
    fn saved_model_image_capability_unknown_value_falls_back_to_pinvou() {
        // 未知档位值(未来版本新增枚举后降级运行/手工编辑)必须落 Pinvou,
        // 而不是让整份 UserPrefs 反序列化失败——后者会让 `load` 整体回退
        // 默认值,此后任意一次设置写入把用户的全部模型条目与凭据引用覆盖。
        let future = r#"{
            "id": "m1",
            "name": "DeepSeek 线上",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com",
            "image_capability_override": "agentic_probe_v2"
        }"#;
        let model: SavedModel = serde_json::from_str(future).expect("unknown override value");
        assert_eq!(
            model.image_capability_override,
            ImageCapabilityOverride::Pinvou
        );
    }

    #[test]
    fn saved_model_image_capability_legacy_auto_migrates_to_pinvou() {
        // 已下线的「保存时检测」(auto)档:残留 settings.json 按 pinvou 决策迁移。
        let legacy = r#"{
            "id": "m1",
            "name": "DeepSeek 线上",
            "preset": "deepseek",
            "model": "deepseek-v4-pro",
            "base_url": "https://api.deepseek.com",
            "image_capability_override": "auto"
        }"#;
        let model: SavedModel = serde_json::from_str(legacy).expect("legacy auto override");
        assert_eq!(
            model.image_capability_override,
            ImageCapabilityOverride::Pinvou
        );
    }

    #[test]
    fn migrate_saved_model_plaintext_key_to_reference_with_memory_store() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        prefs.advanced.saved_models[0].api_key = "sk-model-secret-1234567890".into();

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 1);
        assert!(result.settings_sanitized);
        let model = &prefs.advanced.saved_models[0];
        let reference = model.credential_ref.clone().expect("credential reference");
        assert_eq!(model.credential_state, CredentialState::Configured);
        assert!(model.has_secret);
        assert!(model.api_key.is_empty());
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-model-secret-1234567890")
        );
    }

    #[test]
    fn validated_credential_reference_accepts_only_model_service_namespace() {
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let mut model = prefs.advanced.saved_models[0].clone();
        model.id = "m-ns".to_owned();
        assert_eq!(model.validated_credential_reference(), None);

        for foreign in [
            CredentialReference::for_search_provider("tavily"),
            CredentialReference::for_acp_provider("codex", "p1"),
        ] {
            model.credential_ref = Some(foreign);
            assert_eq!(
                model.validated_credential_reference(),
                None,
                "foreign-service pointers are ignored"
            );
        }

        let canonical = CredentialReference::for_model(&model.id);
        model.credential_ref = Some(canonical.clone());
        assert_eq!(model.validated_credential_reference(), Some(canonical));

        let noncanonical = CredentialReference {
            service: CredentialReference::for_model(&model.id).service,
            account: "legacy:custom-model-slot".to_owned(),
            version: 1,
        };
        model.credential_ref = Some(noncanonical.clone());
        assert_eq!(
            model.validated_credential_reference(),
            Some(noncanonical),
            "legacy noncanonical accounts in the model service stay honored"
        );

        model.credential_ref = Some(CredentialReference {
            account: String::new(),
            ..model.credential_reference()
        });
        assert_eq!(
            model.validated_credential_reference(),
            None,
            "an empty account is rejected (keyring Cred::build rejects it too)"
        );
    }

    #[test]
    fn normalize_credential_pointers_preserves_original_owner_on_load_and_ignores_invalid_version_claims()
     {
        crate::platform::test_support::with_temp_home("normalize-owner-preserved", || {
            let model_service = CredentialReference::for_model("m").service;
            let custom_ptr = |account: &str, version: u32| CredentialReference {
                service: model_service.clone(),
                account: account.to_string(),
                version,
            };
            let mut prefs = UserPrefs::default();
            prefs.migrate_models();
            let base = prefs.advanced.saved_models[0].clone();
            let row = |id: &str, reference: CredentialReference| {
                let mut r = base.clone();
                r.id = id.to_string();
                r.credential_ref = Some(reference);
                r
            };
            let shared_custom = custom_ptr("legacy:original-owner-custom", 1);
            prefs.advanced.saved_models = vec![
                row("owner-a", shared_custom.clone()),
                row("duplicate-b", shared_custom.clone()),
            ];
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_vec_pretty(&prefs).unwrap()).unwrap();

            let loaded = UserPrefs::load();
            assert_eq!(
                loaded
                    .model_by_id("owner-a")
                    .and_then(|m| m.validated_credential_reference()),
                Some(shared_custom.clone()),
                "load() must never detach the original owner from its custom pointer"
            );
            assert_eq!(
                loaded
                    .model_by_id("duplicate-b")
                    .and_then(|m| m.credential_ref.clone()),
                Some(CredentialReference::for_model("duplicate-b")),
                "the non-owner duplicate falls back to its own canonical slot"
            );
            let on_disk: UserPrefs =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                on_disk
                    .model_by_id("owner-a")
                    .and_then(|m| m.credential_ref.clone()),
                Some(shared_custom.clone()),
                "owner's on-disk credential_ref stays on its custom slot after load persist"
            );

            let mut p2 = UserPrefs::default();
            p2.migrate_models();
            let base2 = p2.advanced.saved_models[0].clone();
            let mut c_row = base2.clone();
            c_row.id = "impostor-c".into();
            c_row.credential_ref = Some(custom_ptr("legacy:d-valid-custom", 99));
            let mut d_row = base2;
            d_row.id = "valid-d".into();
            d_row.credential_ref = Some(custom_ptr("legacy:d-valid-custom", 1));
            p2.advanced.saved_models = vec![c_row, d_row];
            assert!(!p2.normalize_credential_pointers());
            assert_eq!(
                p2.model_by_id("valid-d")
                    .and_then(|m| m.credential_ref.clone()),
                Some(custom_ptr("legacy:d-valid-custom", 1)),
                "a version-99 invalid pointer never evicts a valid version-1 custom pointer"
            );
        });
    }

    #[test]
    fn normalize_credential_pointers_rewrites_sibling_claims_and_keeps_unclaimed() {
        let model_service = CredentialReference::for_model("m").service;
        let custom_ptr = |account: &str| CredentialReference {
            service: model_service.clone(),
            account: account.to_string(),
            version: 1,
        };
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let base = prefs.advanced.saved_models[0].clone();
        let model_row = |id: &str, reference: Option<CredentialReference>| {
            let mut row = base.clone();
            row.id = id.to_string();
            row.credential_ref = reference;
            row
        };
        let a_tracked = custom_ptr("legacy:model-a-slot");
        prefs.advanced.saved_models = vec![
            model_row("model-a", Some(a_tracked.clone())),
            model_row("model-b", Some(CredentialReference::for_model("model-a"))),
            model_row("model-c", Some(a_tracked.clone())),
            model_row("model-d", Some(custom_ptr(""))),
            model_row("model-e", Some(custom_ptr("legacy:unclaimed-model-e"))),
        ];

        let search_custom = |account: &str| CredentialReference {
            service: SearchProvider::Tavily.credential_reference().service,
            account: account.to_string(),
            version: 1,
        };
        let tavily_tracked = search_custom("legacy:tavily-custom-slot");
        prefs.search.credentials = [
            (
                SearchProvider::Tavily,
                SearchCredential {
                    credential_ref: Some(tavily_tracked.clone()),
                    has_secret: true,
                    ..Default::default()
                },
            ),
            (
                SearchProvider::Bocha,
                SearchCredential {
                    credential_ref: Some(SearchProvider::Tavily.credential_reference()),
                    has_secret: true,
                    ..Default::default()
                },
            ),
        ]
        .into_iter()
        .collect();

        assert!(prefs.normalize_credential_pointers());

        let reference_for = |prefs: &UserPrefs, id: &str| {
            prefs
                .model_by_id(id)
                .and_then(|model| model.validated_credential_reference())
        };
        assert_eq!(
            reference_for(&prefs, "model-b"),
            Some(CredentialReference::for_model("model-b"))
        );
        assert_eq!(
            reference_for(&prefs, "model-c"),
            Some(CredentialReference::for_model("model-c")),
            "a sibling's tracked noncanonical credential_ref account is also protected"
        );
        assert_eq!(
            reference_for(&prefs, "model-d"),
            Some(CredentialReference::for_model("model-d")),
            "an empty stored account normalizes to the model's canonical ref"
        );
        assert_eq!(
            reference_for(&prefs, "model-e"),
            Some(custom_ptr("legacy:unclaimed-model-e")),
            "an unclaimed legacy noncanonical account stays honored"
        );
        assert_eq!(
            reference_for(&prefs, "model-a"),
            Some(a_tracked.clone()),
            "the deterministic first claimant keeps its custom account so the original owner is never detached"
        );

        let bocha = &prefs.search.credentials[&SearchProvider::Bocha];
        assert_eq!(
            bocha.stored_reference(SearchProvider::Bocha),
            Some(SearchProvider::Bocha.credential_reference())
        );
        assert_eq!(
            prefs
                .search
                .credentials
                .get(&SearchProvider::Tavily)
                .and_then(|credential| credential.stored_reference(SearchProvider::Tavily)),
            Some(search_custom("legacy:tavily-custom-slot"))
        );

        // Bocha pointing at Tavily's TRACKED noncanonical slot must also fall back.
        prefs
            .search
            .credentials
            .get_mut(&SearchProvider::Bocha)
            .unwrap()
            .credential_ref = Some(tavily_tracked);
        assert!(prefs.normalize_credential_pointers());
        assert_eq!(
            prefs.search.credentials[&SearchProvider::Bocha]
                .replace_reference(SearchProvider::Bocha),
            SearchProvider::Bocha.credential_reference()
        );
        // Idempotent once clean.
        assert!(!prefs.normalize_credential_pointers());
    }

    /// The migration must not PRODUCE the declared+configured dual state
    /// the GUI's intercept and the CLI's keyless edit exist to dismantle
    /// (round-51 review): a record declaring `auth_mode: "none"` with a
    /// plaintext residue keeps the declaration, drops the residue with the
    /// file sanitize, and is marked missing — WITHOUT a keyring write, and
    /// a stale entry a pre-guard migration already put under the record's
    /// reference is left alone (the benign-orphan direction on the load
    /// path). This record has no tracked reference to carry; the sibling
    /// test below pins that an ALREADY-TRACKED reference is preserved so
    /// explicit clear can still remove its keyring entry.
    #[test]
    fn migrate_declared_keyless_record_drops_the_residue_without_a_keyring_write() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let reference = prefs.advanced.saved_models[0].credential_reference();
        store
            .set(&reference, "sk-earlier-migration")
            .expect("seed the stale dual-state entry");
        prefs.advanced.saved_models[0].auth_mode = Some("none".to_owned());
        prefs.advanced.saved_models[0].api_key = "sk-legacy-residue".to_owned();

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 0);
        assert_eq!(result.skipped_count, 1);
        assert!(result.settings_sanitized);
        assert!(result.failed_model_ids.is_empty());
        let model = &prefs.advanced.saved_models[0];
        assert!(
            model.declares_keyless_auth(),
            "the keyless declaration must be kept"
        );
        assert_eq!(model.credential_state, CredentialState::Missing);
        assert!(model.credential_ref.is_none());
        assert!(model.api_key.is_empty());
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-earlier-migration"),
            "the stale entry must be left alone, not deleted on load"
        );
    }

    /// Round-51 review: a declared-keyless record that already TRACKS a
    /// credential reference must keep that reference through migration even
    /// while its configured state is cleared — otherwise the retained
    /// keyring entry becomes untracked and a later explicit clear reports
    /// `unchanged` instead of deleting it. The migration still performs no
    /// keyring write/delete and drops the plaintext residue.
    #[test]
    fn migrate_declared_keyless_record_preserves_tracked_reference_for_explicit_clear() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let tracked = CredentialReference::for_model(&prefs.advanced.saved_models[0].id);
        store
            .set(&tracked, "sk-tracked-before-migration")
            .expect("seed the tracked entry");
        let model = &mut prefs.advanced.saved_models[0];
        model.auth_mode = Some("none".to_owned());
        model.api_key = "sk-legacy-residue".to_owned();
        model.credential_ref = Some(tracked.clone());
        model.credential_state = CredentialState::Configured;
        model.has_secret = true;

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 0);
        assert_eq!(result.skipped_count, 1);
        assert!(result.settings_sanitized);
        assert!(result.failed_model_ids.is_empty());
        let model = &prefs.advanced.saved_models[0];
        assert!(model.declares_keyless_auth());
        assert_eq!(model.credential_state, CredentialState::Missing);
        assert!(!model.has_secret);
        assert!(model.api_key.is_empty());
        assert_eq!(
            model.credential_ref,
            Some(tracked.clone()),
            "the tracked reference must survive migration so explicit clear can delete it"
        );
        assert_eq!(
            store.get(&tracked).unwrap().as_deref(),
            Some("sk-tracked-before-migration"),
            "the keyring entry is retained for the explicit clear lane"
        );
    }

    /// Round-51 review: the legacy PROFILE-LEVEL credential
    /// (`advanced.custom_api_key`) obeys the same declaration-wins rule as
    /// the per-model plaintext field. When the selected target declares
    /// keyless auth, migration must not write the keyring or stamp it
    /// configured; it drops the plaintext field and preserves any tracked
    /// reference for explicit cleanup.
    #[test]
    fn migrate_profile_level_custom_api_key_respects_declared_keyless_model() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        let tracked = CredentialReference::for_model(&prefs.advanced.saved_models[0].id);
        store
            .set(&tracked, "sk-tracked-profile")
            .expect("seed the tracked entry");
        prefs.advanced.active_model_id = Some(prefs.advanced.saved_models[0].id.clone());
        let model = &mut prefs.advanced.saved_models[0];
        model.auth_mode = Some("none".to_owned());
        model.credential_ref = Some(tracked.clone());
        model.credential_state = CredentialState::Configured;
        model.has_secret = true;
        prefs.advanced.custom_api_key = Some("sk-legacy-profile-secret".into());

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 0);
        assert_eq!(result.skipped_count, 1);
        assert!(result.settings_sanitized);
        assert!(result.failed_model_ids.is_empty());
        assert!(
            prefs.advanced.custom_api_key.is_none(),
            "the profile-level plaintext field must be dropped, not persisted"
        );
        let model = &prefs.advanced.saved_models[0];
        assert!(model.declares_keyless_auth());
        assert_eq!(model.credential_state, CredentialState::Missing);
        assert!(!model.has_secret);
        assert_eq!(
            model.credential_ref,
            Some(tracked.clone()),
            "the tracked reference must survive migration for explicit clear"
        );
        assert_eq!(
            store.get(&tracked).unwrap().as_deref(),
            Some("sk-tracked-profile"),
            "migration must not overwrite the keyring entry with the legacy profile key"
        );
    }

    #[test]
    fn migrate_custom_api_key_to_active_model_with_memory_store() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.advanced.model_preset = Some(ModelPreset::Deepseek);
        prefs.advanced.custom_api_key = Some("sk-custom-secret-1234567890".into());
        prefs.migrate_models();

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 1);
        assert!(result.settings_sanitized);
        assert!(prefs.advanced.custom_api_key.is_none());
        let model = prefs.active_model().expect("active model");
        let reference = model.credential_ref.clone().expect("credential reference");
        assert_eq!(model.credential_state, CredentialState::Configured);
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-custom-secret-1234567890")
        );
    }

    #[test]
    fn credential_migration_is_idempotent() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        prefs.advanced.saved_models[0].api_key = "sk-once-secret-1234567890".into();

        let first = prefs.migrate_plaintext_api_keys_with_store(&store);
        let second = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(first.migrated_count, 1);
        assert_eq!(second.migrated_count, 0);
        assert_eq!(second.failed_model_ids.len(), 0);
        assert!(!second.settings_sanitized);
        let model = &prefs.advanced.saved_models[0];
        assert!(model.api_key.is_empty());
        assert_eq!(model.credential_state, CredentialState::Configured);
    }

    #[test]
    fn prefs_roundtrip() {
        let prefs = UserPrefs {
            model_rate_limit_retry: deepseek_tui::config::RateLimitRetryPolicy {
                max_attempts: 7,
                ..Default::default()
            },
            theme: Theme::LiquidDark,
            color_scheme: ColorScheme::Dark,
            language: Language::En,
            memory_enabled: false,
            search: SearchPrefs::default(),
            notifications: NotificationPrefs::default(),
            pet: PetPrefs::default(),
            sidebar: SidebarPrefs::default(),
            // Non-default value: the round-trip assertion below proves the
            // field survives a serialize→deserialize cycle (default-true would
            // pass even if the field were dropped).
            chat: ChatPrefs {
                streaming_animation: false,
            },
            code_permission: CodePermissionPrefs::default(),
            mode_defaults: ModeDefaultPrefs::default(),
            voice_shortcut_enabled: false,
            global_shortcut_enabled: true,
            global_shortcut_accelerator: "control+alt+KeyP".to_string(),
            computer_use: ComputerUsePrefs::default(),
            local_thinking_default_migrated: false,
            advanced: AdvancedPrefs {
                allow_shell: Some(false),
                max_output_tokens: Some(8192),
                max_subagents: Some(2),
                ..Default::default()
            },
            disabled_builtin_features: Vec::new(),
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let parsed: UserPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.model_rate_limit_retry.max_attempts, 7);
        assert_eq!(parsed.theme, Theme::LiquidDark);
        assert_eq!(parsed.color_scheme, ColorScheme::Dark);
        assert_eq!(parsed.language, Language::En);
        assert!(!parsed.chat.streaming_animation);
        assert_eq!(parsed.advanced.allow_shell, Some(false));
        assert_eq!(parsed.advanced.max_output_tokens, Some(8192));
        // New fields round-trip verbatim too (whole-preferences writes must
        // not drop them — see ModeDefaultPrefs::design for the failure mode).
        assert!(parsed.global_shortcut_enabled);
        assert_eq!(parsed.global_shortcut_accelerator, "control+alt+KeyP");
    }

    #[test]
    fn prefs_partial_json_fills_defaults() {
        let json = r#"{"theme":"genesis"}"#;
        let prefs: UserPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(prefs.model_rate_limit_retry.max_attempts, 20);
        assert_eq!(prefs.theme, Theme::Genesis);
        assert_eq!(prefs.color_scheme, ColorScheme::System);
        assert_eq!(prefs.language, Language::ZhHans);
        // Missing global-shortcut fields take the serde defaults:
        // enabled OFF (opt-in) + the CmdOrCtrl alias default for the
        // accelerator (its per-field serde default).
        assert!(!prefs.global_shortcut_enabled);
        assert_eq!(
            prefs.global_shortcut_accelerator,
            DEFAULT_GLOBAL_SHORTCUT_ACCELERATOR
        );
        // Legacy settings.json without the builtin-feature field → defaults
        // to empty (all enabled), docs/builtin-toolset-contract.md §3.3.
        assert!(prefs.disabled_builtin_features.is_empty());
        #[cfg(target_os = "linux")]
        {
            assert!(!prefs.notifications.enabled);
            assert!(!prefs.notifications.task_completed);
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(prefs.notifications.enabled);
            assert!(prefs.notifications.task_completed);
        }
        assert!(prefs.advanced.allow_shell.is_none());
    }

    #[test]
    fn system_locale_maps_to_supported_language() {
        assert_eq!(
            Language::from_system_locale(Some("zh_CN.UTF-8")),
            Language::ZhHans
        );
        assert_eq!(
            Language::from_system_locale(Some("zh-Hant-TW")),
            Language::ZhHans
        );
        assert_eq!(Language::from_system_locale(Some("ja-JP")), Language::Ja);
        assert_eq!(Language::from_system_locale(Some("en-US")), Language::En);
        assert_eq!(Language::from_system_locale(Some("fr-FR")), Language::En);
        assert_eq!(Language::from_system_locale(None), Language::En);
    }

    #[test]
    fn missing_settings_uses_system_language() {
        let prefs = UserPrefs::parse_settings(None, Some("ja-JP"));
        assert_eq!(prefs.language, Language::Ja);
    }

    #[test]
    fn invalid_settings_never_allow_normalization_persist() {
        for (raw, locale, expected_language) in [
            ("{broken", "en-US", Language::En),
            (r#"{"language":42}"#, "ja-JP", Language::Ja),
        ] {
            let mut parsed = UserPrefs::parse_settings_with_state(Some(raw), Some(locale));
            assert_eq!(parsed.prefs.language, expected_language);
            assert!(!parsed.allow_normalization_persist);
            parsed.prefs.memory_enabled = true;
            let normalization_changed = parsed.prefs.enforce_memory_locale_policy();
            assert!(normalization_changed);
            assert!(!should_persist_normalization(
                parsed.allow_normalization_persist,
                true,
                normalization_changed,
            ));
        }
    }

    /// M2 read side: an unknown mode variant (written by a newer binary, or
    /// hand-edited) degrades that field to "never chosen" instead of failing
    /// the whole settings.json parse — a parse failure falls back to
    /// system-locale defaults for every unrelated preference and the next
    /// save durably rewrites them. The probe variant must not exist in ANY
    /// binary ("turbo"): "auto" is a legal variant for THIS binary — the
    /// writer never emits it into these fields, which is the store-level
    /// test's contract, not the deserializer's.
    #[test]
    fn unknown_mode_variant_degrades_to_never_chosen_not_whole_file_failure() {
        let parsed = UserPrefs::parse_settings_with_state(
            Some(
                r#"{"language":"en","mode_defaults":{"work":"turbo","design":"plan"},"code_permission":{"last_mode":"turbo","yolo_confirmed":true}}"#,
            ),
            Some("en-US"),
        );
        assert!(
            parsed.allow_normalization_persist,
            "a lenient field degradation is not a parse failure"
        );
        assert_eq!(parsed.prefs.mode_defaults.work, None);
        assert_eq!(
            parsed.prefs.mode_defaults.design,
            Some(crate::core::mode_state::SerializableMode::Plan)
        );
        assert_eq!(parsed.prefs.code_permission.last_mode, None);
        assert!(parsed.prefs.code_permission.yolo_confirmed);
    }

    /// M2 write side: the explicit-Auto serialization rides the `*_auto`
    /// companion flags; the legacy `last_mode`/`work` fields only ever
    /// serialize Plan/Yolo/null, so pre-tri-mode binaries keep parsing the
    /// file. Any reintroduction of `Some(Auto)` into the legacy fields turns
    /// the `"auto"`-free serialization red.
    #[test]
    fn auto_choice_serializes_via_companion_flags_not_legacy_vocabulary() {
        let mut cp = CodePermissionPrefs::default();
        cp.last_mode_auto = true;
        let json = serde_json::to_string(&cp).expect("serialize");
        assert!(json.contains("\"last_mode_auto\":true"), "{json}");
        assert!(json.contains("\"last_mode\":null"), "{json}");
        assert!(
            !json.contains("\"auto\""),
            "legacy vocabulary must never carry the auto literal: {json}"
        );

        let mut md = ModeDefaultPrefs::default();
        md.work_auto = true;
        let json = serde_json::to_string(&md).expect("serialize");
        assert!(json.contains("\"work_auto\":true"), "{json}");
        assert!(!json.contains("\"auto\""), "{json}");

        // Round-trip: the companion flags survive a save/load cycle.
        let (cp, md): (CodePermissionPrefs, ModeDefaultPrefs) =
            serde_json::from_str(&serde_json::to_string(&(cp, md)).expect("serialize"))
                .expect("round-trip");
        assert!(cp.last_mode_auto && md.work_auto);
    }

    /// Round-34 review L25: a hand-edited "auto" literal in the legacy lane
    /// fields must not survive a whole-document round-trip. First-party
    /// setters never write the literal, but any unrelated settings write
    /// re-persists the whole document — and a pre-tri-mode binary fails the
    /// WHOLE settings.json parse on that variant, falling back to locale
    /// defaults for every unrelated preference. The save-time fold moves the
    /// literal into the canonical companion pair (effective Auto preserved)
    /// while untouched fields — including the legacy `design` fold source —
    /// round-trip verbatim.
    #[test]
    fn hand_edited_auto_literal_folds_into_the_companion_pair_on_save() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-prefs-auto-literal-fold-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // Hand-edit shape: the literal in both legacy fields, companion flags
        // absent (exactly what a pre-fix dev build or a manual edit writes).
        std::fs::create_dir_all(
            super::super::paths::settings_path()
                .parent()
                .expect("settings dir"),
        )
        .expect("create settings dir");
        std::fs::write(
            super::super::paths::settings_path(),
            r#"{"language":"en","mode_defaults":{"work":"auto","design":"plan"},"code_permission":{"last_mode":"auto","yolo_confirmed":true}}"#,
        )
        .expect("seed hand-edited settings");

        // An unrelated write (the CLI `settings set …` shape) —
        // the round-trip that used to re-persist the literal. Search prefs
        // are inert under the save-time normalizations (memory state is
        // locale-policy-managed).
        UserPrefs::update_transaction(|prefs| {
            prefs.search.provider = SearchProvider::Tavily;
            Ok(())
        })
        .expect("unrelated transaction should save");

        let saved = std::fs::read_to_string(super::super::paths::settings_path())
            .expect("settings should exist");
        assert!(
            !saved.contains("\"auto\""),
            "the hand-edited literal must not survive a round-trip: {saved}"
        );
        let parsed = UserPrefs::load();
        assert!(
            parsed.mode_defaults.work.is_none() && parsed.mode_defaults.work_auto,
            "work must fold into the canonical companion pair"
        );
        assert!(
            parsed.code_permission.last_mode.is_none() && parsed.code_permission.last_mode_auto,
            "last_mode must fold into the canonical companion pair"
        );
        assert_eq!(
            parsed.mode_defaults.design,
            Some(crate::core::mode_state::SerializableMode::Plan),
            "the untouched design fold source must round-trip verbatim"
        );
        assert!(
            parsed.code_permission.yolo_confirmed,
            "unrelated fields must survive the whole-document write"
        );
        assert_eq!(
            parsed.search.provider,
            SearchProvider::Tavily,
            "the transaction's own change must land"
        );

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    #[test]
    fn missing_settings_do_not_allow_normalization_persist() {
        let parsed = UserPrefs::parse_settings_with_state(None, Some("en-US"));
        assert!(!parsed.allow_normalization_persist);
        assert!(!should_persist_normalization(
            parsed.allow_normalization_persist,
            true,
            true,
        ));
    }

    #[test]
    fn valid_settings_allow_existing_normalization_persist() {
        let mut parsed = UserPrefs::parse_settings_with_state(
            Some(r#"{"language":"en","memory_enabled":true}"#),
            Some("ja-JP"),
        );
        assert!(parsed.allow_normalization_persist);
        let normalization_changed = parsed.prefs.enforce_memory_locale_policy();
        assert!(normalization_changed);
        assert!(should_persist_normalization(
            parsed.allow_normalization_persist,
            true,
            normalization_changed,
        ));
    }

    #[test]
    fn settings_without_language_uses_system_language() {
        let prefs = UserPrefs::parse_settings(Some(r#"{"theme":"genesis"}"#), Some("ja-JP"));
        assert_eq!(prefs.theme, Theme::Genesis);
        assert_eq!(prefs.language, Language::Ja);
    }

    /// Old settings (no color_scheme key) derive the preference from the legacy
    /// effective appearance in `theme`, keeping the upgrade invisible; only a
    /// true fresh install (no settings.json → default branch) stays on System.
    #[test]
    fn legacy_settings_derive_color_scheme_from_theme() {
        for (raw, expected) in [
            (r#"{"theme":"genesis"}"#, ColorScheme::Dark),
            (r#"{"theme":"liquid-dark"}"#, ColorScheme::Dark),
            (r#"{"theme":"liquid-light"}"#, ColorScheme::Light),
        ] {
            let parsed = UserPrefs::parse_settings_with_state(Some(raw), Some("en-US"));
            assert_eq!(parsed.prefs.color_scheme, expected, "raw: {raw}");
            assert!(parsed.color_scheme_derived, "raw: {raw}");
            assert!(parsed.allow_normalization_persist, "raw: {raw}");
        }
    }

    /// An explicitly saved color_scheme (including system = follow the OS) is
    /// never overwritten by the theme derivation.
    #[test]
    fn explicit_color_scheme_is_never_rederived() {
        for (raw, expected) in [
            (
                r#"{"theme":"liquid-light","color_scheme":"system"}"#,
                ColorScheme::System,
            ),
            (
                r#"{"theme":"genesis","color_scheme":"light"}"#,
                ColorScheme::Light,
            ),
            (
                r#"{"theme":"genesis","color_scheme":"dark"}"#,
                ColorScheme::Dark,
            ),
        ] {
            let parsed = UserPrefs::parse_settings_with_state(Some(raw), Some("en-US"));
            assert_eq!(parsed.prefs.color_scheme, expected, "raw: {raw}");
            assert!(!parsed.color_scheme_derived, "raw: {raw}");
        }
    }

    /// Fresh install (no settings.json): color_scheme stays System and no
    /// normalization write-back fires.
    #[test]
    fn fresh_settings_keep_color_scheme_system() {
        let parsed = UserPrefs::parse_settings_with_state(None, Some("en-US"));
        assert_eq!(parsed.prefs.color_scheme, ColorScheme::System);
        assert!(!parsed.color_scheme_derived);
        assert!(!parsed.allow_normalization_persist);
    }

    /// load writes the derived value for old settings back exactly once so the
    /// file becomes self-describing; settings with an explicit color_scheme
    /// are never rewritten.
    #[test]
    fn load_persists_derived_color_scheme_once() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let temporary_home = std::env::temp_dir().join(format!(
            "pinvou3-prefs-color-scheme-derive-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&temporary_home);
        std::fs::create_dir_all(&temporary_home).expect("create temporary prefs home");
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &temporary_home) };

        let settings_path = super::super::paths::settings_path();
        std::fs::write(&settings_path, r#"{"theme":"liquid-light"}"#).expect("write legacy prefs");

        let loaded = UserPrefs::load();
        assert_eq!(loaded.color_scheme, ColorScheme::Light);
        let persisted = std::fs::read_to_string(&settings_path).expect("read normalized prefs");
        assert!(
            persisted.contains(r#""color_scheme": "light""#),
            "persisted: {persisted}"
        );

        // An explicitly saved system value is not rewritten by load.
        std::fs::write(
            &settings_path,
            r#"{"theme":"genesis","color_scheme":"system"}"#,
        )
        .expect("write explicit prefs");
        let loaded = UserPrefs::load();
        assert_eq!(loaded.color_scheme, ColorScheme::System);
        let persisted = std::fs::read_to_string(&settings_path).expect("read explicit prefs");
        let value: serde_json::Value = serde_json::from_str(&persisted).expect("parse persisted");
        assert_eq!(
            value.get("color_scheme").and_then(|v| v.as_str()),
            Some("system"),
            "persisted: {persisted}"
        );

        let _ = std::fs::remove_dir_all(&temporary_home);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    #[test]
    fn explicit_language_overrides_system_language() {
        let prefs = UserPrefs::parse_settings(Some(r#"{"language":"zh-Hans"}"#), Some("en-US"));
        assert_eq!(prefs.language, Language::ZhHans);
    }

    #[test]
    fn notification_prefs_default_matches_platform() {
        let prefs = UserPrefs::default();
        assert_eq!(prefs.notifications.enabled, !cfg!(target_os = "linux"));
        assert_eq!(
            prefs.notifications.task_completed,
            !cfg!(target_os = "linux")
        );
        assert_eq!(prefs.notifications.needs_input, !cfg!(target_os = "linux"));

        let json = r#"{"notifications":{"task_completed":false}}"#;
        let parsed: UserPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.notifications.enabled, !cfg!(target_os = "linux"));
        assert!(!parsed.notifications.task_completed);
        // An uncarried needs_input is likewise filled from the platform
        // Default and does not drift with partial patches.
        assert_eq!(parsed.notifications.needs_input, !cfg!(target_os = "linux"));
    }

    #[test]
    fn code_permission_defaults_and_legacy_json_compat() {
        // 默认：从未用过 code 模式（last_mode=None → 新建 code 会话默认 Plan）、未确认 yolo。
        let prefs = UserPrefs::default();
        assert!(prefs.code_permission.last_mode.is_none());
        assert!(!prefs.code_permission.yolo_confirmed);
        // Tri-mode safety: the ask-on-guardrail default is ON on every
        // default path — serde-missing field AND Default::default() (fresh
        // install / container spread) — the safe posture is a card on a
        // guardrail hit.
        assert!(prefs.code_permission.ask_on_guardrail_default);

        // 旧 settings.json 没有 code_permission 字段 → serde default 兼容读出。
        let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"genesis"}"#).unwrap();
        assert!(legacy.code_permission.last_mode.is_none());
        assert!(!legacy.code_permission.yolo_confirmed);
        assert!(legacy.code_permission.ask_on_guardrail_default);

        // 写过的值能回读（mode 与 get_mode_state 协议同用 snake_case）。
        let json = r#"{"code_permission":{"last_mode":"yolo","yolo_confirmed":true}}"#;
        let parsed: UserPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed.code_permission.last_mode,
            Some(SerializableMode::Yolo)
        );
        assert!(parsed.code_permission.yolo_confirmed);
        let serialized = serde_json::to_string(&parsed.code_permission).unwrap();
        assert!(serialized.contains("\"last_mode\":\"yolo\""));
        assert!(serialized.contains("\"yolo_confirmed\":true"));
        // An explicit opt-out round-trips (and the two default paths agree:
        // a written object without the field still reads true, above).
        let opted_out: UserPrefs =
            serde_json::from_str(r#"{"code_permission":{"ask_on_guardrail_default":false}}"#)
                .unwrap();
        assert!(!opted_out.code_permission.ask_on_guardrail_default);
    }

    #[test]
    fn language_serializes_as_bcp47_tag() {
        assert_eq!(
            serde_json::to_string(&Language::ZhHans).unwrap(),
            r#""zh-Hans""#
        );
        assert_eq!(serde_json::to_string(&Language::En).unwrap(), r#""en""#);
        assert_eq!(serde_json::to_string(&Language::Ja).unwrap(), r#""ja""#);
    }

    #[test]
    fn locale_tag_helper() {
        assert_eq!(Language::ZhHans.locale_tag(), "zh-Hans");
        assert_eq!(Language::En.locale_tag(), "en");
        assert_eq!(Language::Ja.locale_tag(), "ja");
    }

    #[test]
    fn speech_recognition_locale_maps_to_speech_framework_ids() {
        // macOS Speech 框架的 locale 必须是它支持的 BCP 47 标识;
        // 与 UI 语言保持一致,避免「中文 UI 但英文识别」错配。
        assert_eq!(Language::ZhHans.speech_recognition_locale(), "zh-CN");
        assert_eq!(Language::En.speech_recognition_locale(), "en-US");
        assert_eq!(Language::Ja.speech_recognition_locale(), "ja-JP");
    }

    #[test]
    fn memory_is_only_available_for_zh_hans() {
        assert!(Language::ZhHans.supports_memory());
        assert!(!Language::En.supports_memory());
        assert!(!Language::Ja.supports_memory());

        let mut english = UserPrefs {
            language: Language::En,
            memory_enabled: true,
            ..Default::default()
        };
        assert!(english.enforce_memory_locale_policy());
        assert!(!english.memory_enabled);

        let mut japanese = UserPrefs {
            language: Language::Ja,
            memory_enabled: true,
            ..Default::default()
        };
        assert!(japanese.enforce_memory_locale_policy());
        assert!(!japanese.memory_enabled);

        let mut chinese = UserPrefs {
            language: Language::ZhHans,
            memory_enabled: true,
            ..Default::default()
        };
        assert!(!chinese.enforce_memory_locale_policy());
        assert!(chinese.memory_enabled);
    }

    #[test]
    fn language_ja_roundtrip() {
        let json = r#"{"theme":"genesis","language":"ja"}"#;
        let prefs: UserPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(prefs.language, Language::Ja);
    }

    #[test]
    fn search_prefs_default_is_bing_no_key() {
        let p = SearchPrefs::default();
        assert_eq!(p.provider, SearchProvider::Bing);
        assert!(p.api_key.is_none());
    }

    #[test]
    fn search_prefs_roundtrip_with_metaso_key() {
        let prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Metaso,
                api_key: Some("mk-user-own-key".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let parsed: UserPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.search.provider, SearchProvider::Metaso);
        assert!(parsed.search.api_key.is_none());
        assert!(!json.contains("mk-user-own-key"));
    }

    #[test]
    fn search_prefs_normalized_api_key_treats_blank_as_none() {
        for raw in [None, Some(String::new()), Some("   \n\t ".to_string())] {
            let prefs = SearchPrefs {
                provider: SearchProvider::Metaso,
                api_key: raw,
                ..Default::default()
            };
            assert!(prefs.normalized_api_key().is_none());
        }

        let prefs = SearchPrefs {
            provider: SearchProvider::Metaso,
            api_key: Some("  mk-user-key  ".to_string()),
            ..Default::default()
        };
        assert_eq!(prefs.normalized_api_key().as_deref(), Some("mk-user-key"));
    }

    #[test]
    fn prefs_save_normalizes_blank_search_api_key_on_disk() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-prefs-save-normalize-{}",
            std::process::id()
        ));
        // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Metaso,
                api_key: Some(" \n\t ".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        prefs.save_unlocked().expect("prefs should save");

        let saved = std::fs::read_to_string(super::super::paths::settings_path())
            .expect("settings should exist");
        let parsed: UserPrefs = serde_json::from_str(&saved).expect("settings should parse");
        assert_eq!(parsed.search.provider, SearchProvider::Metaso);
        assert!(parsed.search.api_key.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    #[test]
    fn concurrent_model_and_search_transactions_preserve_both_changes() {
        use std::sync::{Arc, Barrier};

        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let old_home = std::env::var_os("PINVOU3_HOME");
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-prefs-concurrent-update-{}-{}",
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
        let model_barrier = Arc::clone(&barrier);
        let model_thread = std::thread::spawn(move || {
            model_barrier.wait();
            UserPrefs::update_transaction(|prefs| {
                let mut model = prefs.advanced.saved_models[0].clone();
                model.id = "concurrent-model".to_string();
                model.name = "Concurrent model".to_string();
                // A genuinely new identity: the id-reconcile arm keys on
                // model+endpoint, and this test exercises the concurrent
                // save semantics, not identity dedup.
                model.base_url = format!("{}/alt", model.base_url.trim_end_matches('/'));
                let _ = prefs.upsert_model(model);
                Ok(())
            })
            .expect("model transaction should save");
        });

        let search_barrier = Arc::clone(&barrier);
        let search_thread = std::thread::spawn(move || {
            search_barrier.wait();
            UserPrefs::update_transaction(|prefs| {
                prefs.search.provider = SearchProvider::Tavily;
                prefs.search.enabled_providers = vec![SearchProvider::Bing, SearchProvider::Tavily];
                Ok(())
            })
            .expect("search transaction should save");
        });

        barrier.wait();
        model_thread.join().expect("model thread should finish");
        search_thread.join().expect("search thread should finish");

        let saved = UserPrefs::load();
        assert!(saved.model_by_id("concurrent-model").is_some());
        assert_eq!(saved.search.provider, SearchProvider::Tavily);
        assert!(
            saved
                .search
                .enabled_providers
                .contains(&SearchProvider::Tavily)
        );

        let _ = std::fs::remove_dir_all(&tmp);
        match old_home {
            // SAFETY: holding the crate-level ENV_LOCK (acquired on this test's first line); env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above; restore-side removal serialized under ENV_LOCK.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }

    #[test]
    fn migrate_search_plaintext_key_to_provider_credential() {
        let store = MemoryCredentialStore::default();
        let mut prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Metaso,
                api_key: Some("mk-search-secret-1234567890".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(result.migrated_count, 1);
        assert!(result.settings_sanitized);
        assert!(prefs.search.api_key.is_none());
        let credential = prefs
            .search
            .credentials
            .get(&SearchProvider::Metaso)
            .expect("metaso credential");
        let reference = credential
            .credential_ref
            .clone()
            .expect("credential reference");
        assert_eq!(credential.credential_state, CredentialState::Configured);
        assert!(credential.has_secret);
        assert!(credential.api_key.is_empty());
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("mk-search-secret-1234567890")
        );
    }

    #[test]
    fn migrate_search_delete_action_defers_the_keyring_delete() {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let mut prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Tavily,
                credentials: [(
                    SearchProvider::Tavily,
                    SearchCredential {
                        credential_ref: Some(SearchProvider::Tavily.credential_reference()),
                        credential_state: CredentialState::Configured,
                        has_secret: true,
                        credential_action: Some(CredentialEditAction::Delete),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            ..Default::default()
        };

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        assert_eq!(
            result.deferred_search_deletes,
            vec![SearchProvider::Tavily.credential_reference()],
            "the delete action must defer the provider's credential reference"
        );
        assert_eq!(result.migrated_count, 0);
        assert!(result.settings_sanitized);
        let credential = &prefs.search.credentials[&SearchProvider::Tavily];
        assert_eq!(credential.credential_state, CredentialState::Missing);
        assert!(credential.credential_ref.is_none());
        assert!(
            store.ops().is_empty(),
            "no keyring call may run inside the migration: {:?}",
            store.ops()
        );
    }

    #[test]
    fn migrate_search_delete_action_defers_the_synthesized_reference() {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let mut prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Tavily,
                credentials: [(
                    SearchProvider::Tavily,
                    SearchCredential {
                        credential_state: CredentialState::Configured,
                        has_secret: true,
                        credential_action: Some(CredentialEditAction::Delete),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            ..Default::default()
        };

        let result = prefs.migrate_plaintext_api_keys_with_store(&store);

        // No stored reference: the Delete arm must fall back to the
        // provider's deterministic reference, so the deferred delete still
        // targets the keyring entry a prior set created.
        assert_eq!(
            result.deferred_search_deletes,
            vec![SearchProvider::Tavily.credential_reference()],
            "the fallback must synthesize the provider's credential reference"
        );
        assert!(result.settings_sanitized);
        let credential = &prefs.search.credentials[&SearchProvider::Tavily];
        assert_eq!(credential.credential_state, CredentialState::Missing);
        assert!(credential.credential_ref.is_none());
        assert!(
            store.ops().is_empty(),
            "no keyring call may run inside the migration: {:?}",
            store.ops()
        );
    }

    #[test]
    fn refresh_skips_credential_entries_without_a_reference() {
        let store = crate::platform::credential_store::RecordingCredentialStore::new();
        let mut prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Tavily,
                credentials: [(
                    SearchProvider::Tavily,
                    SearchCredential {
                        credential_state: CredentialState::Missing,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            ..Default::default()
        };

        // A ref-less entry is what the deferred Delete arm leaves behind.
        // The refresh must NOT probe the keyring for it: probing by the
        // provider's deterministic reference would mark the entry Configured
        // while its secret is still queued for post-commit deletion — the
        // configured-but-secretless state the deferral exists to prevent.
        prefs.refresh_credential_states_with_store(&store);

        assert!(
            store.ops().is_empty(),
            "the refresh must not touch the keyring for a ref-less entry: {:?}",
            store.ops()
        );
        let credential = &prefs.search.credentials[&SearchProvider::Tavily];
        assert_eq!(credential.credential_state, CredentialState::Missing);
    }

    /// Round-51 review: a `get` miss served by the file fallback (the OS
    /// keyring unreachable) must classify as `Unavailable`, not `Missing` —
    /// a false `missing`/`has_secret: false` is exactly what a script might
    /// act on by overwriting a key the store still holds (the value lanes'
    /// `os_keyring_unreachable` doctrine, now on the state lanes too).
    #[test]
    fn refresh_classifies_a_fallback_miss_as_unavailable_not_missing() {
        let mut prefs = UserPrefs::default();
        let _ = prefs.upsert_model(SavedModel {
            auth_mode: None,
            id: "m1".to_string(),
            name: "M1".to_string(),
            alias: None,
            preset: ModelPreset::Deepseek,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: Some(crate::platform::credential_store::CredentialReference {
                service: crate::platform::credential_store::CredentialReference::for_model("m1")
                    .service,
                account: "m1".to_string(),
                version: 1,
            }),
            credential_state: CredentialState::Missing,
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        });
        prefs.refresh_credential_states_with_store(&FallbackStore);
        assert_eq!(
            prefs.advanced.saved_models[0].credential_state,
            CredentialState::Unavailable,
            "an unreachable-keyring miss must read as Unavailable"
        );
    }

    /// The SEARCH loop's twin of the models-loop pin above: its identical
    /// fallback-miss → Unavailable arm needs its own pin, so a regression
    /// to `Missing` cannot sneak back into one loop while the other stays
    /// honest.
    #[test]
    fn refresh_classifies_a_search_fallback_miss_as_unavailable_not_missing() {
        let mut prefs = UserPrefs {
            search: SearchPrefs {
                provider: SearchProvider::Tavily,
                credentials: [(
                    SearchProvider::Tavily,
                    SearchCredential {
                        credential_ref: Some(SearchProvider::Tavily.credential_reference()),
                        credential_state: CredentialState::Missing,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        prefs.refresh_credential_states_with_store(&FallbackStore);
        assert_eq!(
            prefs.search.credentials[&SearchProvider::Tavily].credential_state,
            CredentialState::Unavailable,
            "an unreachable-keyring miss on the search lane must read as Unavailable"
        );
    }

    /// Round-5 review: the env-override stamp used to land on EVERY record
    /// with no declaration check, so with the override variable exported a
    /// keyless-declared entry displayed `EnvOverride` for a route no code
    /// path reads a credential for (and a residual reference displayed
    /// `Configured`) — defeating the keyless-aware display helper that
    /// `get_effective_model_config` feeds from this same state. A declared
    /// record must keep its persisted record state and cost zero store
    /// reads; undeclared records keep both old legs (reverse direction).
    #[test]
    fn refresh_leaves_declared_records_at_their_record_state() {
        with_temp_home("pinvou3-prefs-refresh-keyless", || {
            let _restore = crate::platform::test_support::EnvRestore::capture(&[
                super::MODEL_API_KEY_ENV_OVERRIDE,
            ]);
            let store = crate::platform::credential_store::RecordingCredentialStore::new();
            let reference =
                crate::platform::credential_store::CredentialReference::for_model("default");

            // Two records with identical residual state; only the migrated
            // one declares keyless (the hand-edited settings.json dual state
            // the review found). The clone keeps the full literal valid.
            let mut prefs = UserPrefs::default();
            prefs.migrate_models();
            let mut undeclared = prefs.advanced.saved_models[0].clone();
            undeclared.id = "undeclared-record".into();
            undeclared.name = "Env".into();
            undeclared.auth_mode = None;
            // A genuinely new identity (see the concurrent test): this test
            // exercises per-record credential state, not identity dedup.
            undeclared.base_url = format!("{}/env", undeclared.base_url.trim_end_matches('/'));
            let _ = prefs.upsert_model(undeclared);
            for record in prefs.advanced.saved_models.iter_mut() {
                record.credential_ref = Some(reference.clone());
                record.credential_state = CredentialState::Configured;
                record.has_secret = true;
                if record.id != "undeclared-record" {
                    record.auth_mode = Some("none".to_string());
                }
            }
            let declared = prefs.advanced.saved_models[0].id.clone();

            // Leg 1 — override exported: the declared record keeps its
            // record state (Configured is truthful: a residual secret IS
            // stored, it is just never read); the undeclared record flips
            // to EnvOverride as before.
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are
            // serialized in-process.
            unsafe { std::env::set_var(super::MODEL_API_KEY_ENV_OVERRIDE, "x") };
            let before = store.ops().len();
            prefs.refresh_credential_states_with_store(&store);
            let ops = &store.ops()[before..];
            let declared_state = prefs
                .model_by_id(&declared)
                .expect("declared record present")
                .credential_state;
            let undeclared_state = prefs
                .model_by_id("undeclared-record")
                .expect("undeclared record present")
                .credential_state;
            // SAFETY: with_temp_home holds ENV_LOCK; env writes are
            // serialized in-process.
            unsafe { std::env::remove_var(super::MODEL_API_KEY_ENV_OVERRIDE) };
            assert_eq!(
                declared_state,
                CredentialState::Configured,
                "a declared record must keep its record state under an exported override"
            );
            assert_eq!(
                undeclared_state,
                CredentialState::EnvOverride,
                "an undeclared record keeps the env-override classification"
            );
            assert!(
                !ops.iter().any(|op| op.starts_with("get")),
                "a declared record must cost no store read: {ops:?}"
            );

            // Leg 2 — no override: the declared record is still untouched
            // (no store probe for the residual reference), while the
            // undeclared record's reference resolves through the store.
            let before = store.ops().len();
            prefs.refresh_credential_states_with_store(&store);
            let ops = &store.ops()[before..];
            let declared_state = prefs
                .model_by_id(&declared)
                .expect("declared record present")
                .credential_state;
            let undeclared_state = prefs
                .model_by_id("undeclared-record")
                .expect("undeclared record present")
                .credential_state;
            assert_eq!(
                declared_state,
                CredentialState::Configured,
                "a declared record keeps its record state with no override either"
            );
            assert_eq!(
                undeclared_state,
                CredentialState::Missing,
                "an undeclared record resolves through the store (empty store: Missing)"
            );
            assert!(
                ops.iter().filter(|op| op.starts_with("get")).count() == 1,
                "only the undeclared record's reference is probed: {ops:?}"
            );
        });
    }

    #[test]
    fn search_prefs_partial_json_fills_defaults() {
        // 老的 settings.json 没 search 字段 → 默认 Bing/None,不破坏向前兼容。
        let json = r#"{"theme":"genesis","language":"zh-Hans"}"#;
        let prefs: UserPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(prefs.search.provider, SearchProvider::Bing);
        assert!(prefs.search.api_key.is_none());
    }

    /// 回归:credential_ref 存在但存储里是空值时,credential_state 必须是 Missing,
    /// 不能被假阳性地标成 Configured(根因:macOS Keychain 存空值 + 旧 sanitize 盲置)。
    #[test]
    fn refresh_does_not_mark_configured_when_store_value_is_empty() {
        use crate::platform::credential_store::{CredentialReference, MemoryCredentialStore};

        // 存储里有 credential_ref 指向的条目,但值为空字符串。
        let store = MemoryCredentialStore::default();
        let reference = CredentialReference::for_model("default");
        store.set(&reference, "").unwrap(); // 空值!

        let mut prefs = UserPrefs::default();
        prefs.migrate_models();
        // 模拟"之前保存过 key"的状态:有 ref + state 曾被标 Configured。
        let model = &mut prefs.advanced.saved_models[0];
        model.credential_ref = Some(reference);
        model.credential_state = CredentialState::Configured;
        model.has_secret = true;

        // refresh 真实回读 → 发现空值 → 标 Missing。
        prefs.refresh_credential_states_with_store(&store);
        // sanitize 不应再把 Missing 盲改回 Configured(这是之前的 bug)。
        prefs.sanitize_plaintext_api_keys();

        let model = &prefs.advanced.saved_models[0];
        assert_eq!(
            model.credential_state,
            CredentialState::Missing,
            "空值存储不应被标为 Configured(假阳性会导致云端调用拿空 key → 401)"
        );
        assert!(!model.has_secret);
    }

    #[test]
    fn disk_policy_fallback_is_whole_policy_and_direct_decode_stays_strict() {
        for bad in [
            serde_json::json!(null),
            serde_json::json!("wrong-type"),
            serde_json::json!([0]),
            serde_json::json!(true),
            serde_json::json!({"max_attempts": 1.5}),
            serde_json::json!({"recovery_budget_secs": 86401}),
            serde_json::json!({"max_attempts": -1}),
            serde_json::json!({"max_attempts": 0}),
            serde_json::json!({"max_attempts": 1001}),
            serde_json::json!({"max_attempts": 7, "recovery_budget_secs": 0,
                               "initial_delay_secs": 2, "max_delay_secs": 9}),
            serde_json::json!({"initial_delay_secs": 10, "max_delay_secs": 9}),
            serde_json::json!({"max_delay_secs": 86401}),
        ] {
            let mut doc = serde_json::to_value(UserPrefs::default()).unwrap();
            doc["theme"] = serde_json::json!("liquid-dark");
            doc["color_scheme"] = serde_json::json!("dark");
            doc["language"] = serde_json::json!("ja");
            doc["chat"]["streaming_animation"] = serde_json::json!(false);
            doc["model_rate_limit_retry"] = bad;
            // File-only fallback must never become a lenient Deserialize impl.
            assert!(serde_json::from_value::<UserPrefs>(doc.clone()).is_err());
            let raw = serde_json::to_string(&doc).unwrap();
            let parsed = UserPrefs::parse_settings_with_state(Some(&raw), Some("en-US"));
            assert!(parsed.allow_normalization_persist);
            assert_eq!(parsed.prefs.theme, Theme::LiquidDark);
            assert_eq!(parsed.prefs.language, Language::Ja);
            assert!(!parsed.prefs.chat.streaming_animation);
            let got = serde_json::to_value(&parsed.prefs.model_rate_limit_retry).unwrap();
            assert_eq!(
                got,
                serde_json::json!({"max_attempts":20,
                "recovery_budget_secs":600,"initial_delay_secs":5,"max_delay_secs":60})
            );
        }
        // A different invalid known setting must retain its old whole-document failure.
        let parsed = UserPrefs::parse_settings_with_state(
            Some(r#"{"language":42,"model_rate_limit_retry":{"max_attempts":0}}"#),
            Some("en-US"),
        );
        assert!(!parsed.allow_normalization_persist);
        // Positive controls: absence, partial valid and boundary valid policies.
        for (policy, expected_attempts) in [
            // The pinned decoder already accepts an empty sequence as defaults.
            (serde_json::json!([]), 20),
            (serde_json::json!({}), 20),
            (serde_json::json!({"max_attempts":7}), 7),
            (
                serde_json::json!({"max_attempts":1,"recovery_budget_secs":1,
                 "initial_delay_secs":1,"max_delay_secs":1}),
                1,
            ),
            (
                serde_json::json!({"max_attempts":1000,"recovery_budget_secs":86400,
                 "initial_delay_secs":86400,"max_delay_secs":86400}),
                1000,
            ),
        ] {
            let doc = serde_json::json!({"language":"ja","model_rate_limit_retry":policy});
            assert!(serde_json::from_value::<UserPrefs>(doc.clone()).is_ok());
            let raw = serde_json::to_string(&doc).unwrap();
            let parsed = UserPrefs::parse_settings_with_state(Some(&raw), Some("en-US"));
            assert!(parsed.allow_normalization_persist);
            assert_eq!(parsed.prefs.language, Language::Ja);
            assert_eq!(
                parsed.prefs.model_rate_limit_retry.max_attempts,
                expected_attempts
            );
        }
    }

    #[test]
    fn invalid_disk_policy_keeps_failed_credential_migration_and_write_refusal() {
        with_temp_home("prefs-policy-migration-failed", || {
            let _restore = crate::platform::test_support::EnvRestore::capture(&[
                "CODEWHALE_SECRET_BACKEND",
                "CODEWHALE_HOME",
                "HOME",
                "DEEPSEEK_API_KEY",
            ]);
            // SAFETY: with_temp_home owns ENV_LOCK; EnvRestore restores before it drops.
            unsafe {
                std::env::set_var("CODEWHALE_SECRET_BACKEND", "file");
                std::env::set_var("CODEWHALE_HOME", "relative-broken-home");
                std::env::set_var("HOME", "relative-broken-home");
                std::env::remove_var("DEEPSEEK_API_KEY");
            }
            let mut doc = serde_json::to_value(legacy_local_alias_prefs()).unwrap();
            doc["model_rate_limit_retry"] = serde_json::json!({"max_attempts":0});
            // Production serializer intentionally skips plaintext; this edit models a legacy file.
            doc["advanced"]["saved_models"][0]["api_key"] =
                serde_json::json!("synthetic-legacy-test-key");
            let before = serde_json::to_vec_pretty(&doc).unwrap();
            let path = super::super::paths::settings_path();
            std::fs::write(&path, &before).unwrap();
            let loaded = UserPrefs::load();
            assert_eq!(loaded.active_model().unwrap().id, "local-model");
            assert!(loaded.active_model().unwrap().alias.is_none());
            assert_eq!(loaded.model_rate_limit_retry.max_attempts, 20);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            let mut mutation_called = false;
            let result = UserPrefs::update_transaction(|prefs| {
                mutation_called = true;
                prefs.theme = Theme::LiquidLight;
                Ok(())
            });
            assert!(result.is_err());
            assert!(
                !mutation_called,
                "migration gate must refuse before mutation"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
        });
    }
}

#[cfg(test)]
mod validation_detail_tests {
    use super::*;

    #[test]
    fn validation_load_detail_separates_missing_loaded_io_and_degraded() {
        crate::platform::test_support::with_temp_home("prefs-validation-detail", || {
            let path = crate::platform::paths::settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();

            assert!(matches!(
                UserPrefs::load_for_validation_detail(),
                SettingsValidationLoad::Missing
            ));
            assert!(UserPrefs::load_for_validation().is_some());
            assert!(matches!(
                scheduled_prefs_gate(),
                ScheduledPrefsGate::Healthy(_)
            ));

            std::fs::write(&path, r#"{"language":"zh-Hans","memory_enabled":true}"#).unwrap();
            match UserPrefs::load_for_validation_detail() {
                SettingsValidationLoad::Loaded(prefs) => {
                    assert_eq!(prefs.language, Language::ZhHans);
                }
                other => panic!("expected Loaded, got {other:?}"),
            }

            std::fs::write(&path, b"\xff\xfe\xfd").unwrap();
            assert!(matches!(
                UserPrefs::load_for_validation_detail(),
                SettingsValidationLoad::Degraded
            ));
            assert!(UserPrefs::load_for_validation().is_none());

            std::fs::write(&path, "{ bad").unwrap();
            assert!(matches!(
                UserPrefs::load_for_validation_detail(),
                SettingsValidationLoad::Degraded
            ));
            assert_eq!(std::fs::read(&path).unwrap(), b"{ bad");

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::write(&path, "{}").unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
                struct RestoreMode(std::path::PathBuf);
                impl Drop for RestoreMode {
                    fn drop(&mut self) {
                        let _ = std::fs::set_permissions(
                            &self.0,
                            std::fs::Permissions::from_mode(0o644),
                        );
                    }
                }
                let restore = RestoreMode(path.clone());
                if std::fs::read(&path).is_err() {
                    match UserPrefs::load_for_validation_detail() {
                        SettingsValidationLoad::IoError(error) => {
                            assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
                        }
                        other => panic!("expected IoError for mode 000, got {other:?}"),
                    }
                    assert!(UserPrefs::load_for_validation().is_none());
                }
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
                drop(restore);
            }
        });
    }

    #[test]
    fn scheduled_prefs_gate_evidence_requires_regular_file_and_source_absence() {
        crate::platform::test_support::with_temp_home("scheduled-gate-evidence", || {
            let path = crate::platform::paths::settings_path();
            let parent = path.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&parent).unwrap();

            let fake_dir = parent.join("settings.json.corrupt-directory");
            std::fs::create_dir_all(&fake_dir).unwrap();
            assert!(
                matches!(scheduled_prefs_gate(), ScheduledPrefsGate::Healthy(_)),
                "a directory named settings.json.corrupt-* must not latch evidence"
            );
            std::fs::remove_dir(&fake_dir).unwrap();

            let evidence = parent.join("settings.json.corrupt-20261222T000000");
            std::fs::write(&evidence, b"old corrupt bytes").unwrap();
            let gate = scheduled_prefs_gate();
            assert!(matches!(gate, ScheduledPrefsGate::QuarantinedAbsent));
            let message = gate.refusal_message("refusing the create").unwrap();
            assert!(message.contains("settings read degraded"), "{message}");
            assert!(message.contains("quarantined"), "{message}");
            assert!(message.contains("save settings or restart"), "{message}");
            assert!(!message.contains("remove settings.json"), "{message}");

            // Writing a fresh valid settings.json heals the gate even while
            // the historical evidence copy is retained.
            std::fs::write(&path, "{}").unwrap();
            assert!(matches!(
                scheduled_prefs_gate(),
                ScheduledPrefsGate::Healthy(_)
            ));
            std::fs::remove_file(&path).unwrap();
            assert!(matches!(
                scheduled_prefs_gate(),
                ScheduledPrefsGate::QuarantinedAbsent
            ));
        });
    }

    /// Round-32 982 P2: an absent settings.json beside a parent that permits
    /// lookup (`+x`) but not enumeration (`-r`) must NOT read as a clean
    /// first install. The old probe collapsed a failed `read_dir` into
    /// "no evidence", so a real `settings.json.corrupt-*` copy behind a
    /// lookup-only directory admitted synthesized defaults into the
    /// scheduler. The gate now propagates the indeterminate probe as its own
    /// refusal instead of guessing. Entry/file-type errors propagate through
    /// the same tri-state (see `scheduled_quarantine_evidence_probe`); only
    /// the enumeration failure is reproducible without root privilege.
    #[test]
    #[cfg(unix)]
    fn scheduled_prefs_gate_refuses_when_quarantine_evidence_cannot_be_enumerated() {
        use std::os::unix::fs::PermissionsExt as _;
        crate::platform::test_support::with_temp_home(
            "scheduled-gate-evidence-lookup-only",
            || {
                let path = crate::platform::paths::settings_path();
                let parent = path.parent().unwrap().to_path_buf();
                std::fs::create_dir_all(&parent).unwrap();

                let evidence = parent.join("settings.json.corrupt-20270101T000000");
                std::fs::write(&evidence, b"old corrupt bytes").unwrap();
                struct RestoreMode(std::path::PathBuf);
                impl Drop for RestoreMode {
                    fn drop(&mut self) {
                        let _ = std::fs::set_permissions(
                            &self.0,
                            std::fs::Permissions::from_mode(0o755),
                        );
                    }
                }
                std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o300)).unwrap();
                let _restore = RestoreMode(parent.clone());

                // Soft root guard (the same pattern as the mode-000 probe
                // above): root bypasses the mode bits, so the scenario is
                // not reproducible there and the assertions must not fire.
                if std::fs::read_dir(&parent).is_ok() {
                    eprintln!("skipped: running with privileges that bypass directory modes");
                    return;
                }

                // The absent main file itself is still stat-able through the
                // execute bit (lookup works), so the validation read really
                // is Missing and only the enumeration is denied.
                assert!(
                    !path.exists(),
                    "the scenario needs settings.json absent behind the lookup-only parent"
                );
                let gate = scheduled_prefs_gate();
                assert!(
                    matches!(gate, ScheduledPrefsGate::QuarantineEvidenceUnknown),
                    "an unenumerable parent must refuse instead of admitting defaults: {gate:?}"
                );
                let message = gate.refusal_message("refusing the scheduled fire").unwrap();
                assert!(message.contains("settings read degraded"), "{message}");
                assert!(
                    message.contains("could not be enumerated"),
                    "the refusal names the unresolvable evidence probe: {message}"
                );
                assert!(
                    message.contains("do not treat this as a fresh install"),
                    "the refusal must explicitly deny the clean-first-install reading: {message}"
                );

                // Restoring enumeration heals the probe back to the settled
                // verdict (evidence present).
                drop(_restore);
                assert!(matches!(
                    scheduled_prefs_gate(),
                    ScheduledPrefsGate::QuarantinedAbsent
                ));
            },
        );
    }
}
