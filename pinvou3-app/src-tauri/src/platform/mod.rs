pub mod app_events;
pub(crate) mod capabilities;
pub mod connector_lock;
pub mod connector_skills;
pub mod connector_state;
pub mod credential_store;
#[cfg(target_os = "macos")]
pub(crate) mod cursor;
pub(crate) mod download;
pub(crate) mod encoding;
pub(crate) mod filesystem;
pub(crate) mod hashing;
pub(crate) mod notifications;
pub(crate) mod os;
pub mod path_policy;
pub mod paths;
pub mod prefs;
pub(crate) mod process;
pub(crate) mod process_resources;
// Targeted re-exports: the module itself stays crate-private, but the CLI
// reaches the shared process/drain primitives across the crate boundary
// (`pinvou3_lib::platform::...`) so both surfaces resolve commands, kill
// trees, reap children, and drain capped output identically. Item-level `pub`
// inside a `pub(crate)` module is capped at crate visibility, so without these
// re-exports the external consumer cannot name the paths.
pub use process::{
    DRAIN_GRACE, REAP_GRACE, Reap, collect_capped_drains, drain_capped_text, drain_capped_to_eof,
    external_command, kill_process_tree, reap_killed_child, spawn_capped_drains,
};
// Same crate-boundary shape as `external_command` above: the headless CLI
// verifies downloaded artifacts (connector CLI binaries, staged voice
// models) with the app's own sha256 rather than a drifting copy.
pub use hashing::sha256_file;
// And the npm mirror registry the `connectors ensure-cli tmeet` retry chain
// falls back to (the GUI's own install_tmeet_cli constant).
pub use download::NPM_MIRROR_REGISTRY;
// The headless CLI's archive downloads run on the same slow links the GUI's
// budget was sized for ("slow links need ~150 KB/s to finish"); a drifting
// local 600 s constant timed installs out where the GUI succeeds.
pub use download::ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT;
/// Round-40 review: the CLI's connector download aggregation consumes the
/// app's free-text userinfo redactor instead of a drifting copy.
pub use download::redact_url_credentials_in_text;
// The projects rebind lane folds stored paths through the OS-guaranteed
// identity equivalence before comparing: on Windows, a case/separator
// spelling drift between metadata and binding must not re-admit a healthy
// session for a whole-record rewrite. Round-38: its nesting rejection runs
// the same folded keys through the same component-boundary predicate the
// GUI's command layer uses — a raw `Path::starts_with` copy had drifted
// (Windows case-only spellings slipped past the nested arm).
pub use os::filesystem_path_identity_key;
pub use os::path_identity_is_same_or_nested;
// Same crate-boundary shape as the re-exports above: the CLI's artifacts
// lane answers its credential blacklist through the same platform-aware
// compares as the GUI's `path_policy` (byte-exact on Linux; Unicode
// case-folding-aware on Windows and macOS — on those platforms the default
// volume folds case at the filesystem layer, including the non-ASCII code
// points that fold onto ASCII (U+017F/U+212A by simple case folding, and
// U+0131 via NTFS's `$UpCase` uppercase table), so lexical checks that run
// on the caller's spelling must fold to match what the volume will actually
// resolve). The spelling `canonicalize` returns on a case-insensitive volume
// is platform-defined (macOS realpath preserves the caller's spelling), so no
// check may rely on it: both the lexical and the resolved-path compares go
// through the folded predicates, which are load-bearing — do not simplify
// them back to byte equality instead of a drifting `cfg!(windows)` re-copy.
pub use os::path_component_eq;
// 回流必要支撑（community #876）：CLI 的 artifacts 镜像补齐 `BLOCKED_COMPONENT_PREFIXES`
// 腿时需要与上方 `path_component_eq` 相同的 crate 边界形状——平台感知的前缀比对
// （macOS/Windows 大小写折叠），避免 CLI 侧再养一份漂移的本地复写。
pub use os::path_component_prefix;
pub use os::path_component_suffix;
pub use os::path_starts_with_folded;
// Same crate-boundary shape as the re-exports above: the headless CLI's
// file-persisting lanes (`artifacts write`, `feedback submit`) were the last
// holders of a drifting local stage-then-rename copy; they now consume the
// app's hardened writer (Windows backup/rollback state machine included)
// instead of maintaining their own.
pub use filesystem::{IMAGE_MIME_TABLE, atomic_write, atomic_write_private};
pub(crate) mod startup;
pub(crate) mod strings;
pub mod super_permission;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod ui_cache;
pub(crate) mod window_startup;
