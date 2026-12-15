//! The credential bookkeeping the GUI save and the CLI save share.
//!
//! Both entry points write a secret BEFORE the preferences commit and must
//! undo that write when the commit fails — without touching a secret a
//! concurrent writer committed for the same reference in the meantime. The
//! rules live here so the two copies cannot drift; the wording each lane
//! reports stays at the call site (the GUI classifies its refusals, the CLI
//! maps them onto exit codes). The peer guards these rules consolidate date
//! to the round-36/37 review fixes; #993 made the GUI's own IMA guard
//! reachable and this module is where the CLI lanes now share it.

use crate::platform::credential_store::{CredentialReference, CredentialStore};

/// A captured working secret to restore when the preferences commit fails
/// after a Replace overwrote it: restoring keeps the saved model's credential
/// working instead of silently switching it to the key the failed save wrote.
#[derive(Clone, Debug)]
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
    /// Scope, stated honestly (review round-5): Absent is only carried for
    /// shapes whose capture gate ran the read — shapes that skip it (a
    /// fresh id or a stock-row conversion on the GUI; the CLI add lane)
    /// assume absence without one — the peer guard still deletes only what
    /// this save wrote, but an orphaned pre-existing secret sitting at the
    /// reference is overwritten without capture (tracked in #992).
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
    /// lane never read it for a fresh record; either way there is nothing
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

/// The outcome of the authoritative previous-secret read.
#[derive(Clone, Debug, PartialEq)]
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
        Some(previous) => store
            .set(reference, previous)
            .map_err(|error| CredentialRestoreFailure::Restore(error.user_message())),
        None => store
            .delete(reference)
            .map_err(|error| CredentialRestoreFailure::Delete(error.user_message())),
    }
}

/// The refusal sentence for a previous secret that could not be VERIFIED
/// because the OS keyring is unreachable — byte-identical on both sides, so
/// the existing substring assertions hold wherever it is reported.
pub const PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE: &str = "the previous credential could not be verified because the OS keyring is unreachable; refusing to replace it — the saved configuration is left unchanged";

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
}
