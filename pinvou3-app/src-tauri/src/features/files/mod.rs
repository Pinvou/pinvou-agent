pub mod attachment_upload;
pub mod file_ingest;
pub(crate) mod file_watcher;
pub(crate) mod limits;
mod platform;

/// Hard read bound for artifact TEXT files, shared by the viewer lane
/// (`app::commands::artifacts::read_artifact_text`) and the review lane
/// (`features::review` summon feed): a text artifact is read into a String
/// before serialization/IPC, so tens-of-MB reads are a memory spike + UI
/// freeze. Lives here (features tier) because commands may depend on
/// features, never the reverse (architecture guard: rust_feature_depends_on_app).
pub(crate) const MAX_ARTIFACT_TEXT_BYTES: u64 = 50 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::MAX_ARTIFACT_TEXT_BYTES;

    /// Value pin: the artifact-text bound is named by the limits audit and has
    /// two consumers (the viewer lane and the review summon feed), but the
    /// wiring pins hold for any value and the behavioural tests take the
    /// constant as input — so nothing else catches a silent resize. Mirrors
    /// the image lane's 25 MB pin.
    #[test]
    fn artifact_text_byte_cap_stays_at_50_mib() {
        assert_eq!(MAX_ARTIFACT_TEXT_BYTES, 50 * 1024 * 1024);
    }
}
