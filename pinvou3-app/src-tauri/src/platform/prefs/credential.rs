//! The credential bookkeeping the GUI save and the CLI save share.
//!
//! Both entry points write a secret BEFORE the preferences commit and must
//! undo that write when the commit fails — without touching a secret a
//! concurrent writer committed for the same reference in the meantime. The
//! rules live here so the two copies cannot drift; the wording each lane
//! reports stays at the call site (the GUI classifies its refusals, the CLI
//! maps them onto exit codes).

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
    /// The restore record for a Replace that wrote `written` under
    /// `reference`, having captured `previous` (None = verified absent).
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
#[derive(Clone, Debug)]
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
/// The two halves of the record have different owners. The prior-state half
/// (`previous` / `Absent`) is a CALLER guarantee this function cannot
/// re-establish: it must come from `capture_previous_credential`'s
/// authoritative read taken BEFORE the failing write, because once the write
/// has landed the overwritten state is gone and unverifiable here. The
/// current-state half IS verified here: the restore is narrowed to the value
/// THIS call wrote (`written`) — a peer rotation landing in the window must
/// not be rolled back to a stale secret, so a reference that no longer holds
/// what this call wrote is left untouched.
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
        } => (reference, Some(previous.clone()), written.clone()),
        CredentialRestore::Absent { reference, written } => (reference, None, written.clone()),
    };
    let current = store
        .get_authoritative(reference)
        .map_err(|error| CredentialRestoreFailure::PeerCheck(error.user_message()))?;
    if current.as_deref() != Some(written.as_str()) {
        // A concurrent writer moved the reference: leave it alone.
        return Ok(());
    }
    match previous {
        Some(previous) => store
            .set(reference, &previous)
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
