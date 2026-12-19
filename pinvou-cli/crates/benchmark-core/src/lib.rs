mod adapter;
mod contracts;
mod error;
mod event;
mod manifest;
mod private_prediction;
mod report;
mod runner;
mod security;
mod service;
mod store;
#[cfg(windows)]
mod windows_private_acl;
#[cfg(any(windows, test))]
mod windows_private_acl_policy;

pub use adapter::BenchmarkAdapter;
pub use contracts::*;
pub use error::{BenchmarkError, Result};
pub(crate) use event::{RunEvent, RunEventKind};
pub use manifest::{ModelIdentity, RunManifest};
pub(crate) use private_prediction::ScorerView;
pub use private_prediction::{PrivatePredictionContentType, PrivatePredictionPayload};
pub use report::{ReportArtifact, publish_markdown_report, publish_score_json};
pub use runner::{NativeAgentRunner, TaskRunner};
pub use service::{BenchmarkService, RunSummary};
pub use store::{RecoveredRun, RunStore};

#[cfg(windows)]
#[doc(hidden)]
pub use windows_private_acl::{
    ace_flags as windows_private_acl_ace_flags, apply_and_verify as apply_windows_private_acl,
};
