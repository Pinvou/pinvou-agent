//! The credential bookkeeping the GUI save and the CLI save share.
//!
//! Both entry points write a secret BEFORE the preferences commit and must
//! undo that write when the commit fails — without touching a secret a
//! concurrent writer committed for the same reference in the meantime. This
//! module consolidates the COMMIT-FAILURE restore shared by the GUI model and
//! search saves, the CLI model add/edit/search-set lanes, remote knowledge,
//! and IMA (the capture, the restore record, and the peer-guarded undo). The
//! CLI `models edit` mutate-error rollback also routes through
//! `restore_credential_after_failed_commit` here; provider Replace and
//! KeepExisting-with-key capture and commit-failure restore also call into this
//! module (only provider-specific take-back/Delete divergence guards stay local
//! in `providers/mod.rs`). All
//! callers of this helper share the non-CAS peer-guard residuals stated on
//! `restore_credential_after_failed_commit` (guard read and restoring
//! set/delete are separate per-key acquisitions, and the comparison is
//! value-blind to an identical-value peer write).
//! One in-transaction writer is still OUTSIDE the contract: the
//! plaintext-migration arms inside `prepare_prefs_for_save` write the
//! keyring with a bare `store.set`. The GUI persist lanes (general/web/
//! search) arm `capture_search_replace_restores` before the migration —
//! including the legacy top-level `search.api_key` promotion and the stored
//! search pointers — and CLI `settings search set` captures/restores its
//! Replace write through this module; the same load-time migration also
//! runs inside every other CLI transaction (and in the GUI transaction's
//! load preamble), where its model- AND search-side writes are equally
//! un-restored — so a commit that fails after such a write leaves the
//! migrated entry in place — the benign direction (the file keeps the
//! plaintext key and the next load re-migrates the same slot), tracked with
//! the #992 follow-ups. The wording each lane reports stays at the call
//! site: the GUI classifies its refusals and collapses recovery failures to
//! the store's own message, and the CLI maps failures onto message clauses
//! (exit-code classification is independent in `prefs_error`).

use crate::platform::credential_store::{CredentialReference, CredentialStore};

/// A captured working secret to restore when the preferences commit fails
/// after a Replace overwrote it: restoring keeps the saved model's credential
/// working instead of silently switching it to the key the failed save wrote.
#[derive(Clone)]
pub enum CredentialRestore {
    /// A Replace overwrote a working secret — restore the previous value.
    Previous {
        reference: CredentialReference,
        previous: String,
        /// The value this save wrote under `reference`; the restore only
        /// undoes OUR write.
        written: String,
    },
    /// Round-36 review (zhuowp P2 / J P2): when the previous-secret capture
    /// READ ran, the reference was verified ABSENT before the save wrote it
    /// — a failed commit must DELETE the newly written entry, or the
    /// reported failure still leaves the resolved credential working (the
    /// prior absence, including the empty-prior-configuration case, is
    /// preserved by the rollback).
    /// Scope, stated honestly: Absent covers BOTH a verified absence (the
    /// capture read ran and answered `None` on a reachable keyring — the GUI
    /// Replace arm over a previously empty slot and fresh ids) and a first-key
    /// carve-out that ASSUMES absence on an unreachable miss (the GUI/CLI
    /// search first key and the CLI add lane, where the fresh-key carve-out
    /// proceeds on an ambiguous `None` miss). On a reachable backend the peer
    /// guard deletes only the `written` value this save put in place.
    Absent {
        reference: CredentialReference,
        /// The value this save wrote under `reference`; the restore only
        /// undoes OUR write.
        written: String,
    },
}

impl CredentialRestore {
    /// The restore record for a save that wrote `written` under
    /// `reference`, having captured `previous`. None means NO previous
    /// secret was captured — the reference was verified absent, or the
    /// lane's capture gate skipped the read; either way there is nothing
    /// to restore, only this save's own write to undo.
    pub fn for_write(
        reference: CredentialReference,
        previous: Option<String>,
        written: String,
    ) -> Self {
        match previous {
            Some(previous) => Self::Previous {
                reference,
                previous,
                written,
            },
            None => Self::Absent { reference, written },
        }
    }
}

impl std::fmt::Debug for CredentialRestore {
    // `previous`/`written` are LIVE keyring secrets; the derived Debug
    // printed both verbatim, so any future `log::debug!` of a restore
    // record would leak working credentials into `~/.pinvou3/logs`
    // (round-51 review). The reference names stay — settings.json already
    // writes them to disk.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Previous { reference, .. } => f
                .debug_struct("Previous")
                .field("reference", reference)
                .field("previous", &"<redacted>")
                .field("written", &"<redacted>")
                .finish(),
            Self::Absent { reference, .. } => f
                .debug_struct("Absent")
                .field("reference", reference)
                .field("written", &"<redacted>")
                .finish(),
        }
    }
}

/// The outcome of the authoritative previous-secret read.
#[derive(Clone, PartialEq)]
pub enum PreviousCredential {
    /// A working secret was read.
    Present(String),
    /// The reference was verified absent.
    Absent,
    /// The read itself failed; the message is the store's own wording.
    ReadFailed(String),
    /// The read missed, but the OS keyring is unreachable — a miss cannot be
    /// trusted to mean "absent" then.
    Unreachable,
}

impl std::fmt::Debug for PreviousCredential {
    // `Present` holds the live secret; same redaction rationale as
    // `CredentialRestore`'s Debug. `ReadFailed` keeps the message — it is
    // the store's own redacted user wording.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Present(_) => f.debug_tuple("Present").field(&"<redacted>").finish(),
            Self::Absent => write!(f, "Absent"),
            Self::ReadFailed(message) => f.debug_tuple("ReadFailed").field(message).finish(),
            Self::Unreachable => write!(f, "Unreachable"),
        }
    }
}

/// Reads the secret a Replace would overwrite, AUTHORITATIVELY (the plain
/// `get` answers the process-local VALUE_CACHE, which survives other
/// processes' committed writes for the same reference and would capture a
/// stale value).
///
/// A read ERROR never collapses into "no previous secret": the replacement
/// would then proceed without a restore record, and a failed commit would
/// leave the working credential replaced by the key the failed save wrote.
/// The caller refuses in that case, before any keyring effect.
pub fn capture_previous_credential(
    store: &dyn CredentialStore,
    reference: &CredentialReference,
) -> PreviousCredential {
    match store.get_authoritative(reference) {
        Ok(Some(value)) => PreviousCredential::Present(value),
        Ok(None) => {
            if store.os_keyring_unreachable(reference) {
                PreviousCredential::Unreachable
            } else {
                PreviousCredential::Absent
            }
        }
        Err(error) => PreviousCredential::ReadFailed(error.user_message()),
    }
}

/// Why a commit-failure restore could not be applied.
#[derive(Clone, Debug)]
pub enum CredentialRestoreFailure {
    /// The peer check could not read the backend.
    PeerCheck(String),
    /// Restoring the previous value failed.
    Restore(String),
    /// Deleting the newly written entry failed.
    Delete(String),
}

/// Undoes the write a failed preferences commit left behind.
///
/// The restore is narrowed to the value THIS call wrote (`written`): a peer
/// rotation landing in the window must not be rolled back to a stale secret,
/// so a reference that no longer holds what this call wrote is left untouched.
/// The comparison reads the BACKEND (`get_authoritative`), never the plain
/// `get`: this process's VALUE_CACHE was populated by this very write, so a
/// cached read always answers `written` and the guard could never fire.
/// A read error propagates (`CredentialRestoreFailure::PeerCheck`), so an
/// unverifiable reference is never overwritten.
///
/// Residual, the same unclosable sub-window the CLI's
/// `rollback_keyring_write` doc discloses: the guard read and the restoring
/// set/delete are two separate per-key acquisitions, so a NON-flock writer
/// (Keychain Access, a direct codewhale-secrets client) can still commit in
/// between — the settings flock serializes only app writers (GUI, CLI).
/// The guard is also VALUE-blind to an identical-value peer commit: a peer
/// that wrote the byte-identical secret in the window is indistinguishable
/// from "our write still there", so the Previous arm would restore the
/// stale pre-save value over it (the Absent arm would delete it). Inherent
/// to value-compare without a keyring CAS; named here so the sub-case is
/// not rediscovered as a bug.
pub fn restore_credential_after_failed_commit(
    store: &dyn CredentialStore,
    restore: &CredentialRestore,
) -> Result<(), CredentialRestoreFailure> {
    let (reference, previous, written) = match restore {
        CredentialRestore::Previous {
            reference,
            previous,
            written,
        } => (reference, Some(previous.as_str()), written.as_str()),
        CredentialRestore::Absent { reference, written } => (reference, None, written.as_str()),
    };
    let current = store
        .get_authoritative(reference)
        .map_err(|error| CredentialRestoreFailure::PeerCheck(error.user_message()))?;
    if current.as_deref() != Some(written) {
        // A concurrent writer moved the reference: leave it alone.
        return Ok(());
    }
    match previous {
        Some(previous) => {
            if previous == written {
                // Guard already verified current == written: identical value
                // needs no extra keyring write (avoids a duplicate ACL prompt).
                return Ok(());
            }
            store
                .set(reference, previous)
                .map_err(|error| CredentialRestoreFailure::Restore(error.user_message()))
        }
        None => store
            .delete(reference)
            .map_err(|error| CredentialRestoreFailure::Delete(error.user_message())),
    }
}

/// The refusal sentence for a previous secret that could not be VERIFIED
/// because the OS keyring is unreachable — byte-identical on both sides, so
/// the existing substring assertions hold wherever it is reported.
pub const PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE: &str = "the previous credential could not be verified because the OS keyring is unreachable; refusing to replace it — the saved configuration is left unchanged; restore OS keychain access and retry once the OS keyring is reachable";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::credential_store::RecordingCredentialStore;

    /// The four capture lanes: present, verified-absent, honest-miss
    /// (unreachable keyring), and a read failure that must NOT collapse
    /// into "no previous secret".
    #[test]
    fn capture_reports_present_absent_unreachable_and_read_failures() {
        let reference = CredentialReference::for_model("capture-lanes");
        let label = format!("{}:{}", reference.service, reference.account);

        // Absent: an authoritative miss on a reachable keyring.
        let store = RecordingCredentialStore::new();
        assert_eq!(
            capture_previous_credential(&store, &reference),
            PreviousCredential::Absent
        );

        // Present: an existing working secret is read authoritatively.
        let store = RecordingCredentialStore::new();
        store.seed(&label, "sk-live");
        assert_eq!(
            capture_previous_credential(&store, &reference),
            PreviousCredential::Present("sk-live".to_owned())
        );

        // Unreachable: a miss cannot be trusted when the OS keyring is
        // down (the honest-miss rule).
        let store = RecordingCredentialStore::new();
        store.set_keyring_unreachable();
        assert_eq!(
            capture_previous_credential(&store, &reference),
            PreviousCredential::Unreachable
        );

        // ReadFailed: a read error never means "absent".
        let store = RecordingCredentialStore::new();
        store.fail_get();
        assert_eq!(
            capture_previous_credential(&store, &reference),
            PreviousCredential::ReadFailed("injected get failure".to_owned())
        );
    }

    /// The absent arm on a matching backend: the failed commit's own write
    /// is deleted, through the BACKEND read (a plain cache-served `get`
    /// would answer this call's own write and make the guard unfalsifiable).
    #[test]
    fn restore_deletes_what_the_failed_commit_wrote_when_absent_before() {
        let reference = CredentialReference::for_model("restore-absent");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(reference.clone(), None, "sk-ours".to_owned());
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");

        restore_credential_after_failed_commit(&store, &restore)
            .expect("the restore deletes this call's own write");

        let ops = store.ops();
        assert!(
            ops.iter().any(|op| op == "get_authoritative"),
            "the guard must read the BACKEND, not the cache: {ops:?}"
        );
        assert!(
            ops.iter().any(|op| op.starts_with("delete:")),
            "the absent arm must DELETE this call's write: {ops:?}"
        );
        assert_eq!(
            store.get(&reference).unwrap(),
            None,
            "the failed save's entry must be gone"
        );
    }

    /// The previous arm on a matching backend: the working secret the
    /// failed Replace overwrote is put back.
    #[test]
    fn restore_restores_the_previous_secret_when_it_still_matches() {
        let reference = CredentialReference::for_model("restore-previous");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(
            reference.clone(),
            Some("sk-previous".to_owned()),
            "sk-ours".to_owned(),
        );
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");

        restore_credential_after_failed_commit(&store, &restore)
            .expect("the restore puts the previous secret back");

        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-previous"),
            "the previous secret must be restored"
        );
    }

    /// The peer guard: a reference a concurrent writer moved must be left
    /// alone — not deleted, not reverted to the stale capture. The peer
    /// lands backend-only right after this call's own `set`, so a guard
    /// reading the plain cache-served `get` would answer `sk-ours`,
    /// wrongly match, and delete the peer's secret — which turns this pin
    /// red.
    #[test]
    fn restore_leaves_a_peer_committed_secret_alone() {
        let reference = CredentialReference::for_model("restore-peer");
        let label = format!("{}:{}", reference.service, reference.account);
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(reference.clone(), None, "sk-ours".to_owned());
        store.arm_peer_commit_after_set(&label, "sk-peer");
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");

        restore_credential_after_failed_commit(&store, &restore)
            .expect("leaving a peer's secret alone is not an error");

        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-peer"),
            "the peer's committed secret must survive the restore"
        );
    }

    /// The Previous arm obeys the same peer guard (round-51 review): a peer
    /// rotation landing backend-only after this save's overwrite must
    /// survive — the stale captured previous must NOT be restored over it.
    /// Reverting the guard to a cache-served `get` turns this pin red (the
    /// cache still answers this save's own write, so the stale restore
    /// would match and clobber the peer).
    #[test]
    fn restore_previous_arm_leaves_a_peer_committed_secret_alone() {
        let reference = CredentialReference::for_model("restore-previous-peer");
        let label = format!("{}:{}", reference.service, reference.account);
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(
            reference.clone(),
            Some("sk-previous".to_owned()),
            "sk-ours".to_owned(),
        );
        store.arm_peer_commit_after_set(&label, "sk-peer");
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");

        restore_credential_after_failed_commit(&store, &restore)
            .expect("leaving a peer's secret alone is not an error");

        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("sk-peer"),
            "the peer's committed rotation must survive the Previous-arm restore"
        );
    }

    /// The guard read is the AUTHORITATIVE lane (round-51 review): this
    /// call's own write populated the process cache, so a plain `get` would
    /// always answer `written` and the peer guard could never fire. The op
    /// log must show the guard going through `get_authoritative` and no
    /// plain cache-served read classifying it.
    #[test]
    fn restore_guard_reads_authoritatively() {
        let reference = CredentialReference::for_model("restore-authoritative");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(reference.clone(), None, "sk-ours".to_owned());
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");

        restore_credential_after_failed_commit(&store, &restore)
            .expect("the verified-absent restore deletes this call's own write");

        assert!(
            store.ops().iter().any(|op| op == "get_authoritative"),
            "the peer guard must read the BACKEND, not the cache: {:?}",
            store.ops()
        );
        assert!(
            store.ops().iter().all(|op| op != "get"),
            "no plain cache-served read may classify the guard: {:?}",
            store.ops()
        );
    }

    /// A backend read failure aborts the restore: an unverifiable
    /// reference is never overwritten or deleted.
    #[test]
    fn restore_reports_a_peer_check_read_failure_instead_of_restoring() {
        let reference = CredentialReference::for_model("restore-peercheck");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(reference.clone(), None, "sk-ours".to_owned());
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");
        store.fail_get();

        match restore_credential_after_failed_commit(&store, &restore) {
            Err(CredentialRestoreFailure::PeerCheck(message)) => {
                assert_eq!(message, "injected get failure");
            }
            other => panic!("expected a PeerCheck failure, got {other:?}"),
        }
        assert!(
            store.ops().iter().all(|op| !op.starts_with("delete:")),
            "an unverifiable reference must not be deleted: {:?}",
            store.ops()
        );
    }

    /// A failed delete is reported as the `Delete` variant, not swallowed.
    #[test]
    fn restore_reports_a_failed_delete() {
        let reference = CredentialReference::for_model("restore-delete-failure");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(reference.clone(), None, "sk-ours".to_owned());
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");
        store.fail_delete();

        match restore_credential_after_failed_commit(&store, &restore) {
            Err(CredentialRestoreFailure::Delete(message)) => {
                assert_eq!(message, "injected delete failure");
            }
            other => panic!("expected a Delete failure, got {other:?}"),
        }
    }

    /// A failed previous-secret restore is reported as the `Restore`
    /// variant, not swallowed.
    #[test]
    fn restore_reports_a_failed_previous_restore() {
        let reference = CredentialReference::for_model("restore-failure");
        let store = RecordingCredentialStore::new();
        let restore = CredentialRestore::for_write(
            reference.clone(),
            Some("sk-previous".to_owned()),
            "sk-ours".to_owned(),
        );
        store
            .set(&reference, "sk-ours")
            .expect("seed the lane's write");
        store.fail_set();

        match restore_credential_after_failed_commit(&store, &restore) {
            Err(CredentialRestoreFailure::Restore(message)) => {
                assert_eq!(message, "injected set failure");
            }
            other => panic!("expected a Restore failure, got {other:?}"),
        }
    }

    /// The capture-to-arm mapping: a captured previous selects the
    /// `Previous` arm, a miss selects `Absent` — the shape both call sites
    /// build through this constructor.
    #[test]
    fn for_write_maps_the_capture_to_the_restore_arms() {
        let reference = CredentialReference::for_model("for-write");

        match CredentialRestore::for_write(reference.clone(), Some("p".to_owned()), "w".to_owned())
        {
            CredentialRestore::Previous {
                reference: restored,
                previous,
                written,
            } => {
                assert_eq!(
                    (restored.service, restored.account),
                    (reference.service.clone(), reference.account.clone())
                );
                assert_eq!(previous, "p");
                assert_eq!(written, "w");
            }
            other => panic!("expected the Previous arm, got {other:?}"),
        }

        match CredentialRestore::for_write(reference.clone(), None, "w".to_owned()) {
            CredentialRestore::Absent {
                reference: restored,
                written,
            } => {
                assert_eq!(
                    (restored.service, restored.account),
                    (reference.service.clone(), reference.account.clone())
                );
                assert_eq!(written, "w");
            }
            other => panic!("expected the Absent arm, got {other:?}"),
        }
    }

    /// The custom Debug impls must never print live secret material: a
    /// revert to `#[derive(Debug)]` turns this pin red.
    #[test]
    fn debug_redacts_live_secret_material() {
        let reference = CredentialReference::for_model("debug-redaction");
        let previous = CredentialRestore::Previous {
            reference: reference.clone(),
            previous: "sk-previous-secret-value".to_owned(),
            written: "sk-written-secret-value".to_owned(),
        };
        let rendered = format!("{previous:?}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(!rendered.contains("sk-previous-secret-value"), "{rendered}");
        assert!(!rendered.contains("sk-written-secret-value"), "{rendered}");

        let absent = CredentialRestore::Absent {
            reference,
            written: "sk-absent-secret-value".to_owned(),
        };
        let rendered = format!("{absent:?}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(!rendered.contains("sk-absent-secret-value"), "{rendered}");

        let capture = PreviousCredential::Present("sk-captured-secret-value".to_owned());
        let rendered = format!("{capture:?}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(!rendered.contains("sk-captured-secret-value"), "{rendered}");
    }
}
