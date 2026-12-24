//! `connectors` family: vendor CLI connector status / lifecycle, mirroring
//! `pinvou3-app/src-tauri/src/app/commands/connectors.rs` and the feature
//! functions it forwards to under `features/connectors/`.
//!
//! Visibility note: the GUI's `features::connectors` submodules are
//! `pub(crate)`, so this module cannot call them directly. Every behavior
//! below mirrors the exact GUI feature function over the public
//! `pinvou3_lib` building blocks the feature itself uses:
//! - the connector switch → the plain-scope `load_disabled_bundles_for` /
//!   `save_disabled_bundles_for_with_toggled_ids` pair the GUI toggle uses
//!   (an enable names its target as the write's toggle intent, committing
//!   the standing connect grant it accepts), and
//!   `deny_first_register_connector` after a connect
//!   (feat/connector-connect-grants-enable: the connect gesture is itself the
//!   consent, so the connector lands ENABLED in every DenyAll scope — CLI and
//!   GUI agree, behind the SAME gates: owner-claim refusal + ledger gate;
//!   round-2 review — calling the bare grant skipped both). The unified scope state
//!   (`disabled_bundles.json`) is the switch on BOTH surfaces: the GUI's
//!   toggle is `set_disabled_connectors` → `apply_disabled_connectors_for`,
//!   and `features/connectors/skill_gate.rs` records that the marker's
//!   write side "was removed together with the retired `set_*_enabled`
//!   commands … so the gate only reads the flag". The CLI therefore never
//!   writes a `<id>_disabled` marker either — a marker no GUI surface can
//!   clear would pin the app into deleting the skill dirs forever. The
//!   marker survives only as a LEGACY READ: `status` reports the connector
//!   off while one exists (the app's gate really does hide the skills
//!   then), names it in the output, and `enable` removes it. That removal
//!   is the CLI's only write to the marker path;
//! - skills-visibility reads → `pinvou3_lib::platform::connector_state`
//!   (the same marker read as `ConnectorGate::is_disabled`);
//! - bundle-store mirror on connect/logout → `pinvou3_lib::features::
//!   marketplace::store::{BundleStore, BundleRecord}` +
//!   `platform::connector_lock` (mirror of `connector_cli::
//!   bundle_store_on_connected` / `bundle_store_on_disconnected`);
//! - vendor CLI probing / spawning → the same `--version` / `auth ...`
//!   commands, output parsers, auth-domain URL extractors and version gates
//!   as feishu.rs / wecom.rs / dingtalk.rs / tmeet.rs;
//! - ima → `pinvou3_lib::platform::credential_store` +
//!   `features::marketplace::skill_marketplace::SkillMarketplaceManager`
//!   (the exact pieces `features/connectors/ima.rs` is built on).
//!
//! Headless deviations (disclosed in command output, not silent):
//! - Only the SHOW direction of the skill gate is app-only: materializing
//!   the skill directories unpacks the desktop app's embedded bundle
//!   (`features::runtime_bundle`, crate-private), so the CLI recomputes
//!   visibility + scope sync and reports `skills_unpack: "app-only"`. The
//!   HIDE direction needs no bundle at all — the app's own
//!   `apply_connector_skills` hide branch (runtime_bundle/platform/
//!   extraction.rs) is a bare `remove_dir_all` of each `*_SKILL_DIRS` entry
//!   plus the connector's NOTICE file under `bundles/<id>/skills/`. The CLI
//!   performs exactly that removal itself (`hide_connector_skills`), because
//!   the GUI logout is two calls — `<id>_logout` then `<id>_apply_skills`,
//!   whose `skills_should_show()` is false right after a logout — and a CLI
//!   `logout` that skipped it would leave a fully connected-looking skill
//!   tree on disk after the credentials are gone. Unlike the app's `let _ =`
//!   the CLI reports removal failures instead of swallowing them.
//! - The execpolicy ruleset hot-refresh after connect / apply runs on the
//!   GUI's live `EnginePool`; the CLI has no engine pool and reports it.
//! - `connect` prints the login / QR URL instead of rendering the QR image
//!   (spec: QR image display is GUI-bound).
//! - `ensure-cli` downloads the lock-table-pinned archive with `reqwest`
//!   and extracts with the system `tar` (the CLI workspace has no tar/zip
//!   crates); tmeet installs through npm like the GUI does. Both lanes
//!   serialize concurrent installs through the shared
//!   `locks/connector-install.lock` (blocking wait, native-lane
//!   discipline).
//! - `status` and `ima status` read the OS keyring for the ima entry on
//!   every run — macOS may prompt, exactly as `plugins readiness`
//!   documents for its own reads; this module touches the same credential
//!   store.

use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wait_timeout::ChildExt;

use crate::models::shared_restore_failure_message;
use crate::support::{file_is_sha256, render, require_yes, resolve_secret, sandbox_home, success};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::marketplace::bundle::CLI_DISCONNECTED_DEGRADED_REASON;
use pinvou3_lib::features::marketplace::skill_marketplace::SkillMarketplaceManager;
use pinvou3_lib::features::marketplace::store::{BundleRecord, BundleSource, BundleStore};
use pinvou3_lib::features::{
    IMA_SKILL_ID, IMA_SKILL_VERSION, LARK_MIN_VERSION as FEISHU_MIN_VERSION, TMEET_MIN_VERSION,
    TMEET_NPM_SPEC, WECOM_MIN_VERSION,
};
use pinvou3_lib::platform::connector_lock::{executable_name, locked_cli_path};
use pinvou3_lib::platform::connector_skills::{
    DINGTALK_SKILL_DIRS, LARK_SKILL_DIRS, TMEET_SKILL_DIRS, WECOM_SKILL_DIRS,
};

use pinvou3_lib::platform::connector_state::skills_visible_for;
use pinvou3_lib::platform::credential_store::{
    CredentialReference, CredentialStore, SystemCredentialStore, redact_secret,
};
use pinvou3_lib::platform::paths::{
    assets_cli_dir, assets_staging_dir, bundles_root, pinvou3_home,
};
use pinvou3_lib::platform::prefs::{CredentialRestore, restore_credential_after_failed_commit};

const USAGE: &str =
    "usage: pinvou connectors <status|ensure-cli|enable|disable|logout|apply-skills|connect|ima>";

// Round-51 review: the per-connector semantic-version floors are imported
// from the app crate's own gates (wecom.rs 1.3.4 skill baseline, tmeet.rs
// 1.0.19 npm spec, feishu.rs 1.0.98 lock baseline) instead of re-declared —
// a GUI-side raise moves the CLI's `upgrade_required` gates with it (the
// same single-sourcing shape as the skill-dir and lock-JSON tables). The
// feishu and wecom floors are the live ones: the same sync raised them with
// the resynced skill packs (lark 1.0.95→1.0.98, wecom 1.2.1→1.3.4), so
// future raises are expected.

/// Archive size cap, mirroring `native_installer::MAX_ARCHIVE_BYTES`.
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

/// Per-stream byte cap for the `run_cli_bounded` output drains: the
/// deadlines bound the process lifetimes, not the bytes — a chatty or
/// hostile vendor CLI (or a descendant that inherited the pipes) must not be
/// able to balloon the CLI's memory. Bytes past the cap are read and
/// discarded, not left in the pipe; see [`drain_vendor_output`].
const MAX_VENDOR_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;

/// Per-stream byte cap for the login-output drainer (`drain_for_url`),
/// matching `run_cli_bounded`'s `MAX_VENDOR_OUTPUT_BYTES`: line processing
/// and the `Log` events (the caller's bounded failure tail and its event
/// queue) keep within the cap, while bytes past it are still read — and
/// discarded — so the vendor can never block on a full pipe.
const LOGIN_DRAIN_CAP_BYTES: u64 = 8 * 1024 * 1024;

/// Default overall connect timeout, mirroring feishu's 5-minute authorize
/// window; `connect --timeout SECS` overrides it.
const CONNECT_DEFAULT_TIMEOUT_SECS: u64 = 300;
/// Upper bound for `connect --timeout`: bounds the deadline arithmetic
/// (`Instant + Duration` would panic on absurd values) at one week — the
/// same ceiling the agent family enforces.
const CONNECT_MAX_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;
/// npm install timeout for tmeet, mirroring `install_tmeet_cli`.
const NPM_INSTALL_TIMEOUT_SECS: u64 = 180;

// ───────────────────────────── connector kinds ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectorKind {
    Feishu,
    Wecom,
    Dingtalk,
    Tmeet,
}

const ALL_CONNECTOR_IDS: &str = "feishu, wecom, dingtalk, tmeet";

impl ConnectorKind {
    fn parse(value: &str) -> Result<Self, CliError> {
        match value {
            "feishu" => Ok(Self::Feishu),
            "wecom" => Ok(Self::Wecom),
            "dingtalk" => Ok(Self::Dingtalk),
            "tmeet" => Ok(Self::Tmeet),
            other => Err(CliError::usage(format!(
                "unknown connector '{other}' (valid: {ALL_CONNECTOR_IDS})"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::Wecom => "wecom",
            Self::Dingtalk => "dingtalk",
            Self::Tmeet => "tmeet",
        }
    }

    fn spec(self) -> &'static VendorSpec {
        const FEISHU: VendorSpec = VendorSpec {
            id: "feishu",
            display_name: "Feishu",
            cli_bin: "lark-cli",
            envs: &[("LARK_CLI_NO_PROXY", "1")],
            // Registrable domains, NOT the GUI's bare labels: the GUI's
            // `extract_url` matches by substring (`url.contains("feishu")`),
            // while `url_host_matches_auth_domain` below matches by host
            // suffix — under bare labels nothing can ever match
            // (open.feishu.cn does not end in "feishu"), and the phase-1
            // registration URL the connect flow depends on was silently
            // dropped.
            auth_domains: &["feishu.cn", "larksuite.com"],
            disabled_filename: "feishu_disabled",
            // Round-49: mirrors the GUI's LARK_MIN_VERSION gate — below-min
            // installs are upgrade_required, unparseable ones report not
            // installed (see `version_gate`).
            min_version: Some(FEISHU_MIN_VERSION),
            login_url_wait_secs: 40,
        };
        const WECOM: VendorSpec = VendorSpec {
            id: "wecom",
            display_name: "WeCom",
            cli_bin: "wecom-cli",
            envs: &[],
            auth_domains: &["work.weixin.qq.com", "weixin.qq.com"],
            disabled_filename: "wecom_disabled",
            min_version: Some(WECOM_MIN_VERSION),
            login_url_wait_secs: 40,
        };
        const DINGTALK: VendorSpec = VendorSpec {
            id: "dingtalk",
            display_name: "DingTalk",
            cli_bin: "dws",
            envs: &[],
            auth_domains: &[
                "dingtalk.com",
                "login.dingtalk.com",
                "oauth.dingtalk.com",
                "open.dingtalk.com",
            ],
            disabled_filename: "dingtalk_disabled",
            min_version: None,
            login_url_wait_secs: 60,
        };
        const TMEET: VendorSpec = VendorSpec {
            id: "tmeet",
            display_name: "Tencent Meeting",
            cli_bin: "tmeet",
            // Mirror of the GUI's `TMEET_CTX` (features/connectors/tmeet.rs),
            // which sets both envs on every tmeet invocation.
            envs: &[("TMEET_AGENT", "Pinvou"), ("TMEET_MODEL", "Pinvou")],
            auth_domains: &["meeting.tencent.com"],
            disabled_filename: "tmeet_disabled",
            min_version: Some(TMEET_MIN_VERSION),
            login_url_wait_secs: 60,
        };
        match self {
            Self::Feishu => &FEISHU,
            Self::Wecom => &WECOM,
            Self::Dingtalk => &DINGTALK,
            Self::Tmeet => &TMEET,
        }
    }

    fn skill_dirs(self) -> &'static [&'static str] {
        // The same tables the runtime bundle gate iterates, imported from the
        // app's single source of truth so the two surfaces cannot drift.
        match self {
            Self::Feishu => &LARK_SKILL_DIRS,
            Self::Wecom => &WECOM_SKILL_DIRS,
            Self::Dingtalk => &DINGTALK_SKILL_DIRS,
            Self::Tmeet => &TMEET_SKILL_DIRS,
        }
    }

    /// Provenance NOTICE file each connector's bundle unpack drops next to
    /// its skill directories — the `notice_file` argument the app passes to
    /// `Pinvou3Bundle::apply_connector_skills` (runtime_bundle/platform/
    /// extraction.rs). The hide direction must remove it alongside the
    /// directories or a logged-out connector keeps a stray attribution file
    /// the app would never leave behind. The names are imported from the
    /// app's single source (`platform::connector_skills`), no longer a
    /// hand-maintained mirror.
    fn skills_notice_file(self) -> &'static str {
        match self {
            Self::Feishu => pinvou3_lib::platform::connector_skills::FEISHU_SKILLS_NOTICE,
            Self::Wecom => pinvou3_lib::platform::connector_skills::WECOM_SKILLS_NOTICE,
            Self::Dingtalk => pinvou3_lib::platform::connector_skills::DINGTALK_SKILLS_NOTICE,
            Self::Tmeet => pinvou3_lib::platform::connector_skills::TMEET_SKILLS_NOTICE,
        }
    }
}

struct VendorSpec {
    id: &'static str,
    display_name: &'static str,
    cli_bin: &'static str,
    envs: &'static [(&'static str, &'static str)],
    auth_domains: &'static [&'static str],
    /// Legacy `<id>_disabled` marker file name (`ConnectorGate::
    /// disabled_filename`). Read-only on both surfaces now; the CLI's only
    /// write is the removal `enable` performs to heal a stale one.
    disabled_filename: &'static str,
    /// `Some(min)` = installs below this version fail the presence gates
    /// (`cli_installed` / the GUI's `*_cli_present` count them as not
    /// installed, so they must be replaced, not used), while `status`
    /// reports them as `installed: true` + `upgrade_required: true` and
    /// still runs the status probe for them (the min-version gates:
    /// wecom/tmeet, and feishu's `LARK_MIN_VERSION` mirror since round-49).
    min_version: Option<(u64, u64, u64)>,
    /// Per-connector wait for the first login URL, mirroring the GUI
    /// (feishu/wecom `rx.recv_timeout(40s)`, dingtalk/tmeet 60s).
    login_url_wait_secs: u64,
}

// ─────────────────────────────── commands ───────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectorsCommand {
    Status {
        connector: Option<ConnectorKind>,
    },
    EnsureCli {
        connector: ConnectorKind,
    },
    Enable {
        connector: ConnectorKind,
    },
    Disable {
        connector: ConnectorKind,
    },
    Logout {
        connector: ConnectorKind,
        yes: bool,
    },
    ApplySkills {
        connector: ConnectorKind,
    },
    Connect {
        connector: ConnectorKind,
        timeout: u64,
    },
    Ima(ImaCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImaCommand {
    Status,
    Connect {
        client_id_env: String,
        api_key_env: Option<String>,
        api_key_stdin: bool,
    },
    Logout {
        yes: bool,
    },
}

/// Flags that carry a value, per subcommand.
const CONNECT_OPTIONS: &[&str] = &["--timeout"];
const IMA_CONNECT_OPTIONS: &[&str] = &["--client-id-env", "--api-key-env"];

/// Boolean (valueless) flags, per subcommand.
const IMA_CONNECT_FLAGS: &[&str] = &["--api-key-stdin"];

pub fn parse(values: &[String]) -> Result<ConnectorsCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    let rest = &values[2..];
    match subcommand.as_str() {
        "status" => {
            let connector = match rest.first() {
                None => None,
                Some(first) => Some(ConnectorKind::parse(first)?),
            };
            if rest.len() > 1 {
                return Err(CliError::usage(
                    "connectors status accepts at most one connector id",
                ));
            }
            Ok(ConnectorsCommand::Status { connector })
        }
        "ensure-cli" | "enable" | "disable" | "apply-skills" => {
            let connector = require_connector(rest, subcommand)?;
            if rest.len() > 1 {
                return Err(CliError::usage(format!(
                    "connectors {subcommand} accepts no options"
                )));
            }
            Ok(match subcommand.as_str() {
                "ensure-cli" => ConnectorsCommand::EnsureCli { connector },
                "enable" => ConnectorsCommand::Enable { connector },
                "disable" => ConnectorsCommand::Disable { connector },
                _ => ConnectorsCommand::ApplySkills { connector },
            })
        }
        // Logout destroys stored credentials (wecom removes the whole
        // credential directory), so it follows the destructive-action
        // convention and requires --yes.
        "logout" => {
            let connector = require_connector(rest, subcommand)?;
            let (_, flags) = parse_flags(&rest[1..], &[], &["--yes"])?;
            Ok(ConnectorsCommand::Logout {
                connector,
                yes: flags.contains(&"--yes"),
            })
        }
        "connect" => {
            let connector = require_connector(rest, "connect")?;
            let (options, _) = parse_flags(&rest[1..], CONNECT_OPTIONS, &[])?;
            let timeout = match crate::support::family_option(&options, "--timeout") {
                None => CONNECT_DEFAULT_TIMEOUT_SECS,
                Some(value) => value
                    .parse::<u64>()
                    .ok()
                    .filter(|secs| *secs > 0 && *secs <= CONNECT_MAX_TIMEOUT_SECS)
                    .ok_or_else(|| {
                        CliError::usage(format!(
                            "connectors connect --timeout must be between 1 and \
                             {CONNECT_MAX_TIMEOUT_SECS} seconds"
                        ))
                    })?,
            };
            Ok(ConnectorsCommand::Connect { connector, timeout })
        }
        "ima" => {
            let action = rest.first().ok_or_else(|| {
                CliError::usage("usage: pinvou connectors ima <status|connect|logout>")
            })?;
            let rest = &rest[1..];
            match action.as_str() {
                "status" => {
                    if !rest.is_empty() {
                        return Err(CliError::usage("connectors ima status accepts no options"));
                    }
                    Ok(ConnectorsCommand::Ima(ImaCommand::Status))
                }
                "connect" => {
                    let (options, flags) =
                        parse_flags(rest, IMA_CONNECT_OPTIONS, IMA_CONNECT_FLAGS)?;
                    let client_id_env = crate::support::family_option(&options, "--client-id-env")
                        .ok_or_else(|| {
                            CliError::usage(
                                "connectors ima connect requires --client-id-env VAR (secrets are never accepted as argv values)",
                            )
                        })?
                        .to_owned();
                    // Round-44 review: NAME shape gates — a pasted literal
                    // secret must be refused at parse time (before it can be
                    // echoed by a later not-set error), the same doctrine the
                    // plugins --secret gate established.
                    crate::support::ensure_env_var_name("--client-id-env", &client_id_env)?;
                    let api_key_env = match crate::support::family_option(&options, "--api-key-env")
                    {
                        Some(value) => {
                            crate::support::ensure_env_var_name("--api-key-env", value)?;
                            Some(value.to_owned())
                        }
                        None => None,
                    };
                    Ok(ConnectorsCommand::Ima(ImaCommand::Connect {
                        client_id_env,
                        api_key_env,
                        api_key_stdin: flags.contains(&"--api-key-stdin"),
                    }))
                }
                "logout" => {
                    let (_, flags) = parse_flags(rest, &[], &["--yes"])?;
                    Ok(ConnectorsCommand::Ima(ImaCommand::Logout {
                        yes: flags.contains(&"--yes"),
                    }))
                }
                other => Err(CliError::usage(format!(
                    "unknown ima action '{other}' (valid: status, connect, logout)"
                ))),
            }
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

fn require_connector(values: &[String], subcommand: &str) -> Result<ConnectorKind, CliError> {
    // A missing first argument and a flag-shaped first argument (`connectors
    // ensure --json`) are the same user mistake, so both share one message.
    let value = values
        .first()
        .filter(|value| !value.starts_with("--"))
        .ok_or_else(|| {
            CliError::usage(format!(
                "connectors {subcommand} requires a connector ({ALL_CONNECTOR_IDS})"
            ))
        })?;
    ConnectorKind::parse(value)
}

/// Shared implementation in `support::parse_family_flags`; `family`
/// only names this family in error messages.
fn parse_flags<'a>(
    values: &'a [String],
    value_flags: &[&str],
    boolean_flags: &[&str],
) -> Result<crate::support::FamilyFlags<'a>, CliError> {
    crate::support::parse_family_flags(values, value_flags, boolean_flags, "connectors")
}

// ─────────────────────── vendor CLI subprocess helpers ───────────────────────

/// Resolves the vendor CLI executable in the GUI's per-platform order
/// (`connector_cli_program` / `windows_npm_shim`): the managed assets install
/// (`locked_cli_path` — what `ensure-cli` installs and what the GUI installs
/// both live there), the legacy managed bin dir, the npm global prefixes
/// `npm install -g` writes into (where a GUI-installed tmeet lands), and only
/// then PATH with the platform binary-name candidates. Skipping the npm
/// prefixes would make CLI-installed and GUI-installed npm CLIs invisible to
/// each other.
fn resolve_vendor_cli(spec: &VendorSpec) -> Option<PathBuf> {
    if let Some(path) = locked_cli_path(spec.cli_bin)
        && path.is_file()
    {
        return Some(path);
    }
    if let Some(bin_dir) = pinvou3_lib::platform::paths::managed_connector_bin_dir() {
        let candidate = if cfg!(windows) {
            bin_dir.join(executable_name(spec.cli_bin))
        } else {
            bin_dir.join(spec.cli_bin)
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for candidate in npm_prefix_candidates(spec.cli_bin) {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    find_first_on_path(spec.cli_bin)
}

/// First existing `PATH` × platform-candidate match for `program` — the
/// final fallback of [`resolve_vendor_cli`] and the whole lookup the npm
/// lane uses (`None` also covers an unset `PATH`). Directories are scanned
/// in PATH order, each against every `crate::support::binary_candidates`
/// spelling, so the first PATH directory holding any candidate wins.
fn find_first_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let candidates = crate::support::binary_candidates(program);
    std::env::split_paths(&path)
        .flat_map(|dir| candidates.iter().map(move |candidate| dir.join(candidate)))
        .find(|candidate| candidate.is_file())
}

/// The platform default global npm prefix npm falls back to when neither
/// `NPM_CONFIG_PREFIX` nor `npm_config_prefix` is set (`%APPDATA%\npm` on
/// Windows, `~/.npm-global` on Unix); `None` when the base env var
/// (`APPDATA`/`HOME`) is unset.
fn default_npm_prefix() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("npm"))
    } else {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".npm-global"))
    }
}

/// The npm global prefixes a GUI/CLI `npm install -g` writes binaries into,
/// in the GUI's order: `$NPM_CONFIG_PREFIX`/`npm_config_prefix` first, then
/// the platform default prefix (`~/.npm-global` on Unix, `%APPDATA%\npm` on
/// Windows), plus the GUI's `~/.local/bin` Unix candidate. Unix layout is
/// `<prefix>/bin/<program>`; Windows npm shims live at the prefix root.
fn npm_prefix_candidates(program: &str) -> Vec<PathBuf> {
    let mut prefixes: Vec<PathBuf> = Vec::new();
    for key in ["NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        if let Some(prefix) = std::env::var_os(key) {
            let prefix = PathBuf::from(&prefix);
            if !prefix.as_os_str().is_empty() && !prefixes.contains(&prefix) {
                prefixes.push(prefix);
            }
        }
    }
    let default_prefix = default_npm_prefix();
    if let Some(prefix) = default_prefix
        && !prefixes.contains(&prefix)
    {
        prefixes.push(prefix);
    }
    let mut candidates = Vec::new();
    for prefix in &prefixes {
        if cfg!(windows) {
            candidates.push(prefix.join(format!("{program}.cmd")));
        } else {
            candidates.push(prefix.join("bin").join(program));
        }
    }
    if !cfg!(windows)
        && let Some(home) = std::env::var_os("HOME")
    {
        candidates.push(PathBuf::from(home).join(".local").join("bin").join(program));
    }
    candidates
}

/// Mirrors the GUI's `apply_user_npm_prefix`: an `npm install -g` without an
/// explicit prefix writes into the global npm prefix (`/usr/local` on stock
/// macOS), which fails without sudo. Default the prefix to the user-writable
/// `~/.npm-global` (Unix) / `%APPDATA%\npm` (Windows, with a local npm cache)
/// and prepend the directory npm actually puts executables in to the child's
/// PATH.
///
/// The two platform arms mirror two different GUI functions, and they differ
/// on purpose:
/// - unix (`platform/os/posix.rs::apply_user_npm_prefix`): when the caller
///   already exported `NPM_CONFIG_PREFIX` / `npm_config_prefix` the GUI does
///   nothing at all — the user picked that prefix, and rewriting PATH around
///   it is not ours to do. The prefix's `bin` (not the prefix itself) is what
///   holds the executables in npm's unix layout, so that is the entry
///   prepended.
/// - windows (`platform/os/windows/windows_path.rs::apply_user_npm_prefix`):
///   npm shims live at the prefix root, so the prefix itself goes on PATH,
///   and the env prefix only suppresses the env WRITE, not the PATH entry.
fn apply_user_npm_prefix(cmd: &mut std::process::Command) {
    let prefix_from_env = ["NPM_CONFIG_PREFIX", "npm_config_prefix"]
        .into_iter()
        .find_map(std::env::var_os)
        .filter(|value| !value.is_empty());
    if !cfg!(windows) && prefix_from_env.is_some() {
        return;
    }
    let prefix = prefix_from_env
        .clone()
        .map(PathBuf::from)
        .or_else(default_npm_prefix);
    let Some(prefix) = prefix else {
        return;
    };
    // The GUI creates the exact directory it then puts on PATH (posix creates
    // `<prefix>/bin`), so a first install does not hand the child a PATH entry
    // that does not exist yet.
    let path_entry = if cfg!(windows) {
        prefix.clone()
    } else {
        prefix.join("bin")
    };
    let _ = std::fs::create_dir_all(&path_entry);
    if prefix_from_env.is_none() {
        cmd.env("NPM_CONFIG_PREFIX", &prefix)
            .env("npm_config_prefix", &prefix);
    }
    if cfg!(windows) {
        // The GUI also keeps npm's cache out of the shared default on
        // Windows (npm otherwise writes to the roaming profile).
        if std::env::var_os("NPM_CONFIG_CACHE").is_none()
            && std::env::var_os("npm_config_cache").is_none()
            && let Some(cache) = std::env::var_os("LOCALAPPDATA")
        {
            let cache = PathBuf::from(cache).join("pinvou3").join("npm-cache");
            let _ = std::fs::create_dir_all(&cache);
            cmd.env("NPM_CONFIG_CACHE", &cache)
                .env("npm_config_cache", &cache);
        }
    }
    let mut paths = vec![path_entry];
    if let Some(current) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&current));
    }
    if let Ok(joined) = std::env::join_paths(&paths) {
        cmd.env("PATH", joined);
    }
}

/// Upper bound for one status/version probe. The GUI does bound its probes
/// too — `run_probe` wraps every one in
/// `output_with_timeout_and_kill_tree(cmd, 30s)` (features/connectors/
/// connector_cli.rs), the same class of protection against a hung npm-shim
/// CLI. The CLI deliberately allows twice that here (no UI to keep alive,
/// and the same history of shim hang-ups to survive); what stays
/// non-negotiable on both surfaces is that a hung vendor CLI must not hang
/// the command forever.
const PROBE_TIMEOUT_SECS: u64 = 60;

/// Best-effort argv redaction for timeout errors: exact-value strip of the
/// values of pairing flags the vendor CLIs pass (`--device-code`), before
/// the heuristic `redact_secret` pass — a short device code survives the
/// heuristic otherwise (the same exact-value-first pattern the ima errors
/// use).
fn redact_argv_pairing(args: &[&str]) -> String {
    let mut joined = args.join(" ");
    let mut index = 0;
    while index + 1 < args.len() {
        if args[index] == "--device-code" && !args[index + 1].is_empty() {
            joined = joined.replace(args[index + 1], "[REDACTED]");
        }
        index += 1;
    }
    redact_secret(&joined)
}

/// The vendor child spawn preamble [`run_cli_bounded`] and
/// [`spawn_and_capture_url`] shared verbatim: resolve the vendor CLI, build
/// the command, apply the spec's envs, an optional working directory, the
/// piped-stdio posture and the process group. Stops deliberately before
/// `spawn_supervised` — the two callers bracket the child differently
/// ([`GroupGuard`](crate::support::supervise::GroupGuard) vs
/// [`LoginChildGuard`]) — so the guard registration stays at the call
/// sites. The pinned not-found message lives here, once.
fn spawn_vendor_command(
    spec: &VendorSpec,
    args: &[&str],
    work_dir: Option<&Path>,
) -> Result<Command, CliError> {
    let Some(executable) = resolve_vendor_cli(spec) else {
        return Err(CliError::failed(format!(
            "{} was not found (managed install or PATH); install it first: pinvou connectors \
             ensure-cli {}",
            spec.cli_bin, spec.id
        )));
    };
    // `build_command` already carries `args`; `Command::args` appends, so a
    // second call here would double the argv and break every vendor parser.
    let mut cmd = crate::support::build_command(&executable, args);
    for (key, value) in spec.envs {
        cmd.env(key, value);
    }
    if let Some(dir) = work_dir {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::support::set_process_group(&mut cmd);
    Ok(cmd)
}

/// Runs `<cli> <args>` capturing `(success, stdout, stderr)` — mirror of
/// `connector_cli::run` (adds the connector envs from the spec), with a hard
/// kill at `deadline`: the GUI cancels through its host, so the CLI must
/// enforce the `--timeout` budget itself on every blocking phase.
fn run_cli_bounded(
    spec: &VendorSpec,
    args: &[&str],
    deadline: Instant,
) -> Result<(bool, String, String), CliError> {
    let mut cmd = spawn_vendor_command(spec, args, None)?;
    // `spawn_supervised` is spawn + registration with the interrupt signals
    // blocked across the two: a SIGINT landing between a bare pair would
    // forward to nothing and re-raise with this child absent from the
    // registry — the orphan the bracket exists to prevent. The same kill
    // guard `code login` uses: this lane's children (login/connect/probe)
    // run for minutes-to-hours, and the registration is what a terminal
    // SIGINT uses to take them down with the CLI. Paired with a forget on
    // every exit below, so the pgid is never left registered for the OS to
    // recycle onto an unrelated process.
    let mut child = crate::support::supervise::spawn_supervised(&mut cmd).map_err(|error| {
        CliError::failed(format!(
            "{} could not be executed: {error} (install it first: pinvou connectors ensure-cli {})",
            spec.cli_bin, spec.id
        ))
    })?;
    // RAII bracket per the supervise module's own rule ("prefer the RAII
    // GroupGuard over a manual pair"): the manual pairs answered the ordinary
    // exits only — a panic between spawn and the paired forget (thread
    // spawn/allocation below) used to leave the group registered for a later
    // interrupt to SIGTERM at a recycled pgid (round-39 review).
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    // Lossy like the GUI's `String::from_utf8_lossy`: vendor CLIs (wecom /
    // dingtalk / tmeet on Windows especially) can emit non-UTF-8 output, and
    // a strict `read_to_string` errors on the first bad byte and discards
    // the ENTIRE stream — status reads then lie "not connected" and logout
    // claims success without running. Read bytes and decode lossily. The
    // results come back through channels so the drain can be bounded (see
    // below) instead of joined unconditionally.
    let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    // Size-bound KEEP, unbounded READ: the bytes past the cap are read and
    // discarded rather than left in the pipe. A `take(cap)` that simply stops
    // reading returns EOF to the drainer while the child keeps writing, so
    // the pipe fills (64 KiB), the child blocks in write(2), the deadline
    // below expires, and a healthy child is misreported as "timed out" and
    // group-SIGKILLed. Same read-and-discard-to-EOF discipline as the shared
    // `support::drain_capped_to_eof` (voice.rs's engine capture and code.rs's
    // git output). Normal output is far below the cap, so behavior for it
    // is unchanged.
    std::thread::spawn(move || {
        let _ = stdout_tx.send(drain_vendor_output(stdout_pipe));
    });
    std::thread::spawn(move || {
        let _ = stderr_tx.send(drain_vendor_output(stderr_pipe));
    });
    let remaining = deadline.saturating_duration_since(Instant::now());
    let status = match child.wait_timeout(remaining) {
        Ok(Some(status)) => status,
        Ok(None) => {
            // The CLI was spawned as a process-group leader, so the group kill
            // takes its npm/shell/node descendants with it instead of
            // orphaning them.
            crate::support::kill_process_tree(&mut child);
            group.release();
            return Err(CliError::failed(format!(
                "{} {} timed out",
                spec.cli_bin,
                // args can carry pairing/device material; the shared
                // redactor only catches secret-shaped tokens, so pairing
                // flag values are stripped by exact value first. One known
                // exception passes a code in argv on purpose: the feishu
                // poll's `--device-code <CODE>` (GUI parity, feishu.rs) —
                // short-lived single-use material inherited from the GUI
                // flow, redacted best-effort here.
                redact_argv_pairing(args)
            )));
        }
        Err(error) => {
            // An OS-level wait error leaves the child's fate unknown — it may
            // still be running — so it goes down with the group before the
            // registration is released (same convention as `run_npm_install`
            // below). The child was never reaped by us, so the kill cannot
            // race a recycled pid.
            crate::support::kill_process_tree(&mut child);
            group.release();
            return Err(CliError::failed(format!(
                "waiting for {} failed: {error}",
                spec.cli_bin
            )));
        }
    };
    // The child is reaped by the wait above, so an interrupt from here on
    // must not signal a group the OS may have already recycled: release the
    // registration BEFORE the drain grace, which can hold for up to 2×5s.
    group.release();
    // A descendant that inherited the write end can keep EOF away forever —
    // the deadline above only bounds the direct child. Bound the drain like
    // `code`/`voice`: give the pipes a short grace to deliver EOF, then
    // proceed with the bytes that arrived. A straggler is deliberately left
    // alone — the child is already reaped here, so killing its process group
    // would race a reused pid (the timeout branch above is the only place a
    // group kill is safe).
    const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
    let drain = |rx: std::sync::mpsc::Receiver<String>| -> String {
        rx.recv_timeout(DRAIN_GRACE).unwrap_or_default()
    };
    let stdout = drain(stdout_rx);
    let stderr = drain(stderr_rx);
    Ok((status.success(), stdout, stderr))
}

/// Drains one `run_cli_bounded` output pipe: KEEP at most
/// [`MAX_VENDOR_OUTPUT_BYTES`] and decode lossily (the non-UTF-8 hazards the
/// caller documents), but keep reading — and DISCARDING — until true EOF, so
/// a child that outproduces the cap can still finish instead of blocking on
/// a full pipe. Same contract as the shared
/// [`drain_capped_to_eof`](crate::support::drain_capped_to_eof) (which
/// voice.rs and code.rs call), which this lane calls instead of keeping its
/// own exact-cap copy: the helper keeps a `cap + 1` window, so passing
/// `MAX_VENDOR_OUTPUT_BYTES - 1` keeps exactly the first 8 MiB bytes — the
/// old hand-rolled keep — while everything past it is read and discarded.
/// The helper's `total` is unused here, and a missing pipe still drains to
/// an empty string.
fn drain_vendor_output<R: std::io::Read>(pipe: Option<R>) -> String {
    let (kept, _) = crate::support::drain_capped_to_eof(pipe, MAX_VENDOR_OUTPUT_BYTES - 1);
    String::from_utf8_lossy(&kept).into_owned()
}

/// First embedded JSON object in mixed CLI output — mirror of
/// `connector_cli::parse_json` (spinners / hint lines around `--json`).
fn parse_json(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end < start {
        return None;
    }
    serde_json::from_str(&text[start..=end]).ok()
}

/// Three-segment semantic version from the first numeric run — mirror of
/// `connector_cli::parse_semver3` (missing segments pad with 0).
fn parse_semver3(text: &str) -> Option<(u64, u64, u64)> {
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u64>().ok());
    let major = nums.next()?;
    Some((major, nums.next().unwrap_or(0), nums.next().unwrap_or(0)))
}

/// Per-connector `--version` parsing, mirroring each feature file:
/// - wecom: parse the token following the one containing `wecom-cli`
///   (`parse_wecom_version` contract: skip build-timestamp noise);
/// - tmeet: skip to the `version` marker and strip a `v` prefix
///   (`parse_tmeet_version`);
/// - feishu / dingtalk: whole-output three-segment parse. dingtalk is
///   version-ungated, so its parse stays display-only; feishu's result now
///   feeds the [`FEISHU_MIN_VERSION`] install gate like wecom/tmeet's
///   (round-49).
fn cli_semver(spec: &VendorSpec, stdout: &str, stderr: &str) -> Option<(u64, u64, u64)> {
    // Try stdout first, then stderr (noisy stdout must not hide a stderr
    // version — the GUI parses both streams in order).
    semver_from_stream(spec, stdout).or_else(|| semver_from_stream(spec, stderr))
}

fn semver_from_stream(spec: &VendorSpec, source: &str) -> Option<(u64, u64, u64)> {
    match spec.id {
        "wecom" => {
            let tokens: Vec<&str> = source.split_whitespace().collect();
            let index = tokens
                .iter()
                .position(|token| token.contains("wecom-cli"))?;
            parse_semver3(tokens.get(index + 1).copied().unwrap_or(""))
        }
        "tmeet" => {
            let lower = source.to_ascii_lowercase();
            let marker = lower
                .find("version")
                .map(|index| index + "version".len())
                .unwrap_or(0);
            let tail = &source[marker..];
            let start = tail
                .char_indices()
                .find(|(_, c)| c.is_ascii_digit() || *c == 'v')?
                .0;
            parse_semver3(tail[start..].trim_start_matches(['v', 'V']))
        }
        _ => parse_semver3(source),
    }
}

/// Installation gate per connector, mirroring `*_cli_present` plus the
/// minimum-version replacement gate (status / ensure-cli / the connect-time
/// presence checks; `logout` judges through `logout_probe` instead, whose
/// not-installed claim must survive the stricter verdict):
/// - dingtalk counts any working `--version` (an unparseable version line
///   must not turn an installed CLI into a reinstall loop);
/// - feishu/wecom/tmeet also require the minimum version (older or
///   unparseable installs must be replaced, not used) — feishu joined the
///   pair in round-49, mirroring the GUI's `LARK_MIN_VERSION` per feishu.rs.
///
/// Presence is judged by the `--version` exit status only (the GUI's
/// `*_cli_present`); a version line without a parseable number means
/// "installed, version unknown" for the connectors that do not gate on one.
enum VersionGate {
    Missing,
    Upgrade { raw: String },
    Usable { raw: String },
}

fn version_gate(spec: &VendorSpec) -> VersionGate {
    let Some((ok, stdout, stderr)) = run_cli_bounded(
        spec,
        &["--version"],
        Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECS),
    )
    .ok() else {
        return VersionGate::Missing;
    };
    if !ok {
        return VersionGate::Missing;
    }
    let semver = cli_semver(spec, &stdout, &stderr);
    let raw = if stdout.trim().is_empty() {
        stderr
    } else {
        stdout
    };
    let raw = raw
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_owned();
    match (spec.min_version, semver) {
        (Some(min), Some(found)) if found < min => VersionGate::Upgrade { raw },
        (Some(_), None) => VersionGate::Missing,
        _ => VersionGate::Usable { raw },
    }
}

fn cli_installed(spec: &VendorSpec) -> bool {
    matches!(version_gate(spec), VersionGate::Usable { .. })
}

/// Logout gate for the dingtalk/tmeet arm, mirror of the GUI's
/// `logout_probe_verdict` (`connector_cli.rs`): only a CLI that cannot be
/// resolved at all may claim "not installed" and skip the real logout; a CLI
/// that exists but answers `--version` with a failure or an unparseable
/// version (tmeet, whose install gate is version-based) leaves the token
/// state UNCONFIRMED. Skipping `auth logout` in that state would report a
/// clean logout while the vendor token stays on disk — the exact hazard the
/// GUI folded into its verdict function.
enum LogoutGate {
    NotInstalled,
    Unconfirmed(String),
    Installed,
}

fn logout_probe(spec: &VendorSpec, deadline: Instant) -> LogoutGate {
    // The three Unconfirmed verdicts share one shell — only the "why" cell
    // differs — so the wording cannot drift between the arms.
    let unconfirmed = |reason: String| {
        LogoutGate::Unconfirmed(format!(
            "{} CLI is installed but {reason}; the login state is unconfirmed, so the stored \
             connection was not changed",
            spec.display_name
        ))
    };
    if resolve_vendor_cli(spec).is_none() {
        return LogoutGate::NotInstalled;
    }
    let (ok, stdout, stderr) = match run_cli_bounded(spec, &["--version"], deadline) {
        Ok(result) => result,
        Err(error) => {
            return unconfirmed(format!("the version probe failed ({error})"));
        }
    };
    if !ok {
        return unconfirmed("`--version` failed".to_owned());
    }
    // tmeet additionally requires a parseable version (its GUI probe folds
    // an unparseable version into the same Unconfirmed verdict); dingtalk is
    // version-ungated presence.
    if spec.id == "tmeet" && cli_semver(spec, &stdout, &stderr).is_none() {
        return unconfirmed("its version could not be parsed".to_owned());
    }
    LogoutGate::Installed
}

/// The status probe under a caller's deadline: the connect poll loops reuse
/// it so their final tick cannot add a fresh `PROBE_TIMEOUT_SECS` on top of
/// the connect budget a wrapper scripted (`connect --timeout 30` used to be
/// able to observe ~90 s).
fn run_status_probe_bounded(
    kind: ConnectorKind,
    deadline: Instant,
) -> Result<(bool, String, String), CliError> {
    let spec = kind.spec();
    match kind {
        ConnectorKind::Feishu => run_cli_bounded(spec, &["auth", "status", "--json"], deadline),
        ConnectorKind::Wecom => run_cli_bounded(spec, &["auth", "show", "--status"], deadline),
        ConnectorKind::Dingtalk => {
            run_cli_bounded(spec, &["auth", "status", "--format", "json"], deadline)
        }
        ConnectorKind::Tmeet => run_cli_bounded(spec, &["auth", "status"], deadline),
    }
}

/// [`cli_connected`] under the caller's budget: the probe still gets its own
/// full window when the budget allows, but never runs past `deadline`.
fn cli_connected_bounded(kind: ConnectorKind, deadline: Instant) -> bool {
    run_status_probe_bounded(kind, deadline)
        .map(|(ok, stdout, stderr)| connected_from_probe(kind, ok, &stdout, &stderr))
        .unwrap_or(false)
}

/// Per-connector connected predicate over the status subcommand output,
/// mirroring the feature files:
/// - feishu: JSON `identities/user/status == "ready"`;
/// - wecom: exit ok and the whole line `authorized` (case-insensitive);
/// - dingtalk: JSON `authenticated: true`;
/// - tmeet: output contains `Logged in`.
fn cli_connected(kind: ConnectorKind) -> Result<bool, CliError> {
    let (ok, stdout, stderr) = run_status_probe_bounded(
        kind,
        Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECS),
    )?;
    Ok(connected_from_probe(kind, ok, &stdout, &stderr))
}

/// The per-connector `connected` verdict over one status-probe capture —
/// the single authority both `status` entries and the connect/login gates
/// read, so the four vendor branches cannot drift apart.
fn connected_from_probe(kind: ConnectorKind, ok: bool, stdout: &str, stderr: &str) -> bool {
    match kind {
        ConnectorKind::Feishu => parse_json(stdout)
            .or_else(|| parse_json(stderr))
            .and_then(|value| {
                value
                    .pointer("/identities/user/status")
                    .and_then(Value::as_str)
                    .map(|status| status == "ready")
            })
            .unwrap_or(false),
        ConnectorKind::Wecom => ok && (authorized_line(stdout) || authorized_line(stderr)),
        ConnectorKind::Dingtalk => authenticated_json(stdout) || authenticated_json(stderr),
        ConnectorKind::Tmeet => stdout.contains("Logged in") || stderr.contains("Logged in"),
    }
}

/// Mirror of wecom `status_is_authorized`: the whole trimmed line must be
/// `authorized` (case-insensitive); `unauthorized` shares the prefix and
/// must not match.
fn authorized_line(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("authorized")
}

/// Mirror of dingtalk `auth_is_authenticated_str`: only the official JSON
/// `authenticated: true` counts.
fn authenticated_json(text: &str) -> bool {
    parse_json(text)
        .and_then(|value| value.get("authenticated").and_then(Value::as_bool))
        .unwrap_or(false)
}

// ────────────────────────── marker / skills state ──────────────────────────

/// Legacy disabled-marker read via the app's own platform helper (marker
/// file `<id>_disabled` under `PINVOU3_HOME`), same as
/// `ConnectorGate::is_disabled` / `platform::connector_state`.
///
/// "Legacy" because nothing writes this file any more: `skill_gate.rs`
/// records that the write side was retired together with the
/// `set_*_enabled` commands, and there is no GUI surface that can create OR
/// clear it. A marker left behind by an older build still makes the app's
/// gate hide the connector's skills forever, so the CLI must keep READING
/// it (`status` would otherwise claim a connector is on while the app keeps
/// deleting its skill dirs) and offers `enable` as the one way to clear it.
fn legacy_disabled_marker(kind: ConnectorKind) -> bool {
    !skills_visible_for(kind.as_str())
}

/// The connector switch as the GUI persists it: the unified scope state
/// (`disabled_bundles.json`, plain scope) the GUI's `set_disabled_connectors`
/// → `apply_disabled_connectors_for` writes and `set_enabled` below writes the
/// same way.
///
/// Read through the app's own `load_disabled_bundles` (plain scope) rather
/// than off the raw file: it applies the same read-time package-id
/// normalization the GUI sees, and it is deliberately the PLAIN scope only —
/// the plain scope is what the connector switch reads and writes on BOTH
/// surfaces (`set_disabled_connectors`), while per-scope code rows belong to
/// the composer's per-scope verdicts: the connect flow records an ENABLE
/// grant (`grant_connect_enable`) rather than any scope row, so an any-scope
/// read would report a perfectly enabled, just-connected connector as
/// switched off whenever a stale code-scope verdict row exists.
fn scope_state_disabled(kind: ConnectorKind) -> bool {
    let package_id =
        pinvou3_lib::features::marketplace::scope::resolve_pack_owner_id(kind.as_str());
    pinvou3_lib::features::marketplace::load_disabled_bundles_for(
        pinvou3_lib::features::marketplace::ConnectorScope::Plain,
    )
    .iter()
    .any(|id| id == &package_id || id == kind.as_str())
}

/// The on-disk skill gate, mirroring `features/connectors/skill_gate.rs::
/// ConnectorGate::skills_should_show` exactly: `!legacy_marker && ready_probe`
/// — the LEGACY `<id>_disabled` marker plus the connection state. The
/// plain-scope switch state is NOT part of the gate: the GUI's toggle
/// (`set_disabled_connectors`) governs the composite materialization and tool
/// gating and never deletes `bundles/<id>/skills`, so the CLI's hide
/// direction must not fire on the switch alone either — only the marker or
/// the absence of a connection does. A probe error counts as not-connected,
/// exactly like the GUI's `ready_probe` folds `run_probe` errors to false
/// (feishu.rs `is_user_ready`, wecom.rs `is_ready`, …). Round-41 review: the
/// probe is always threaded in by the callers (`gui_skill_gate_shows_with`)
/// — the zero-argument form that spawned its own probe was dead and its
/// double-probe cost was the reason the `_with` form exists.
fn gui_skill_gate_shows_with(kind: ConnectorKind, connected: bool) -> bool {
    !legacy_disabled_marker(kind) && connected
}

/// Removes a legacy `<id>_disabled` marker if one is present. This is the
/// CLI's ONLY write to that path and it only ever removes: `enable` heals a
/// marker an older CLI build (or a hand-edited home) left behind, which no
/// GUI action can do. Idempotent; a failed removal propagates, because
/// silently keeping the marker would leave `enable` reporting a switch the
/// app will not honor.
fn clear_legacy_disabled_marker(spec: &VendorSpec) -> Result<(), CliError> {
    let path = pinvou3_home().join(spec.disabled_filename);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        // Round-45: code-prefixed per the family error-code convention
        // (stable `connectors_*` codes; scripts could previously only tell
        // the exit class apart). The verb context stays in the human text.
        Err(error) => Err(CliError::failed(format!(
            "connectors_legacy_marker_clear_failed: {}: cannot clear the legacy disabled \
             marker {}: {error}",
            spec.id,
            path.display()
        ))),
    }
}

/// Skills-applied state, mirroring `cached_*_skills_visible`: the connector
/// is not switched off AND every bundle skill directory carries its SKILL.md
/// under `~/.pinvou3/bundles/<id>/skills/`. `disabled` is threaded in by the
/// caller because resolving the scope state touches the filesystem and the
/// status path already knows the answer.
fn skills_applied(kind: ConnectorKind, disabled: bool) -> bool {
    if disabled {
        return false;
    }
    let target = connector_skills_dir(kind);
    kind.skill_dirs()
        .iter()
        .all(|dir| target.join(dir).join("SKILL.md").is_file())
}

/// `~/.pinvou3/bundles/<id>/skills` — the app's
/// `Pinvou3Bundle::connector_package_skills_dir`, the single root both the
/// show (app-only) and hide (CLI-capable) directions operate on.
fn connector_skills_dir(kind: ConnectorKind) -> PathBuf {
    bundles_root().join(kind.as_str()).join("skills")
}

/// The HIDE direction of the app's `apply_connector_skills`, performed
/// headlessly: remove every `*_SKILL_DIRS` entry and the connector's NOTICE
/// file under `bundles/<id>/skills/`. Idempotent (removing what is not there
/// is not an error), exactly like the app's branch.
///
/// Deviation from the app, on purpose and for the same reason as the wecom
/// credential-directory removal in `logout`: the app writes `let _ =` on
/// every removal, but the CLI's caller reports a logout as complete, and a
/// skill tree that survived the logout is precisely the state the user must
/// be told about. Every failure is collected (one unremovable directory must
/// not hide the next) and reported together.
fn hide_connector_skills(kind: ConnectorKind) -> Result<(), CliError> {
    let target = connector_skills_dir(kind);
    let mut failures: Vec<String> = Vec::new();
    for dir in kind.skill_dirs() {
        let path = target.join(dir);
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    let notice = target.join(kind.skills_notice_file());
    match std::fs::remove_file(&notice) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => failures.push(format!("{}: {error}", notice.display())),
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(CliError::failed(format!(
            "connectors {}: the companion skill files could not be removed ({}); the skills \
             stay visible to the engine until they are gone",
            kind.as_str(),
            failures.join("; ")
        )))
    }
}

/// Mirror of `connector_cli::bundle_store_on_disconnected`: logout marks the
/// marketplace record degraded (record stays installed; reconnect repairs).
/// The reason text is the marketplace module's published
/// `CLI_DISCONNECTED_DEGRADED_REASON` — the single source both write sides
/// (desktop `bundle_store_on_disconnected`, this mirror) import, so
/// GUI-rendered store data stays identical regardless of which surface
/// wrote it.
fn bundle_store_on_disconnected(id: &str) {
    // Mirror-write failures never fail the main operation (GUI parity), but
    // they are disclosed: the module's own rule is "headless deviations are
    // disclosed in command output, not silent", and a silent mirror failure
    // leaves a store record that still reads connected.
    if let Err(error) = BundleStore::new().mark_degraded(id, CLI_DISCONNECTED_DEGRADED_REASON) {
        note!(
            "pinvou: warning: connectors logout: the marketplace record could not be marked degraded: {error}"
        );
    }
}

/// Mirror of `connector_cli::bundle_store_on_connected`: register the CLI
/// package and clear `degraded` (reconnect repairs the record). Mirror-write
/// failures never fail the main operation (the GUI only logs them).
fn bundle_store_on_connected(id: &str) {
    // `installed_now` with `source=Builtin` and deliberately NO asset pins:
    // the desktop connect path records a pin only after hashing the on-disk
    // binary against the lock table (marketplace `verified_cli_asset`,
    // crate-private to the app lib), and re-implementing that hash-and-compare
    // here would duplicate it for no integrity gain — this lane's content
    // guarantee is the download's own SHA-256 verification, same as the GUI.
    // `upsert_preserving` keeps an existing record's `assets` verbatim when
    // this writer carries none, so a GUI-recorded pin survives headless
    // connects; consumers must tolerate records with an empty `assets` list.
    let record = BundleRecord::installed_now(id, BundleSource::Builtin);
    // Same disclose-don't-swallow rule as the disconnected mirror above.
    if let Err(error) = BundleStore::new().upsert_preserving(record) {
        note!(
            "pinvou: warning: connectors connect: the marketplace record could not be updated: {error}"
        );
    }
}

// ─────────────────────────────── execute ───────────────────────────────

pub fn execute(command: ConnectorsCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    // Connector state (bundle mirror, disabled markers, install locks/logs)
    // lives under the product data root; a relative PINVOU3_HOME would
    // silently resolve against the cwd.
    sandbox_home()?;
    match command {
        ConnectorsCommand::Status { connector } => status(connector, output),
        ConnectorsCommand::EnsureCli { connector } => ensure_cli(connector, output),
        ConnectorsCommand::Enable { connector } => set_enabled(connector, true, output),
        ConnectorsCommand::Disable { connector } => set_enabled(connector, false, output),
        ConnectorsCommand::Logout { connector, yes } => logout(connector, yes, output),
        ConnectorsCommand::ApplySkills { connector } => apply_skills(connector, output),
        ConnectorsCommand::Connect { connector, timeout } => connect(connector, timeout, output),
        ConnectorsCommand::Ima(action) => execute_ima(action, output),
    }
}

fn status(connector: Option<ConnectorKind>, output: OutputMode) -> Result<CliOutcome, CliError> {
    let kinds = match connector {
        Some(kind) => vec![kind],
        None => vec![
            ConnectorKind::Feishu,
            ConnectorKind::Wecom,
            ConnectorKind::Dingtalk,
            ConnectorKind::Tmeet,
        ],
    };
    // Each entry costs two vendor spawns (`--version` + the status probe),
    // each with its own `PROBE_TIMEOUT_SECS` ceiling. Run sequentially, one
    // hung npm shim stalls the whole overview for minutes while the other
    // three connectors sit idle; the GUI avoids that by giving every
    // connector its own `spawn_blocking`. Scoped threads give the same
    // overlap without a new dependency and without moving `kind` into a
    // 'static closure. Results are joined in the input order, so the output
    // stays byte-for-byte deterministic regardless of which probe finishes
    // first, and each entry keeps its own degrade-to-`note` behavior below.
    let mut entries: Vec<Value> = std::thread::scope(|scope| {
        let handles: Vec<_> = kinds
            .iter()
            .map(|kind| {
                let kind = *kind;
                scope.spawn(move || vendor_status_entry(kind))
            })
            .collect();
        kinds
            .iter()
            .zip(handles)
            .map(|(kind, handle)| {
                // One broken vendor CLI (a corrupt shim, a probe timeout)
                // must not fail the whole overview and discard the other
                // entries: degrade it to a note like the ima entry below. A
                // panicking probe thread degrades the same way instead of
                // resuming the unwind through the whole command.
                let note = match handle.join() {
                    Ok(Ok(entry)) => return entry,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "the status probe panicked".to_owned(),
                };
                // A panicked probe knows NOTHING about this connector — not
                // even whether it is installed — so the degrade must not
                // fabricate `installed/connected: false`: that is exactly
                // the "hide a wedged shim behind an install recommendation"
                // outcome the Missing arm and `degrade_probe_failure`
                // refuse. The fields stay absent for a JSON consumer (an
                // absent field is unknown, not false) and the note carries
                // the reason; the human row's bool cells render absent as
                // "no" (the renderer has no unknown state), which the note
                // printed alongside disambiguates.
                json!({
                    "id": kind.spec().id,
                    "ok": false,
                    "note": note,
                    "degraded": "panic",
                })
            })
            .collect::<Vec<_>>()
    });
    // ima is part of the default overview only; a filtered `status <id>`
    // must not report unrelated connectors. A credential-store failure must
    // degrade the ima entry, not fail the whole overview — the four vendor
    // entries were computed fine and the GUI surfaces per-connector too.
    if connector.is_none() {
        match ima_status_entry() {
            Ok(entry) => entries.push(entry),
            Err(error) => entries.push(json!({
                "id": "ima",
                "ok": false,
                // Unknown is not false: a credential-store failure says
                // nothing about connectivity, stored credentials, or skill
                // installation — fabricating `false` here is the exact
                // "unknown rendered as a clean-looking row" outcome the
                // vendor panic arm refuses. The fields stay null for a JSON
                // consumer (null is not false); the human row renders them
                // "no" with this note alongside, and the dedicated
                // `connectors ima status` still fails loudly with the real
                // error.
                "connected": Value::Null,
                "credentials_present": Value::Null,
                "skill_installed": Value::Null,
                "note": error.to_string(),
                "degraded": "credential_store",
            })),
        }
    }

    let human = crate::support::join_rows(&entries, human_status_row);
    Ok(success(render(
        output,
        human,
        &json!({ "connectors": entries }),
    )))
}

/// One human status row: the ima shape (`connected` / `credentials` /
/// `skill_installed`) when the entry carries credential fields, the vendor
/// shape otherwise, plus the shared note cell.
fn human_status_row(entry: &Value) -> String {
    let mut line = format!("{}\t", entry["id"].as_str().unwrap_or("-"));
    if entry.get("credentials_present").is_some() {
        line.push_str(&ima_status_cells(entry));
    } else {
        let installed = if bool_field(entry, "installed") {
            match entry.get("version").and_then(Value::as_str) {
                // The version string comes straight from the vendor
                // CLI's `--version` output; a control character in it
                // would break the tab-separated column structure of
                // this row (same reason the sessions/projects
                // families collapse their vendor- and user-supplied
                // cells). JSON keeps the raw string.
                Some(version) => format!(
                    "yes({})",
                    crate::support::collapse_control_characters(version)
                ),
                None => "yes".to_owned(),
            }
        } else {
            "no".to_owned()
        };
        line.push_str(&format!(
            "installed={}\tconnected={}\tenabled={}\tskills={}",
            installed,
            yes_no(bool_field(entry, "connected")),
            yes_no(bool_field(entry, "enabled")),
            yes_no(bool_field(entry, "skills_applied")),
        ));
        if bool_field(entry, "upgrade_required") {
            line.push_str("\tupgrade_required=yes");
        }
        // A legacy marker is the one "disabled" reason no GUI surface
        // can explain or undo, so it is named separately from the
        // plain `enabled=no` and carries its own remedy.
        if bool_field(entry, "legacy_disabled_marker") {
            let id = entry["id"].as_str().unwrap_or("-");
            line.push_str(&format!(
                "\tlegacy_disabled_marker=yes (run `pinvou connectors enable {id}` to clear it)"
            ));
        }
    }
    if let Some(note) = entry.get("note").and_then(Value::as_str) {
        // Same collapse discipline as the sibling version cell:
        // the note embeds error-chain text (round-44 review).
        line.push_str(&format!(
            "\t({})",
            crate::support::collapse_control_characters(note)
        ));
    }
    line
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// `Value` boolean read defaulting to false (JSON round-trips of DTO fields).
fn bool_field(entry: &Value, key: &str) -> bool {
    entry.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// The three ima human cells (`connected` / `credentials` /
/// `skill_installed` as yes/no), shared by the overview row and the
/// dedicated `connectors ima status` output so the two renderings of the
/// same entry cannot drift.
fn ima_status_cells(entry: &Value) -> String {
    format!(
        "connected={}\tcredentials={}\tskill_installed={}",
        yes_no(bool_field(entry, "connected")),
        yes_no(bool_field(entry, "credentials_present")),
        yes_no(bool_field(entry, "skill_installed")),
    )
}

/// One status object per connector, mirroring the GUI feature DTO fields
/// (`feishu_status` / `wecom_status` / `dingtalk_status` / `tmeet_status`)
/// plus the switch and skills-applied state the composer reads via the
/// unified scope state and the bundle skill directories.
///
/// `enabled` is the truthful answer, not just the marker read: a connector
/// the user switched off in the GUI lives in `disabled_bundles.json` and
/// never had a marker written for it, while a legacy marker left by an older
/// build hides the skills just as effectively. Both are reported, and the
/// marker additionally surfaces under its own key so the user can tell the
/// two apart (only `pinvou connectors enable <id>` clears the marker).
fn vendor_status_entry(kind: ConnectorKind) -> Result<Value, CliError> {
    let spec = kind.spec();
    let legacy_marker = legacy_disabled_marker(kind);
    let disabled = scope_state_disabled(kind) || legacy_marker;
    let mut entry = json!({
        "id": spec.id,
        "enabled": !disabled,
        "legacy_disabled_marker": legacy_marker,
        "skills_applied": skills_applied(kind, disabled),
    });
    let gate = version_gate(spec);
    let upgrade_required = matches!(gate, VersionGate::Upgrade { .. });
    match gate {
        VersionGate::Missing => {
            entry["ok"] = json!(false);
            entry["connected"] = json!(false);
            entry["installed"] = json!(false);
            // Distinguish the two ways a probe can report Missing: no
            // binary anywhere (a genuine not-installed), or a resolvable
            // binary whose `--version` spawn failed or timed out. Silently
            // rendering the second as `installed: false` disagrees with the
            // status-lane note below and hides a wedged shim behind an
            // install recommendation; the note keeps the verdict (and the
            // remedy) while naming the uncertainty.
            if resolve_vendor_cli(spec).is_some() {
                // One message, two channels: `probe` carries the
                // `unanswerable: ` verdict prefix for JSON consumers, the
                // human row renders only `note` (same channel as
                // `degrade_probe_failure` below) — stderr is invisible to a
                // `--output json`-style consumer of the human table.
                let detail = format!(
                    "the CLI is present but its --version probe failed, timed out, or \
                     returned an unparseable version; `pinvou connectors ensure-cli {}` \
                     re-checks the install",
                    spec.id
                );
                entry["probe"] = json!(format!("unanswerable: {detail}"));
                entry["note"] = json!(detail);
                note!(
                    "[connectors] {} is present on disk or PATH, but its --version probe \
                     failed, timed out, or returned an unparseable version — reporting it as \
                     not installed would be a guess; run `pinvou connectors ensure-cli {}` to \
                     re-check",
                    spec.cli_bin,
                    spec.id
                );
            }
            // The GUI's uninstalled feishu DTO reports `configured: false`
            // rather than omitting the field (feishu.rs); JSON consumers
            // read booleans, not absent keys.
            if spec.id == "feishu" {
                entry["configured"] = json!(false);
            }
            if spec.min_version.is_some() {
                entry["upgrade_required"] = json!(false);
            }
        }
        // Installed — usable or below the command-model baseline. The two
        // arms shared their whole probe tail and merged (the verdict
        // difference is the derived `upgrade_required` flag plus the feishu
        // `configured` field below). The status probe still runs here, GUI
        // parity: `wecom_status` / `tmeet_status` gate on `*_cli_version`
        // (parse gate, not the minimum), so an overly old install gets the
        // same `auth …` spawn as a usable one and reports `connected = ok &&
        // authorized` / "Logged in" from the live probe. A pre-fix hard
        // `connected:false, ok:false` lied "logged out" for a credential
        // the vendor still holds. `upgrade_required` is the
        // CLI-only extra the GUI handles through ensure_cli's version
        // gate instead.
        VersionGate::Upgrade { raw } | VersionGate::Usable { raw } => {
            entry["installed"] = json!(true);
            entry["upgrade_required"] = json!(upgrade_required);
            entry["version"] = json!(raw);
            let (ok, stdout, stderr) = match run_status_probe_bounded(
                kind,
                Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECS),
            ) {
                Ok(result) => result,
                Err(error) => {
                    degrade_probe_failure(spec, &mut entry, &error);
                    return Ok(entry);
                }
            };
            let connected = connected_from_probe(kind, ok, &stdout, &stderr);
            if !upgrade_required && spec.id == "feishu" {
                // Mirror `feishu_status`'s extra `configured` flag (non-empty
                // appId in the auth status payload). Gated on the usable
                // verdict so field presence stays exact: an Upgrade entry
                // carries no `configured` key at all, as before the merge.
                let configured = parse_json(&stdout)
                    .or_else(|| parse_json(&stderr))
                    .as_ref()
                    .and_then(|value| value.get("appId"))
                    .and_then(Value::as_str)
                    .map(|app_id| !app_id.is_empty())
                    .unwrap_or(false);
                entry["configured"] = json!(configured);
            }
            entry["ok"] = json!(ok);
            entry["connected"] = json!(connected);
        }
    }
    Ok(entry)
}

/// Degrades a failed status probe on an entry whose version gate already
/// answered: the connector IS installed and its version is known, so the
/// entry keeps those facts and carries the failure as a `note` (rendered on
/// the human row too) instead of letting the caller's degrade path
/// fabricate `installed: false` with the reason visible only in JSON — the
/// same "hide a wedged shim behind an install recommendation" outcome the
/// `Missing` arm above refuses to produce.
fn degrade_probe_failure(spec: &VendorSpec, entry: &mut Value, error: &CliError) {
    entry["ok"] = json!(false);
    entry["connected"] = json!(false);
    entry["note"] = json!(format!(
        "status probe failed: {error} (`pinvou connectors ensure-cli {}` re-checks the install)",
        spec.id
    ));
    note!(
        "[connectors] {} is installed (its --version probe answered), but its status probe \
         failed: {error} — reporting connected=no with the reason; \
         run `pinvou connectors ensure-cli {}` to re-check",
        spec.cli_bin,
        spec.id
    );
}

fn set_enabled(
    kind: ConnectorKind,
    enabled: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let spec = kind.spec();
    // The switch itself is the unified scope state below — the CLI does NOT
    // write a `<id>_disabled` marker. The app retired that writer together
    // with the `set_*_enabled` commands (`skill_gate.rs`), so a marker
    // written here would be unclearable from every GUI surface and would
    // make the app delete the connector's skill directories forever.
    //
    // `enable` still removes a marker an older build may have left: it is
    // the only path that can heal one, and it only ever removes.
    if enabled {
        clear_legacy_disabled_marker(spec)?;
    }
    // The GUI switch (`set_disabled_connectors` → `apply_disabled_connectors_for`)
    // writes the plain scope's list and nothing else: hidden lists and the
    // DenyAll code scope are separate decisions (docs/capability-governance.md),
    // and `status` reads the plain scope. Same load-modify-save as the GUI and
    // `plugins enable/disable --scope plain`; a failed write fails the command.
    let package_id = pinvou3_lib::features::marketplace::scope::resolve_pack_owner_id(spec.id);
    let scope = pinvou3_lib::features::marketplace::ConnectorScope::Plain;
    let mut ids = pinvou3_lib::features::marketplace::load_disabled_bundles_for(scope);
    if enabled {
        ids.retain(|id| id != &package_id);
    } else if !ids.iter().any(|id| id == &package_id) {
        ids.push(package_id.clone());
    }
    // An enable is an explicit verdict for THIS id, so it names its target as
    // the write's toggle intent (the composer click's `toggledIds`): inside
    // the same locked write the writer commits the standing connect grant's
    // ownership token, and an older in-flight connect's compensating revoke —
    // which matches only while its token still stands — can no longer undo
    // the decision this command just persisted. A disable stays intent-less:
    // entering the disabled list is the whole-list write's own explicit-OFF
    // strip (the grant-consumed predicate), and the compensation legs are
    // pinned in the scope layer's tests.
    let toggled_ids: &[String] = if enabled {
        std::slice::from_ref(&package_id)
    } else {
        &[]
    };
    pinvou3_lib::features::marketplace::save_disabled_bundles_for_with_toggled_ids(
        scope,
        &ids,
        toggled_ids,
    )
    .map_err(|error| {
        CliError::failed(format!(
            "connectors {}: could not update the plain-scope disabled set: {error}",
            spec.id
        ))
    })?;
    // Round-43 review: same post-save read-back verification as the plugins
    // sibling (there over the normalized projection) — storage errors
    // already surfaced through the `?`, so this is only reachable if the
    // write did not leave the list in the requested state. Fail closed in both directions: an enable that did not stick
    // re-activates the package, and a lost disable leaves it active while
    // the caller sees success.
    let persisted = pinvou3_lib::features::marketplace::load_disabled_bundles_for(scope);
    if persisted.iter().any(|id| id == &package_id) == enabled {
        return Err(CliError::failed(format!(
            "connectors {}: could not persist the plain-scope disabled set (the resolved set \
             did not take the requested state)",
            spec.id
        )));
    }
    // Round-48 review: on ENABLE, a probe ERROR (wedged shim, timeout) no
    // longer folds into "not connected" for the destructive direction —
    // enable's purpose is turning the connector ON, and deleting the skill
    // tree because the status probe hung would remove the one artifact the
    // CLI cannot restore (the show direction is app-only). The module's own
    // wedged-probe doctrine ("a panicked probe knows NOTHING about this
    // connector") applies with even more force on a command that must never
    // delete. DISABLE keeps the switch-driven hide unconditionally: the
    // switch just turned the connector off, and the hide direction exists
    // precisely so the engine stops offering its commands — the probe
    // verdict is irrelevant to that decision.
    // Round-50 review: the verdict is also REPORTED exactly as learned. A
    // probe error knows NOTHING about connectivity, so folding it into a
    // clean-looking `connected: false` was indistinguishable from a real
    // verdict — the exact "unknown rendered as a clean-looking row" outcome
    // the status family's degraded rows refuse (absent/null there). The
    // JSON key stays present but null (the ima degrade row's "null is not
    // false") and the human row says "unknown"; the gating above is
    // untouched.
    let connected = cli_connected(kind).ok();
    let enable_probe_errored = enabled && connected.is_none();
    // GUI parity (round-18 finding 1): the on-disk skill gate looks ONLY at
    // the connection state + the legacy `<id>_disabled` marker
    // (`skill_gate.rs::ConnectorGate::skills_should_show`); the plain-scope
    // write above is the connector SWITCH — it governs the composite
    // materialization and tool gating in the GUI, which never deletes
    // `bundles/<id>/skills`. Tearing the tree down on the switch alone would
    // silently renege on a connection the user still has, with no surface
    // able to restore it (the show direction needs the app's embedded
    // bundle). A probe error counts as not-connected here exactly like the
    // GUI's ready probes fold `run_probe` errors to false.
    let skills_should_show = gui_skill_gate_shows_with(kind, connected.unwrap_or(false));
    // The hide direction is the CLI's to perform (see `hide_connector_skills`)
    // — a `disable` that left the skill tree on disk would keep the engine
    // offering commands the switch just turned off, until the desktop app
    // happens to run its gate refresh. The show direction still needs the
    // app's embedded bundle.
    let skills_removed = if skills_should_show {
        false
    } else if enable_probe_errored {
        // Enable + probe unknown: leave the tree in place and say so.
        false
    } else {
        hide_connector_skills(kind)?;
        true
    };
    let action = if enabled { "enabled" } else { "disabled" };
    let skills_refresh = if skills_removed {
        "removed"
    } else {
        "app-only"
    };
    let refresh_line = if skills_removed {
        "skills refresh: companion skill files removed".to_owned()
    } else if skills_should_show {
        // Nothing was pending: enabling a connected connector (or disabling
        // one that already kept its skills) leaves the skill files exactly
        // as they are, and the "deferred" phrasing would imply pending work.
        "skills refresh: nothing to do (skill files match the current state)".to_owned()
    } else if enable_probe_errored {
        // Round-48 review: name the enable-probe-unknown case — the tree
        // stays and a rerun (with a healthy shim) decides, instead of the
        // misleading "deferred to the desktop app".
        "skills refresh: left in place (connection probe failed — rerun once the connector CLI responds)".to_owned()
    } else {
        "skills refresh: deferred to the desktop app (embedded bundle unpack is app-only)"
            .to_owned()
    };
    // Round-50 review: the unknown verdict gets its own cell instead of a
    // fabricated no — the row must not read like a real verdict.
    let connected_line = match connected {
        Some(connected) => format!("connected: {}", yes_no(connected)),
        None => "connected: unknown (probe failed)".to_owned(),
    };
    let human = format!(
        "{action} {}\n{connected_line}\nskills should show: {}\n{refresh_line}",
        spec.id,
        yes_no(skills_should_show),
    );
    let value = json!({
        "ok": true,
        "id": spec.id,
        "action": action,
        "enabled": enabled,
        // Unknown is not false (round-50 review): a probe error keeps the
        // key present but null — the status family's ima degrade row shape
        // ("null is not false") — so a script can tell "the probe never
        // answered" from a real not-connected verdict.
        "connected": connected.map(|connected| json!(connected)).unwrap_or(Value::Null),
        "skills_should_show": skills_should_show,
        "skills_removed": skills_removed,
        "skills_refresh": skills_refresh,
    });
    Ok(success(render(output, human, &value)))
}

/// The consent-failure wrapping for the ima connect's INSTALL-channel consent
/// sync: the ima flow installs a skill PACK, and pack installs keep the
/// default-off registration (`sync_deny_all_scopes_after_install`) on BOTH
/// surfaces — the app's `ima_connect` (features/connectors/ima.rs) runs the
/// exact same entry point, unlike the vendor connect flow whose consent is
/// the ENABLE grant below. The install failure leaves the pack live but
/// unregistered (fail-open residue), so the copy tells the user to turn it
/// off manually — the mirror image of the connect channel's fail-closed
/// "reconnect" copy. `subject` is the outcome already reported, up to the
/// ", but" ("ima skills installed"); `pronoun` agrees with it ("them"). `id`
/// stays the scope-layer argument (the skill id, normalized to its package
/// id there), not necessarily the subject's first word.
fn sync_consent_after_install(id: &str, subject: &str, pronoun: &str) -> Result<(), CliError> {
    pinvou3_lib::features::marketplace::sync_deny_all_scopes_after_install(id).map_err(|error| {
        CliError::failed(format!(
            "{subject}, but {}: new sessions will enable {pronoun} by default — \
turn {pronoun} off in the tools list: {error}",
            pinvou3_lib::features::marketplace::scope::CONSENT_SYNC_FAILURE_MARKER
        ))
    })
}

/// The CONNECT-channel consent write shared by `apply_skills`' show branch
/// and `finish_connect_side_effects`: the connect gesture is itself the
/// consent (feat/connector-connect-grants-enable), routed through the SAME
/// gated entry the GUI drives — `deny_first_register_connector`, whose
/// owner-claim refusal and ledger gate apply here too (round-2 review
/// BLOCKER: calling the bare `grant_connect_enable` skipped both, so a CLI
/// connect could grant a foreign claimant's pack and a reconnect or an
/// `apply-skills` could silently revert an explicit disable). `Ok(false)` =
/// the gates declined to write (a recorded consent, or `show == false` — a
/// hidden connector; round-2 review: `finish_connect_side_effects` passes the
/// legacy-marker read so a CLI connect cannot grant over a marker the GUI's
/// own gate would honor, matching `apply_skills`' `visible` computation) —
/// nothing to do, the standing verdict stays; the flag is surfaced as
/// `consent_granted` in the `connect` JSON so a script can tell a fresh
/// grant from a declined one (round-1 review). A failed write FAILS the
/// command (fail-closed, the app's deny-first contract): the connector never
/// goes live unconsented, and with grant and rows alike absent the DenyAll
/// expansion keeps it off in new sessions until a reconnect retries. The
/// error message is the scope layer's single-source copy (persist failures
/// already carry `CONNECT_CONSENT_SYNC_FAILURE_MARKER`; refusals carry their
/// policy reason), so no CLI-side rewording can desynchronize the surfaces.
/// The full outcome is returned (not just `granted`) so the finish side
/// effects can COMMIT a relied-upon consent (round-7 review P2).
fn sync_consent_after_connect(
    id: &str,
    show: bool,
) -> Result<pinvou3_lib::features::marketplace::ConnectGrantOutcome, CliError> {
    pinvou3_lib::features::marketplace::deny_first_register_connector(id, show)
        .map_err(CliError::failed)
}

/// The standalone `apply-skills` maintenance variant: same gated boundary,
/// but the LEDGER-GATED, VERDICT-RESPECTING refresh entry instead of the
/// gesture one (round-3 review). A standalone maintenance run has no connect
/// gesture behind it — its show branch used to drive the gesture gate, whose
/// row-lifting arm silently re-enabled the no-ledger verdict cohorts (a
/// legacy-migrated disable, or a toggle-off after a failed connect persist:
/// row present, no ledger pair for the gate to see) on a scripted command
/// with exit 0. The refresh variant's verdict guard refuses over any stored
/// row, so explicit verdicts survive `apply-skills` regardless of ledger
/// backing; a never-consented connector still converges to the
/// connected=enabled shape (`apply_skills_show_branch_grants_the_enable`).
///
/// Deliberately NO relied-grant commit (round-7 review P2): the standalone
/// maintenance run materializes nothing app-side (its show direction's unpack
/// requires the desktop app), so its completion proves nothing about the
/// relied-upon consent's usability — committing there would disarm an
/// in-flight operation's fail-closed compensation over a failed
/// materialization. Only the connect gesture commits what it relied on.
fn sync_consent_after_maintenance(id: &str, show: bool) -> Result<bool, CliError> {
    pinvou3_lib::features::marketplace::deny_first_register_connector_refresh(id, show)
        .map(|outcome| outcome.granted)
        .map_err(CliError::failed)
}

/// Mirror of `<connector>_apply_skills` (`ConnectorGate::apply_skills_command`
/// → `skills_should_show()` = marker read + `ready_probe()`), unchanged from
/// the GUI: recompute `should_show`, then apply it. The gate deliberately
/// does NOT consult the plain-scope switch state — the GUI's toggle governs
/// composite materialization and never deletes `bundles/<id>/skills`, so the
/// CLI's hide direction fires only on the marker or the absence of a
/// connection (round-18 finding 1). The consent write is the
/// VERDICT-RESPECTING maintenance variant (`sync_consent_after_maintenance`,
/// round-3 review): this command has no connect gesture behind it, so it
/// must not lift a stored no-ledger disable the way a real connect may.
///
/// The `false` half is applied for real here — it is the app's plain
/// `remove_dir_all` of the skill dirs plus the NOTICE file, which needs no
/// embedded bundle (see the module header). Only the `true` half stays
/// app-side (the unpack source is the app's compiled-in bundle), along with
/// the execpolicy ruleset hot-refresh (live engine pool).
fn apply_skills(kind: ConnectorKind, output: OutputMode) -> Result<CliOutcome, CliError> {
    let spec = kind.spec();
    // Mirror the GUI: a vendor CLI that cannot even be probed counts as
    // "not connected" for the GATE (the visible outcome is the same: skills
    // stay hidden), instead of failing the whole command on a missing
    // binary. Round-50 review: the GATE folds the unknown into false (the
    // GUI's `skills_should_show()` semantics), but the RECEIPT no longer
    // does — a probe that ERRORED knows nothing, so `connected` reports
    // null / "unknown (probe failed)" instead of a clean-looking false, the
    // same doctrine `set_enabled` applies since this round. One carve-out
    // keeps the uninstalled degrade a clean verdict: a vendor CLI that does
    // not RESOLVE at all cannot be connected (the knowable state this
    // command's degrade contract is written against), so only a probe that
    // ran and failed (wedge, wait error, timeout) is unknown.
    let probe = cli_connected(kind);
    let probe_errored = probe.is_err() && resolve_vendor_cli(spec).is_some();
    let connected = probe.unwrap_or(false);
    let visible = gui_skill_gate_shows_with(kind, connected);
    // Whether THIS run's consent write landed the grant (round-3 review:
    // surfaced like `connect`'s, so a script can tell a fresh grant from a
    // declined/no-op run without a follow-up `status`; the hide direction
    // writes no consent at all).
    let consent_granted = if visible {
        sync_consent_after_maintenance(spec.id, visible)?
    } else {
        false
    };
    if !visible {
        hide_connector_skills(kind)?;
    }
    let applied_line = if visible {
        "skill unpack: requires the desktop app (embedded bundle)"
    } else {
        "skill removal: done (companion skill files removed)"
    };
    let connected_cell = if probe_errored {
        "unknown (probe failed)".to_owned()
    } else {
        yes_no(connected).to_owned()
    };
    let human = format!(
        "{} skills should show: {}\nconnected: {connected_cell}\n{applied_line}\nruleset refresh: requires the GUI engine pool",
        spec.id,
        yes_no(visible),
    );
    let value = json!({
        "ok": true,
        "id": spec.id,
        "visible": visible,
        "connected": if probe_errored { None } else { Some(connected) },
        // Round-3 review: parity with `connect`'s receipt — whether THIS
        // run's consent write landed the grant (false = declined over a
        // stored verdict / a legacy marker, or the hide direction wrote no
        // consent at all).
        "consent_granted": consent_granted,
        // The show direction remains app-only; the hide direction ran here.
        "skills_unpack": "app-only",
        "skills_removed": !visible,
        "ruleset_refresh": "gui-only",
    });
    Ok(success(render(output, human, &value)))
}

fn logout(kind: ConnectorKind, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let spec = kind.spec();
    let logout_deadline = Instant::now() + Duration::from_secs(CONNECT_DEFAULT_TIMEOUT_SECS);
    let mut value = match spec.id {
        // Mirror `wecom_logout`: no logout subcommand exists; delete the
        // credential directory `~/.config/wecom` (real user home, exactly
        // like the GUI — PINVOU3_HOME does not relocate vendor credentials).
        "wecom" => {
            let dir = wecom_config_dir()?;
            let existed = dir.exists();
            // A failed removal must not be reported as a clean logout: the
            // directory holds vendor credentials, so the error propagates
            // instead of being ignored (NotFound just means nothing was
            // stored). Intentional parity deviation from the GUI's `let _ =`
            // in wecom_logout: a destructive operation must be honest about
            // failing.
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(CliError::failed(format!(
                        "connectors: cannot remove the wecom credential directory: {error}"
                    )));
                }
            }
            bundle_store_on_disconnected(spec.id);
            json!({ "ok": true, "id": spec.id, "removed": existed })
        }
        // Mirror `feishu_logout` / `dingtalk_logout` / `tmeet_logout`: the
        // probe verdict is unified with the GUI's `logout_probe_verdict` —
        // a genuinely not-installed CLI degrades to `installed:false` and
        // clears the bundle store (the GUI's own comment says the verdict
        // is shared by all three), while a CLI that exists but fails its
        // version probe leaves the login state unconfirmed, and the error
        // surfaces without touching the store — claiming `installed:false`
        // there would skip the real logout while the vendor token stays on
        // disk. feishu previously skipped this gate and failed forever on
        // an uninstalled lark-cli while the store mirror kept claiming
        // connected.
        _ => {
            let args: &[&str] = if spec.id == "dingtalk" {
                &["auth", "logout", "--yes"]
            } else {
                &["auth", "logout"]
            };
            match logout_probe(spec, logout_deadline) {
                LogoutGate::Unconfirmed(note) => {
                    return Err(CliError::failed(format!("connectors logout: {note}")));
                }
                LogoutGate::NotInstalled => {
                    bundle_store_on_disconnected(spec.id);
                    // Round-40 review: `removed` rides every lane so a JSON
                    // consumer scripting over `connectors logout <id>` sees
                    // one shape — wecom already carried it; `installed`
                    // stays for the probe verdict this branch encodes.
                    json!({ "ok": true, "id": spec.id, "installed": false, "removed": false })
                }
                LogoutGate::Installed => {
                    let (ok, _, _) = run_cli_bounded(spec, args, logout_deadline)?;
                    if !ok {
                        return Err(CliError::failed(format!(
                            "{} CLI logout failed",
                            spec.display_name
                        )));
                    }
                    bundle_store_on_disconnected(spec.id);
                    json!({ "ok": true, "id": spec.id, "installed": true, "removed": true })
                }
            }
        }
    };
    // The GUI logout is two invokes, not one: `ToolStoreView.jsx` calls
    // `cfg.commands.logout` and then `cfg.commands.applySkills`, whose
    // `skills_should_show()` is necessarily false right after the
    // credentials are gone — so the desktop flow removes the companion skill
    // trees as part of every logout. Doing the vendor logout without this
    // leaves a fully connected-looking skill tree on disk, advertising
    // commands that can no longer authenticate.
    //
    // Runs only after a successful vendor logout (every failure branch above
    // returned already): skills must not be torn down while the credentials
    // are still in place.
    if let Err(error) = hide_connector_skills(kind) {
        return Err(CliError::failed(format!(
            "connectors logout: {} was logged out, but its companion skills are still on disk: \
             {error}. Fix the permissions and run `pinvou connectors apply-skills {}`",
            spec.id, spec.id
        )));
    }
    value["skills_removed"] = json!(true);
    Ok(success(render(
        output,
        format!(
            "logged out {}\ncompanion skills removed from {}",
            spec.id,
            connector_skills_dir(kind).display()
        ),
        &value,
    )))
}

/// Mirror of `wecom_config_dir` (real home, not PINVOU3_HOME), resolved the
/// way the GUI's `user_home_dir` resolves it per platform: `HOME` on unix —
/// never `USERPROFILE`, which WSL interop exports pointing at the Windows
/// profile and which would send the destructive `remove_dir_all` below at a
/// tree neither the vendor CLI nor the GUI ever wrote while reporting the
/// real tokens still live — and `USERPROFILE` first on Windows. An unset
/// home is an error, not an empty path: the directory feeds a destructive
/// `remove_dir_all`, and `Path::new("").join(...)` would resolve against
/// the process cwd.
#[cfg(unix)]
fn wecom_config_dir() -> Result<PathBuf, CliError> {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        return Err(CliError::failed(
            "connectors: cannot locate the wecom credential directory: HOME is not set",
        ));
    }
    Ok(Path::new(&home).join(".config").join("wecom"))
}

/// Pure precedence table behind the Windows arm below, taking the env
/// values as parameters so the whole table is unit-tested on every platform
/// (the CLI primarily targets macOS/Linux; only the caller is `cfg(windows)`).
/// Tier order is the GUI's Windows `user_home_dir` (windows_path.rs):
/// `USERPROFILE`, then `HOMEDRIVE`+`HOMEPATH` — joined like the GUI's
/// `format!("{drive}{path}")` and only when BOTH are set — then `HOME`.
/// A set-but-blank value never qualifies as a tier (the GUI's trim check);
/// `None` means no tier answered, which the caller renders as an error.
#[cfg(any(windows, test))]
fn wecom_windows_home(
    userprofile: Option<&str>,
    home: Option<&str>,
    homedrive: Option<&str>,
    homepath: Option<&str>,
) -> Option<PathBuf> {
    if let Some(profile) = userprofile.filter(|value| !value.trim().is_empty()) {
        return Some(PathBuf::from(profile));
    }
    if let (Some(drive), Some(path)) = (homedrive, homepath) {
        // `HOMEDRIVE` carries the colon, `HOMEPATH` the leading separator,
        // so the GUI concatenates rather than joins; the emptiness check
        // runs on the JOIN, so a set-but-blank half does not disqualify
        // the tier by itself.
        let joined = format!("{drive}{path}");
        if !joined.trim().is_empty() {
            return Some(PathBuf::from(joined));
        }
    }
    home.filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

/// Windows half of the split above (see the unix doc for the home-policy
/// rationale): the exact tier order of the GUI's Windows `user_home_dir` —
/// `USERPROFILE`, then `HOMEDRIVE`+`HOMEPATH` (both set), then `HOME`. One
/// deviation from the GUI is kept: an unset home is an error here, not
/// `temp_dir()` — the directory feeds a destructive `remove_dir_all` (the
/// unix doc above).
#[cfg(windows)]
fn wecom_config_dir() -> Result<PathBuf, CliError> {
    let userprofile = std::env::var("USERPROFILE").ok();
    let home = std::env::var("HOME").ok();
    let homedrive = std::env::var("HOMEDRIVE").ok();
    let homepath = std::env::var("HOMEPATH").ok();
    let Some(home) = wecom_windows_home(
        userprofile.as_deref(),
        home.as_deref(),
        homedrive.as_deref(),
        homepath.as_deref(),
    ) else {
        return Err(CliError::failed(
            "connectors: cannot locate the wecom credential directory: none of \
             USERPROFILE, HOMEDRIVE+HOMEPATH or HOME is set",
        ));
    };
    Ok(Path::new(&home).join(".config").join("wecom"))
}

// ─────────────────────────────── ensure-cli ───────────────────────────────

/// Platform lock table — the same pinned artifacts
/// `features/connectors/native_installer.rs` reads (URL + archive/binary
/// SHA-256). Read through the app crate's `connector_lock::lock_json()`
/// rather than a second `include_str!` copy: a hand-maintained duplicate of
/// a cfg-gated table is exactly the drift the rest of this module guards
/// against, and the app export returns byte-identical content (empty on
/// platforms with no reviewed artifacts, which keeps the `NO_LOCK` error
/// path below intact).
///
/// The lock table has no `serde` derive here (the CLI crate depends on
/// `serde_json` only), so artifacts are pulled out as `Value` records.
struct LockArtifact {
    name: String,
    version: String,
    url: String,
    mirror_url: Option<String>,
    archive_sha256: String,
    binary_sha256: String,
}

fn load_lock() -> Result<(String, Vec<LockArtifact>), CliError> {
    const NO_LOCK: &str = "this platform has no reviewed connector CLI install records";
    let lock_json = pinvou3_lib::platform::connector_lock::lock_json();
    if lock_json.is_empty() {
        return Err(CliError::failed(NO_LOCK));
    }
    let table: Value = serde_json::from_str(lock_json)
        .map_err(|_| CliError::failed("connector CLI lock table is invalid"))?;
    if table.get("schemaVersion").and_then(Value::as_i64) != Some(1) {
        return Err(CliError::failed(
            "connector CLI lock table schema is not supported",
        ));
    }
    let expected = pinvou3_lib::platform::paths::connector_platform_dir(
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .unwrap_or_default();
    let platform = table
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if platform != expected {
        return Err(CliError::failed(NO_LOCK));
    }
    let artifacts = table
        .get("artifacts")
        .and_then(Value::as_array)
        .map(|artifacts| {
            artifacts
                .iter()
                .map(|artifact| LockArtifact {
                    name: string_field(artifact, "name"),
                    version: string_field(artifact, "version"),
                    url: string_field(artifact, "url"),
                    mirror_url: optional_string_field(artifact, "mirrorUrl"),
                    archive_sha256: string_field(artifact, "archiveSha256"),
                    binary_sha256: string_field(artifact, "binarySha256"),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok((platform, artifacts))
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn optional_string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Download candidates tried in order — the GUI `artifact_download_urls`
/// chain: the GitHub acceleration prefix env (opt-in), the lock table's
/// reviewed `mirrorUrl`, then the official URL. Labels name the candidate
/// class in errors, never the URL itself (mirror URLs can be intranet
/// addresses). Each candidate is checksum-verified by the caller.
///
/// The opt-in prefix follows the GUI's `github_prefixed_url` rule: only a
/// github.com release URL can be re-hosted under the acceleration prefix.
fn artifact_download_urls(artifact: &LockArtifact) -> Vec<(&'static str, String)> {
    let mut urls = Vec::new();
    if let Ok(prefix) = std::env::var(pinvou3_lib::features::GITHUB_ASSET_MIRROR_PREFIX_ENV) {
        let prefix = prefix.trim();
        if !prefix.is_empty() && artifact.url.starts_with("https://github.com/") {
            urls.push((
                "GitHub mirror prefix",
                format!("{}/{}", prefix.trim_end_matches('/'), artifact.url),
            ));
        }
    }
    if let Some(mirror) = artifact.mirror_url.clone() {
        urls.push(("reviewed mirror", mirror));
    }
    urls.push(("official URL", artifact.url.clone()));
    urls
}

fn ensure_cli(kind: ConnectorKind, output: OutputMode) -> Result<CliOutcome, CliError> {
    let spec = kind.spec();
    if cli_installed(spec) {
        let value = json!({ "ok": true, "id": spec.id, "already": true });
        return success_or_render(output, spec.id, "already installed", value);
    }
    match spec.id {
        // Mirror `install_tmeet_cli`: npm global install of the pinned spec.
        "tmeet" => run_npm_install(spec)?,
        // Mirror `native_installer::ensure_native_cli`: download the pinned
        // archive, verify both hashes, stage the executable into the
        // versioned asset directory.
        _ => ensure_native_cli(spec)?,
    };
    ensure_cli_execution_verdict(spec, output)
}

/// The user-facing claim of `ensure-cli` is "the CLI is present and
/// executes", not "some bytes landed": a hash-matched destination that the
/// OS refuses to execute (a staged file losing its exec bit through a
/// filesystem that ignores the 0755, a quarantine attribute, a shim
/// resolving to a broken interpreter) must surface here instead of the next
/// status probe. `cli_installed` runs the real `--version`, and the check is
/// NOT skipped when `ensure_native_cli` reports the hash already matched:
/// that means the file verified without this call installing anything, so
/// an unexecutable pre-existing binary is caught on the repair path too —
/// exactly the state a user runs `ensure-cli` to fix. Split out from the
/// download lanes so the hermetic unit tests can pin this verdict without
/// executing a live download.
fn ensure_cli_execution_verdict(
    spec: &VendorSpec,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    if !cli_installed(spec) {
        return Err(CliError::failed(format!(
            "{} CLI is present on disk but will not execute (or its `--version` output could \
             not be parsed); retry with `connectors ensure-cli` after repairing the file's \
             permissions — and if the repair does not help, the pinned vendor's version output \
             format may have changed and needs a package update",
            spec.display_name
        )));
    }
    let value = json!({ "ok": true, "id": spec.id, "already": false });
    success_or_render(output, spec.id, "installed", value)
}

fn success_or_render(
    output: OutputMode,
    id: &str,
    action: &str,
    value: Value,
) -> Result<CliOutcome, CliError> {
    Ok(success(render(
        output,
        format!("{id} cli {action}"),
        &value,
    )))
}

/// Mirror of `install_tmeet_cli` + `connector_cli::run_with_timeout`:
/// stdin nulled (installers hang on an inherited TTY-less stdin), output
/// captured to `~/.pinvou3/cli-install.log`, hard timeout. Owns both npm
/// failure shapes: a clean double non-zero exit fails with the
/// `connectors_npm_install_failed: {display_name} CLI install failed` shape
/// below, any hard `Err` with the aggregated-causes shape.
fn run_npm_install(spec: &VendorSpec) -> Result<(), CliError> {
    // Same cross-process serialization as the native lane's lock (see
    // `ensure_native_cli`): concurrent `ensure-cli` runs — npm and native
    // alike — must not race (here on npm's global prefix tree and the shared
    // install log). Blocking wait is fine, same discipline as the native
    // lane: installs are rare and the loser just installs over the finished
    // tree. The guard releases when this function returns.
    let mut install_lock = open_install_lock()?;
    // Blocking acquire, by design (round-37 review): the holder's whole
    // critical section is bounded (two npm attempts ≤ 2×180s, native-lane
    // download ≤ 3 candidate URLs × 900s each, tar ≤ 120s, plus hashing),
    // so a loser's wait is bounded in practice by ~50 minutes of
    // legitimate concurrent install work (round-40 review corrected the
    // arithmetic: the download loop's mirror + official retries multiply
    // the 900s budget, they do not share it). Residual, known:
    // a holder that is SIGSTOP'd or wedged OUTSIDE those phases blocks a
    // second ensure-cli indefinitely — the user's own terminal shows the
    // stopped process, and the GUI takes no part in this lock.
    let _install_guard = install_lock.write().map_err(install_lock_unavailable)?;
    // npm is an npm.cmd shim on Windows; resolve the candidate and wrap the
    // spawn the same way every other vendor CLI child is wrapped.
    let npm = find_first_on_path("npm")
        .ok_or_else(|| CliError::failed("npm was not found on PATH; install Node.js first"))?;
    // GUI parity (`tmeet.rs::install_tmeet_cli`): the default npm registry
    // first, then one retry through npmmirror — "registry.npmjs.org is
    // often unreachable on China networks" is the GUI's own rationale for
    // the second attempt. Marker lines separate the attempts in the shared
    // append-only log so the first failure's cause is not lost. An `Err`
    // from the first attempt (the 180 s timeout, a wait error, a spawn
    // failure) is retry-worthy exactly like a clean non-zero exit — on the
    // networks this mirror exists for the dominant failure mode is the
    // npmjs.org hang into the timeout, so aborting here would skip the
    // mirror that would have succeeded (the GUI falls through on `Err`
    // too, `tmeet.rs` `first.as_ref().is_ok_and`).
    pinvou3_lib::features::append_cli_install_log("── npm install (default npm registry) ──");
    let first = run_npm_attempt(spec, &npm, None);
    if first.as_ref().is_ok_and(|ok| *ok) {
        return Ok(());
    }
    pinvou3_lib::features::append_cli_install_log(
        "── default registry failed, retrying via npmmirror ──",
    );
    let second = run_npm_attempt(spec, &npm, Some(pinvou3_lib::platform::NPM_MIRROR_REGISTRY));
    if second.as_ref().is_ok_and(|ok| *ok) {
        return Ok(());
    }
    // Both attempts failed. Any hard `Err` (timeout/wait/spawn) is
    // aggregated starting from the FIRST error, the GUI's rule — reporting
    // only the retry error would bury a first failure unrelated to the
    // network.
    let mut causes: Vec<String> = Vec::new();
    if let Err(primary) = &first {
        causes.push(format!("default registry error: {primary}"));
    }
    if let Err(retry) = &second {
        causes.push(format!("npmmirror retry error: {retry}"));
    }
    let log_path = pinvou3_home().join("cli-install.log");
    if causes.is_empty() {
        // Round-46 review: a clean double non-zero exit is the MOST COMMON
        // npm failure shape and this lane must still lead with the stable
        // code the docs advertise. The hint only names the log that actually
        // exists: npm's stdio falls back to null when the log file cannot
        // be created, and pointing at a file that was never written sends
        // the user hunting a empty trail.
        let hint = if log_path.is_file() {
            format!(", see {}", log_path.display())
        } else {
            String::new()
        };
        return Err(CliError::failed(format!(
            "connectors_npm_install_failed: {} CLI install failed{hint}",
            spec.display_name
        )));
    }
    // Round-45: code-prefixed per the family error-code convention; the
    // causes and log path stay as the human explanation.
    Err(CliError::failed(format!(
        "connectors_npm_install_failed: npm install failed: {}; log at {}",
        causes.join("; "),
        log_path.display()
    )))
}

/// One npm attempt of [`run_npm_install`]: appends its stdout/stderr to the
/// shared install log — append, never truncate, the GUI's rule that the log
/// carries every stage's output of a multi-stage install — under the same
/// supervised bracket as every long-running vendor child.
fn run_npm_attempt(
    spec: &VendorSpec,
    npm: &std::path::Path,
    registry: Option<&'static str>,
) -> Result<bool, CliError> {
    let log_path = pinvou3_home().join("cli-install.log");
    let mut args: Vec<&str> = vec!["install", "-g", TMEET_NPM_SPEC];
    let registry_arg;
    if let Some(registry) = registry {
        registry_arg = format!("--registry={registry}");
        args.push(&registry_arg);
    }
    // The GUI's `run_with_timeout` rotates the shared log past its 8 MiB
    // budget before each run; this lane redirects npm stdio into the same
    // file directly, so it enforces the same bound itself (the comment on
    // `run_npm_install` claims "the app's rotation" — this call is what
    // makes that true here).
    pinvou3_lib::features::rotate_cli_install_log_if_oversized(&log_path);
    let mut cmd = crate::support::build_command(npm, &args);
    crate::support::set_process_group(&mut cmd);
    // The GUI's tmeet install applies the user npm prefix (the shared
    // apply_user_npm_prefix helper), so `ensure-cli tmeet` must not try to
    // write /usr/local without sudo.
    apply_user_npm_prefix(&mut cmd);
    for (key, value) in spec.envs {
        cmd.env(key, value);
    }
    // Round-44 review: npm's output is redirected straight into this file
    // (scrubbing in-flight would mean piping and capping the stream), so
    // the one hardening that applies at the redirect is creation mode — a
    // world-readable 0644 log next to the npmrc tokens it can echo is the
    // wrong default. Unix-scoped like every other 0600 claim in this CLI.
    let (out, err) = {
        // Single arm with unix-only statements (the `download_https`
        // OpenOptions precedent): the two former cfg arms differed only by
        // the 0600 mode at create and the best-effort tighten below.
        let mut open_log = std::fs::OpenOptions::new();
        open_log.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            open_log.mode(0o600);
        }
        match open_log.open(&log_path) {
            Ok(file) => {
                #[cfg(unix)]
                {
                    // Round-46 review: mode(0o600) applies only on CREATE —
                    // the desktop app usually creates this shared log first
                    // with the umask default, and this CLI's npmrc-token
                    // rationale applies to the append just the same. Best
                    // effort: a chmod failure must not fail the install.
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
                }
                match file.try_clone() {
                    Ok(clone) => (Stdio::from(file), Stdio::from(clone)),
                    Err(_) => (Stdio::null(), Stdio::null()),
                }
            }
            Err(_) => (Stdio::null(), Stdio::null()),
        }
    };
    cmd.stdin(Stdio::null()).stdout(out).stderr(err);
    // Same bracket as every other long-running vendor child: the npm
    // install can block for minutes, and a terminal SIGINT must take it
    // down with this CLI instead of orphaning it in its own group.
    // `spawn_supervised` also closes the spawn→register window (see
    // `run_cli_bounded`).
    let mut child = crate::support::supervise::spawn_supervised(&mut cmd)
        .map_err(|error| CliError::failed(format!("npm install failed to start: {error}")))?;
    // RAII bracket per the supervise module's rule (see `run_cli_bounded`):
    // the paired forgets below answer the ordinary exits, the guard covers
    // everything a panic could skip.
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    match child.wait_timeout(Duration::from_secs(NPM_INSTALL_TIMEOUT_SECS)) {
        Ok(Some(status)) => {
            // Reaped here, so the group must leave the registry before
            // the OS can recycle the pgid.
            group.release();
            Ok(status.success())
        }
        Ok(None) => {
            crate::support::kill_process_tree(&mut child);
            group.release();
            Err(CliError::failed(format!(
                "CLI install timed out after {NPM_INSTALL_TIMEOUT_SECS}s (network or proxy blocked; log at {})",
                log_path.display()
            )))
        }
        Err(error) => {
            // An OS-level wait error leaves the child's state unknown, and a
            // plain `?` would both orphan it and leave its group registered —
            // so it goes down with the group (it may still be running) and the
            // registration is released, the same convention as the timeout arm.
            crate::support::kill_process_tree(&mut child);
            group.release();
            Err(CliError::failed(format!("wait: {error}")))
        }
    }
}

/// Headless mirror of `native_installer::ensure_native_cli` for the
/// lock-table CLIs (lark-cli / wecom-cli / dws). Differences (disclosed in
/// the module doc): extraction uses the system `tar`; both SHA-256
/// verifications are identical to the GUI path. The license side-files the
/// GUI writes are NO LONGER skipped (round-40 review): the same writer
/// runs over the same version dir, so a CLI-provisioned machine carries
/// the same `licenses/` copies.
/// Opens (creating if needed) the cross-process `locks/connector-install.lock`
/// both install lanes serialize on. One copy of the directory-create, open
/// and error strings — the fd_lock write guard borrows its `RwLock`, so the
/// blocking acquire stays at the call sites (round-39 review: the two
/// hand-copied blocks drifted on nothing today but had every opportunity to).
///
/// Round-49: the directory-create and open moved to the shared
/// `support::open_family_lock_file` seam. Round-48 review had this lock
/// CREATED at 0600 like every other file this family creates; the shared
/// seam now also TIGHTENS the file to 0600 on every open (best-effort, the
/// cli-install.log chmod-on-every-append doctrine), so a lock file left at
/// the umask default by an older build heals instead of staying readable by
/// every local account that could then hold LOCK_EX and wedge `ensure-cli`
/// behind this command's documented blocking wait. (Round-50 review: the
/// stale "later wave" sentence is gone — memory/personas/scheduled/voice
/// all call `open_family_lock_file` in this very tree.)
///
/// Round-50 review: all three failure arms — directory-create, open and
/// the flock acquire below — carry the same `connectors_install_lock_unavailable`
/// code docs/pinvou-cli.md lists for the lock lane. A script matching the
/// code must not depend on WHICH lock step failed; the human explanation
/// behind the code still names it.
///
/// Round-51 cleanup: the `RwLock` wrap and the two-arm `FamilyLockError`
/// mapping moved to `support::family_lock` as well; this fn passes the two
/// byte-identical message texts as closures (the failed arm's path is
/// ignored here, exactly as the hand-copied match ignored it).
fn open_install_lock() -> Result<fd_lock::RwLock<std::fs::File>, CliError> {
    crate::support::family_lock(
        "connector-install.lock",
        |_dir, error| {
            CliError::failed(format!(
                "connectors_install_lock_unavailable: cannot create the connector lock \
                 directory: {error}"
            ))
        },
        |_path, error| {
            CliError::failed(format!(
                "connectors_install_lock_unavailable: cannot open the install lock: {error}"
            ))
        },
    )
}

/// The install-lock acquisition refusal, shared by both lanes that take the
/// lock (the npm lane's `run_npm_install` and `ensure_native_cli`) — one
/// copy of the message, same rule as [`open_install_lock`]'s directory-create
/// and open strings. Round-45: code-prefixed per the family error-code
/// convention; the human explanation follows the code.
///
/// Reachability note for tests: the acquire is a BLOCKING flock by design
/// (round-37 review above), so contention makes the loser wait rather than
/// fail — this arm fires only on a hard flock error (e.g. EINTR). The
/// contract therefore pins the message text on this seam (unit test
/// `install_lock_refusal_carries_the_code_prefix`) instead of a
/// lock-contention lane that could never deterministically reach the arm.
fn install_lock_unavailable(error: impl std::fmt::Display) -> CliError {
    CliError::failed(format!(
        "connectors_install_lock_unavailable: cannot acquire the install lock: {error}"
    ))
}

fn ensure_native_cli(spec: &VendorSpec) -> Result<(), CliError> {
    // Serialize concurrent CLI installs (two `ensure-cli` processes would
    // race on the shared staging archive and destination); blocking wait is
    // fine — installs are rare and the loser just re-verifies the hash.
    // Scope note: this lock gates CLI×CLI only. A GUI-triggered install of
    // the same connector takes the desktop's in-process mutex, not this
    // file lock, and GUI×CLI interleaving stays a disclosed residual (the
    // payloads are SHA-256-pinned and installed by atomic rename, so the
    // outcome remains correct) — see docs/pinvou-cli.md Known limitations.
    let mut install_lock = open_install_lock()?;
    let _install_guard = install_lock.write().map_err(install_lock_unavailable)?;

    let (platform, artifacts) = load_lock()?;
    let artifact = artifacts
        .iter()
        .find(|artifact| artifact.name == spec.cli_bin)
        .ok_or_else(|| {
            CliError::failed(format!(
                "no reviewed install record for {} on this platform",
                spec.cli_bin
            ))
        })?;
    let filename = executable_name(&artifact.name);
    let version_dir = assets_cli_dir(&artifact.name, &artifact.version);
    let destination = version_dir.join(&filename);
    if file_is_sha256(&destination, &artifact.binary_sha256) {
        // GUI parity (`native_installer::ensure_native_cli`): a matching hash
        // says the bytes on disk are right; only the presence check the
        // caller then runs tells the user the CLI binary actually executes.
        // Mirrors the GUI, where `install()` is a no-op exactly when the
        // hash matched and `present()` still runs in
        // `ensure_cli_with`/"安装完成但无法执行" — so install=true here
        // regardless of which branch produced the bytes (round-18 finding 3).
        // Round-41 review: the license side-file must not depend on WHICH
        // branch produced the bytes. A transient failure in the late write
        // (after the binary rename) used to leave a hash-matched install
        // whose every later run took this early return with no license on
        // disk — unrecoverable by re-running ensure. The writer is an
        // idempotent overwrite, so re-attempting it here heals the gap; a
        // persistent failure fails the command exactly like the late write
        // does (a redistribution-compliance gap must not silently succeed).
        write_license(&version_dir, &artifact.name)?;
        return Ok(());
    }

    std::fs::create_dir_all(&version_dir).map_err(|error| {
        CliError::failed(format!("cannot create connector asset directory: {error}"))
    })?;
    let staging_dir = assets_staging_dir().join(&platform);
    std::fs::create_dir_all(&staging_dir)
        .map_err(|error| CliError::failed(format!("cannot create staging directory: {error}")))?;
    // Round-45: an install killed by a signal never unwinds, so the cleanup
    // closures at the extract/staging sites below never run, and their
    // pre-cleans only ever touch the CURRENT pid's paths — a dead pid's
    // `<name>-extract-<pid>/` and `.{name}.installing-<pid>` sat in these two
    // directories forever because no later run swept them. Sweep both before
    // anything new lands in them.
    #[cfg(unix)]
    {
        // Windows keeps the current-pid pre-cleans the two sites below do,
        // but this crate has no kill()-style existence probe for it, so its
        // dead-pid debris stays — disclosed residual.
        sweep_dead_pid_debris(&staging_dir);
        sweep_dead_pid_debris(&version_dir);
    }
    let archive_ext = if artifact.url.ends_with(".zip") {
        "zip"
    } else {
        "tar.gz"
    };
    let archive = staging_dir.join(format!(
        "{}-{}.{}",
        artifact.name, artifact.version, archive_ext
    ));
    if !file_is_sha256(&archive, &artifact.archive_sha256) {
        // GUI `download_verified` chain (`artifact_download_urls`): every
        // candidate is checksum-verified before it counts, so a tampered
        // mirror only costs a retry — without the chain, the networks the
        // mirrorUrl/npmmirror entries were reviewed for fail the install
        // permanently while the GUI's install succeeds. Every candidate's
        // cause is kept: the GUI aggregates deliberately ("keeping only the
        // last error would hide the first root cause that triggered the
        // mirror retry", `native_installer.rs`) and on exactly the networks
        // this chain exists for, first-cause burial is the common case.
        let mut causes: Vec<String> = Vec::new();
        let mut verified = false;
        for (label, url) in artifact_download_urls(artifact) {
            match download_https(&url, &archive) {
                Ok(()) => {
                    if file_is_sha256(&archive, &artifact.archive_sha256) {
                        verified = true;
                        break;
                    }
                    let _ = std::fs::remove_file(&archive);
                    // Round-45: code-prefixed per the family error-code
                    // convention; the checksum phrase stays in the human
                    // text (the download aggregate joins these causes).
                    causes.push(format!(
                        "{label}: connectors_archive_checksum_mismatch: archive checksum \
                         mismatch against the reviewed SHA-256"
                    ));
                }
                // Round-40 review: the labels-only rule above promises
                // never to echo a candidate URL (mirror prefixes can carry
                // userinfo) — reqwest's error Display embeds it, so the
                // cause gets the platform's free-text scrub before joining
                // the aggregate.
                Err(error) => causes.push(format!(
                    "{label}: {}",
                    pinvou3_lib::platform::redact_url_credentials_in_text(&error.to_string())
                )),
            }
        }
        if !verified {
            // Round-46 review: lead the aggregate with the stable code — the
            // family's own contract tests pin code-FIRST on the sibling
            // lanes, so `starts_with` matching established by this PR would
            // miss a checksum failure buried after the candidate labels.
            let checksum = causes
                .iter()
                .any(|cause| cause.contains("connectors_archive_checksum_mismatch"));
            let summary = format!(
                "{} archive download failed (all {} candidate download sources exhausted): {}",
                artifact.name,
                causes.len(),
                causes.join("; ")
            );
            if checksum {
                return Err(CliError::failed(format!(
                    "connectors_archive_checksum_mismatch: {summary}"
                )));
            }
            return Err(CliError::failed(summary));
        }
    }

    let extract_dir = staging_dir.join(format!("{}-extract-{}", artifact.name, std::process::id()));
    let _ = std::fs::remove_dir_all(&extract_dir);
    // One cleanup point for the extract/locate/verify section, the same
    // closure idiom the staging-to-destination section below uses: every
    // error exit flows out of the closure and the conditional `let _ =`
    // after it removes the extract directory. Success keeps it — the
    // extracted binary still lives inside until the staging rename below
    // moves it out, and the tail of `ensure_native_cli` removes the
    // directory unconditionally either way.
    let extraction_result = (|| -> Result<PathBuf, CliError> {
        std::fs::create_dir_all(&extract_dir).map_err(|error| {
            CliError::failed(format!("cannot create extract directory: {error}"))
        })?;
        extract_member(&archive, &filename, &extract_dir)?;
        // tar preserves the member's internal directory layout, so the binary
        // may land in a nested dir; locate it by name before verifying.
        let extracted = find_file_by_name(&extract_dir, &filename).ok_or_else(|| {
            CliError::failed(format!(
                "{} executable not found in the extracted archive",
                artifact.name
            ))
        })?;
        if !file_is_sha256(&extracted, &artifact.binary_sha256) {
            return Err(CliError::failed(format!(
                "{} executable checksum mismatch",
                artifact.name
            )));
        }
        Ok(extracted)
    })();
    if extraction_result.is_err() {
        let _ = std::fs::remove_dir_all(&extract_dir);
    }
    let extracted = extraction_result?;

    let staging = version_dir.join(format!(".{filename}.installing-{}", std::process::id()));
    let _ = std::fs::remove_file(&staging);
    // The staging-to-destination section cleans up after itself on every
    // error exit, like the extraction section above: a best-effort failure
    // must not leave the `.installing-<pid>` file or the extract directory
    // behind (a later run only cleans its own pid's leftovers).
    let staging_result = (|| -> Result<(), CliError> {
        std::fs::rename(&extracted, &staging)
            .map_err(|error| CliError::failed(format!("cannot stage connector binary: {error}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).map_err(
                |error| CliError::failed(format!("cannot set executable permissions: {error}")),
            )?;
        }
        // Flush the staged binary before the destination rename — the GUI's
        // installer syncs both stages (round-39 review: same torn-binary
        // window the download sync above closes). The staging file was
        // created by rename, so the flush goes through a fresh handle; it
        // must be a WRITE handle — on Windows `sync_all` maps to
        // `FlushFileBuffers`, which needs one and denies a read-only handle
        // (round-40 review; the GUI installer syncs its write handle the
        // same way).
        std::fs::OpenOptions::new()
            .write(true)
            .open(&staging)
            .and_then(|file| file.sync_all())
            .map_err(|error| {
                CliError::failed(format!("cannot flush the staged connector binary: {error}"))
            })?;
        // On posix `rename` replaces the destination atomically — the pre-`remove_file`
        // this site used to do opened a window where a concurrent spawner resolved
        // a MISSING binary (the Known limitations copy already promised "installed
        // by atomic rename"). The Windows arm keeps the explicit remove for GUI
        // parity (`native_installer.rs` does the same remove-then-rename
        // unconditionally) — std's Windows `rename` maps to MoveFileExW with
        // REPLACE_EXISTING and would replace by itself, so the remove is
        // redundant rather than required; it trades a brief missing-binary
        // window (crash between remove and rename recovers by re-running
        // ensure-cli) for byte-for-byte behaviour parity with the desktop
        // installer, and installs are file-lock serialized CLI×CLI. Both arms
        // are typed `Result<(), CliError>`: the closure's tail expression must
        // not let the raw `io::Error` leak into the closure's inferred type
        // (the `?` above then demands a `From<CliError> for io::Error` that
        // does not exist — the Windows target did not compile before this was
        // explicit).
        #[cfg(unix)]
        let replace = std::fs::rename(&staging, &destination)
            .map_err(|error| CliError::failed(format!("cannot finish connector install: {error}")));
        #[cfg(windows)]
        let replace = (|| -> Result<(), CliError> {
            if destination.exists() {
                std::fs::remove_file(&destination).map_err(|error| {
                    CliError::failed(format!("cannot replace old connector binary: {error}"))
                })?;
            }
            std::fs::rename(&staging, &destination).map_err(|error| {
                CliError::failed(format!("cannot finish connector install: {error}"))
            })
        })();
        replace
    })();
    // The staging file is only removed on the failure exits here: after a
    // successful rename it no longer exists, and on an error exit a later
    // run would otherwise only clean its own pid's leftovers.
    if staging_result.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    let _ = std::fs::remove_dir_all(&extract_dir);
    staging_result?;
    // Round-40 rationale (why the side-file exists and why a failure fails
    // the install) lives on `write_license`'s doc — the hash-matched early
    // return above shares the same writer through it.
    write_license(&version_dir, &artifact.name)?;
    Ok(())
}

/// The managed-license side-file both [`ensure_native_cli`] exits write —
/// the hash-matched early return and the fresh-install tail — so the write
/// must not depend on WHICH branch produced the bytes (round-41 review).
///
/// Round-40 review: the license side-files the GUI installer writes next
/// to every managed binary. The CLI skipped them, so a machine
/// provisioned only through `pinvou connectors ensure-cli` held pinned
/// third-party binaries with no license text anywhere — a
/// redistribution-compliance gap that silently succeeded. Same writer,
/// same `licenses/` location derived from the version dir; a failure
/// fails the install like the GUI's own installer, and the npm-lane
/// connectors (no bundled license text) keep the unknown-connector
/// refusal they have there.
fn write_license(version_dir: &Path, artifact_name: &str) -> Result<(), CliError> {
    pinvou3_lib::features::write_managed_license(version_dir, artifact_name).map_err(|error| {
        CliError::failed(format!(
            "connector installed, but its license file could not be written: {error}"
        ))
    })
}

/// Removes install debris left by a DEAD process: `<name>-extract-<pid>`
/// directories in the staging dir and `.{filename}.installing-<pid>` files in
/// the version dir. Round-45: a signal-killed install never unwinds, so the
/// cleanup closures at the two sites in [`ensure_native_cli`] never run, and
/// the pre-cleans there touch only the CURRENT pid's paths — every
/// SIGKILL/SIGTERM'd or crashed install leaked an extract dir and possibly a
/// staged binary that no later run ever removed. Each entry's suffix names
/// the writer's pid; the kernel is asked (`kill(pid, 0)`) whether that pid
/// still exists, and only entries whose pid is gone are removed, with a
/// stderr note per removal (via [`crate::note`], the closed-stderr-safe
/// macro). Unix only — see the call site for the Windows residual.
#[cfg(unix)]
fn sweep_dead_pid_debris(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        // An unreadable directory (a racing sweep, a sandbox) leaves
        // everything in place; the ensure path still pre-cleans the current
        // pid's own paths at the sites below.
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = debris_pid(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        if pid_is_alive(pid) {
            continue;
        }
        let path = entry.path();
        // The DirEntry's cached type does not follow symlinks: a planted
        // symlink is unlinked itself, never its target (same rule as the
        // stale-download part sweep).
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        let removed = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if removed.is_ok() {
            crate::note!(
                "note: removed connector install debris left by dead process {pid}: {}",
                path.display()
            );
        }
    }
}

/// Parses the pid from a debris name's trailing `-extract-<pid>` /
/// `.installing-<pid>` suffix. The name before the marker and the pid
/// digits must both be non-empty, so ordinary binaries (the version dir also
/// holds `<filename>` and `licenses/`) and half-spelled names never match.
#[cfg(unix)]
fn debris_pid(name: &str) -> Option<u32> {
    let (head, pid) = name.rsplit_once('-')?;
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let stem = head
        .strip_suffix("-extract")
        .or_else(|| head.strip_suffix(".installing"))?;
    if stem.is_empty() {
        return None;
    }
    pid.parse().ok()
}

/// `kill(pid, 0)` probes existence without delivering a signal: `Ok` means
/// the process exists, `EPERM` means it exists under another user — both
/// count as alive so a sweep never touches a running install's paths (a
/// shared home must not have one user's sweep deleting another user's
/// in-flight staging file). Everything else — `ESRCH`, and the out-of-range
/// rejection some kernels answer with `EINVAL` — counts as dead.
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        // Above i32::MAX: never a real pid, never something this crate
        // stamped (std::process::id() always converts).
        return false;
    };
    // A pid of 0 would probe this process GROUP and -1 every signallable
    // process, so 0 is answered as alive without the call: the writers stamp
    // real pids, and a hand-crafted `-extract-0` must not be deleted on a
    // guess. (Signal 0 itself delivers nothing; the special meanings only
    // change the permission answer.)
    if pid == 0 {
        return true;
    }
    // SAFETY: libc::kill is a direct kill(2) wrapper; no memory is touched,
    // and signal 0 performs only the existence/permission check.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

/// Finds the first regular file with `name` under `dir` (the walker does not
/// follow symlinks).
fn find_file_by_name(dir: &Path, name: &str) -> Option<PathBuf> {
    if dir.is_file() {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()? {
        // Skip an unreadable entry instead of propagating `None` out of the
        // whole walk: with `?` here a single EACCES on one sibling aborted
        // the search and surfaced as "executable not found in the extracted
        // archive", pointing the user at the archive instead of at the
        // permission problem.
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if let Some(found) = find_file_by_name(&path, name) {
                return Some(found);
            }
        } else if path.file_name().map(|n| n == name).unwrap_or(false) {
            // Round-48 review: a regular FILE only. The doc says "first
            // regular file"; accepting any non-directory let a planted
            // FIFO (defence-in-depth: the archive is hash-pinned, but this
            // walk is the module's stated inner wall) hang `sha256_file`
            // on open with no deadline.
            if metadata.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// HTTPS-only download capped at the app's archive limit, staged through a
/// `.part` sibling so a crashed download never leaves a truncated file at the
/// real path (rename is atomic on the same filesystem).
fn download_https(url: &str, destination: &Path) -> Result<(), CliError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| CliError::failed("connector download URL is invalid"))?;
    if parsed.scheme() != "https" {
        return Err(CliError::failed("connector download URL must be https"));
    }
    let response = reqwest::blocking::Client::builder()
        // Same budget as the GUI's `download_verified`: the app's
        // 900 s archive total (sized for ~150 KB/s slow links) and its 15 s
        // connect timeout — a CLI-only install must not time out where the
        // GUI succeeds (`platform::download::ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT`).
        .timeout(pinvou3_lib::platform::ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT)
        .connect_timeout(Duration::from_secs(15))
        // Same https-only redirect policy as the GUI's `download_verified`
        // (features/connectors/native_installer.rs): content integrity is
        // pinned by sha256, but a scheme-downgrading redirect must not leak
        // the URL to a plaintext hop either.
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 || attempt.url().scheme() != "https" {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .user_agent(concat!("pinvou-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| CliError::failed(format!("cannot build download client: {error}")))?
        .get(parsed)
        .send()
        .map_err(|error| {
            CliError::failed(format!(
                "connector download failed: {}",
                pinvou3_lib::platform::redact_url_credentials_in_text(&error.to_string())
            ))
        })?;
    if !response.status().is_success() {
        return Err(CliError::failed(format!(
            "connector download failed with HTTP {}",
            response.status()
        )));
    }
    let part = destination.with_extension("part");
    let mut reader = response.take(MAX_ARCHIVE_BYTES + 1);
    // A hard kill (SIGKILL, power loss, OOM) mid-download leaves the `.part`
    // behind — none of the handled error paths below run — and `create_new`
    // would then fail with `AlreadyExists` on every future run of every
    // candidate, wedging the install behind a user-hunted stale file. The
    // GUI's mirror pre-cleans for exactly this reason
    // (`native_installer.rs`: "a leftover ... would break the 'any candidate
    // failure cleans up the staging file' semantics"). Removing the entry
    // first is safe against the symlink plant the `create_new` below guards:
    // `remove_file` unlinks the link itself, never its target, and the
    // exclusive create still refuses any entry this call did not remove.
    // Best-effort by design (`let _ =`): a planted directory at the path
    // fails `remove_file`, and the exclusive create then fails loudly with
    // the path named — the safe direction.
    let _ = std::fs::remove_file(&part);
    // `create_new`, not `create`: `File::create` follows a symlink
    // pre-planted at the fully predictable `.part` name and would truncate
    // its target, then publish the renamed symlink — the exclusive
    // reservation the voice downloader's `.part` already uses. 0600 at
    // create on unix, matching the same convention (the mode must be set on
    // the SAME open, not after).
    let mut open_options = std::fs::OpenOptions::new();
    open_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_options.mode(0o600);
    }
    let mut file = open_options.open(&part).map_err(|error| {
        CliError::failed(format!(
            "cannot create archive file {}: {error}",
            part.display()
        ))
    })?;
    let copied = match std::io::copy(&mut reader, &mut file) {
        Ok(copied) => copied,
        Err(error) => {
            let _ = std::fs::remove_file(&part);
            return Err(CliError::failed(format!(
                "connector download failed: {error}"
            )));
        }
    };
    if copied > MAX_ARCHIVE_BYTES {
        let _ = std::fs::remove_file(&part);
        return Err(CliError::failed("connector archive exceeds the size cap"));
    }
    // Flush the `.part` before the publish rename, matching the GUI's
    // `download_verified` (native_installer.rs syncs the downloaded archive):
    // a crash between rename and flush could otherwise publish a torn
    // archive that the hash gate only heals on the NEXT ensure-cli run,
    // while `resolve_vendor_cli` (a plain is_file check, no hash) keeps
    // resolving and spawning it (round-39 review).
    if let Err(error) = file.sync_all() {
        let _ = std::fs::remove_file(&part);
        return Err(CliError::failed(format!(
            "cannot flush the downloaded archive: {error}"
        )));
    }
    drop(file);
    if let Err(error) = std::fs::rename(&part, destination) {
        let _ = std::fs::remove_file(&part);
        return Err(CliError::failed(format!(
            "cannot finish the archive download: {error}"
        )));
    }
    Ok(())
}

/// Extract one archive member by exact file name using the system `tar`
/// (bsdtar also reads zip, matching the GUI's tar.gz/zip split).
/// The tar lanes are bounded like every other vendor spawn: process group,
/// deadline, tree-kill, and a capped listing. (The archive is sha256-pinned
/// against the reviewed lock table before this runs, so these bounds are
/// belt-and-braces — but an unbounded, deadline-free spawn is exactly the
/// drift the vendor-spawn consolidation exists to prevent.)
const TAR_TIMEOUT: Duration = Duration::from_secs(120);
const TAR_LIST_CAP: u64 = 8 * 1024 * 1024;
/// How long the tar lanes wait for their drain threads to finish after the
/// child is reaped — the same grace `run_cli_bounded` gives its drains. The
/// kill closes tar's pipe ends, but a descendant that escaped the group
/// could still hold stdout open, so collecting the drain must stay bounded.
const TAR_DRAIN_GRACE: Duration = Duration::from_secs(5);
/// Hard bound on the UNCOMPRESSED member, mirroring
/// `native_installer::MAX_BINARY_BYTES` (the GUI reads the member through
/// `read_limited(&mut entry, MAX_BINARY_BYTES)`). `MAX_ARCHIVE_BYTES` bounds
/// only the download, so without this a pinned-looking archive whose
/// compressed size fits could still inflate without limit on extraction.
/// Defence in depth: the archive's SHA-256 is verified against the
/// compiled-in lock table before any of this runs.
const MAX_MEMBER_BYTES: u64 = 128 * 1024 * 1024;

/// Mirror of the safety half of `native_installer::normalized_path_eq`: the
/// GUI matches members by exact normalized path and maps anything that is
/// not a plain name component (`..`, a root, a Windows drive prefix) to
/// `<unsafe>`, which can never equal the expected name. The CLI matches by
/// file name inside a nested layout, so the same rejection is applied
/// explicitly — a member path that walks upwards must never be handed to
/// `tar` as an extraction target.
///
/// Windows-style separators deserve their own rule on non-Windows hosts:
/// `Path::components` on unix treats `C:\Windows` as ONE Normal component
/// (backslash is not a separator there), so the components check alone
/// would pass a Windows-shaped traversal through. Refuse any member
/// carrying a backslash or a drive-letter prefix outright — connector
/// archives never use either form (their members are unix-style paths or
/// bare file names), so nothing legitimate is excluded.
fn member_path_is_safe(entry: &str) -> bool {
    if entry.is_empty() || entry.contains('\\') {
        return false;
    }
    Path::new(entry)
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// Round-42 review: resolve `tar` explicitly on Windows. The locked
/// Windows connector payloads are `.zip` archives, extractable only by a
/// bsdtar — `C:\Windows\System32\tar.exe`. Resolving the bare name
/// through PATH lets GNU tar (MSYS2/Git-for-Windows users) win, which
/// cannot read zip at all, so `connectors ensure-cli` failed where the
/// GUI (zip crate) succeeds. Off-Windows the behavior is unchanged: the
/// name resolves through PATH as before.
fn tar_program() -> std::process::Command {
    #[cfg(target_os = "windows")]
    {
        let system_tar = std::path::Path::new(r"C:\Windows\System32\tar.exe");
        if system_tar.is_file() {
            return Command::new(system_tar);
        }
    }
    Command::new("tar")
}

/// The one choreography both [`extract_member`] tar lanes run over their
/// fully-argued child: piped-stdio posture, supervised spawn, RAII
/// [`GroupGuard`](crate::support::supervise::GroupGuard), a capped drain
/// thread, the bounded [`wait_or_kill`], the paired release, and a bounded
/// collection of the kept bytes. `spawn_context` names the lane in the
/// spawn error ("list archive" / "extract archive"); `phase` names it in
/// the wait errors ("listing the connector archive" / "extracting the
/// connector archive"); `cap` is the drain thread's keep bound (the
/// extraction lane passes one byte past [`MAX_MEMBER_BYTES`] so an
/// over-size member stays detectable).
fn tar_capture(
    mut cmd: Command,
    spawn_context: &str,
    phase: &str,
    cap: u64,
) -> Result<Vec<u8>, CliError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::support::set_process_group(&mut cmd);
    // Short-lived and piped, but the same bracket discipline as every other
    // vendor child: until it is reaped, a terminal SIGINT takes the group
    // down with the CLI, and `spawn_supervised` closes the spawn→register
    // window (see `run_cli_bounded`).
    let mut child = crate::support::supervise::spawn_supervised(&mut cmd)
        .map_err(|error| CliError::failed(format!("cannot {spawn_context} with tar: {error}")))?;
    // RAII bracket (see `run_cli_bounded`): the drain-thread spawn below
    // sits between the supervised spawn and the paired forget.
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    // The output is drained on a thread and the BOUNDED WAIT drives the
    // lane, the same order `run_cli_bounded` uses. In the previous order
    // (blocking read, then wait) a tar that produced under the cap and
    // stalled without exiting or closing stdout would block the read
    // forever and the deadline would never be reached. Here a stall is
    // bounded by `wait_or_kill`: the kill closes the pipe and ends the
    // read. Past the cap the drainer keeps reading and discarding so tar
    // can never block on a full pipe and be misreported as timed out.
    let bytes_thread = {
        let mut stdout = child.stdout.take().expect("tar stdout is piped");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut stdout).take(cap).read_to_end(&mut bytes);
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
            let _ = tx.send(bytes);
        });
        rx
    };
    let waited = wait_or_kill(&mut child, phase);
    // Paired on every exit including the `?` arms of `waited` below: the
    // child is reaped or dead by now, so leaving the pgid registered would
    // only invite the recycled-pid kill.
    group.release();
    waited?;
    // Bounded collection instead of an unbounded `join`: a pipe-inheriting
    // descendant that escaped the group can hold stdout open past the reap,
    // and the sibling drains (`run_cli_bounded`) answer exactly that with a
    // grace + default rather than hanging the CLI.
    Ok(bytes_thread
        .recv_timeout(TAR_DRAIN_GRACE)
        .unwrap_or_default())
}

fn extract_member(archive: &Path, member: &str, target: &Path) -> Result<(), CliError> {
    // `--` ends option parsing on every tar the CLI runs on (bsdtar and GNU
    // tar alike): without it, a member name that begins with a dash would be
    // parsed as tar options. The wanted name comes from the listing and the
    // archive path from a staging name the CLI itself built, but the
    // convention is enforced unconditionally so the lane cannot depend on
    // those two facts — `-xOf` is the one flag-taking-operand form where a
    // misplaced `--` changes the parse (`-xOf -- archive member` opens an
    // archive named "--"), so it is placed as a separator after the archive
    // operand in both child constructions (see
    // `tar_children_carry_the_operand_separator_after_the_archive`).
    let mut list = tar_program();
    list.arg("-tf").arg(archive).arg("--");
    let listing_bytes = tar_capture(
        list,
        "list archive",
        "listing the connector archive",
        TAR_LIST_CAP,
    )?;
    let listing = String::from_utf8_lossy(&listing_bytes).into_owned();
    let entry = listing
        .lines()
        .map(str::trim)
        // A traversal-shaped member is skipped, not merely unselected: the
        // wanted file name could otherwise be reached through `../../..`.
        .filter(|entry| member_path_is_safe(entry))
        .find(|entry| {
            Path::new(entry)
                .file_name()
                .map(|name| name.to_string_lossy() == member)
                .unwrap_or(false)
        })
        .ok_or_else(|| CliError::failed(format!("connector archive does not contain {member}")))?;
    // `-O` streams the member to stdout instead of letting tar write it, so
    // the uncompressed bytes pass through a hard cap on the way to disk —
    // the CLI's equivalent of the GUI's `read_limited(&mut entry,
    // MAX_BINARY_BYTES)`. It also means tar never creates paths itself, so
    // the member name cannot steer where the file lands: the caller's
    // `target` dir and the requested `member` name do.
    let mut extract = tar_program();
    extract.arg("-xOf").arg(archive).arg("--").arg(entry);
    // The extraction lane keeps ONE BYTE PAST the cap (`MAX_MEMBER_BYTES +
    // 1`) so an over-size member is detectable rather than silently
    // truncated into a hash mismatch; everything after it is drained and
    // discarded (`tar_capture`'s drainer holds the wait-first discipline
    // both lanes share).
    let bytes = tar_capture(
        extract,
        "extract archive",
        "extracting the connector archive",
        MAX_MEMBER_BYTES + 1,
    )?;
    if bytes.len() as u64 > MAX_MEMBER_BYTES {
        // tar already exited (the wait above reaped it after it wrote
        // itself out past the kept cap), so only the verdict is left to
        // report — with the specific reason instead of tar's generic
        // EPIPE failure.
        return Err(CliError::failed(format!(
            "connector archive member {member} exceeds the {MAX_MEMBER_BYTES}-byte uncompressed \
             size cap"
        )));
    }
    std::fs::write(target.join(member), &bytes).map_err(|error| {
        CliError::failed(format!(
            "cannot write the extracted connector binary: {error}"
        ))
    })?;
    Ok(())
}

/// Bounded wait for a spawned child: on expiry the process group is killed
/// (the child is verifiably still alive, so no reaped-pid hazard) and the
/// caller gets an error naming the phase. A wait ERROR also kills: the
/// child's fate is unknown — it may still be running — and the caller's
/// paired forget would otherwise release a live group from the interrupt
/// registry (the same convention as `run_cli_bounded` and the npm-install
/// lane). The kill closes the child's pipe write ends, so the caller's
/// drainer threads reach EOF instead of lingering.
fn wait_or_kill(child: &mut std::process::Child, phase: &str) -> Result<(), CliError> {
    match child.wait_timeout(TAR_TIMEOUT) {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(_)) => Err(CliError::failed(format!("cannot run tar: {phase} failed"))),
        Ok(None) => {
            crate::support::kill_process_tree(child);
            Err(CliError::failed(format!(
                "cannot run tar: timed out {phase}"
            )))
        }
        Err(error) => {
            crate::support::kill_process_tree(child);
            Err(CliError::failed(format!("cannot run tar: {error}")))
        }
    }
}

// ─────────────────────────────── connect ───────────────────────────────

/// Headless connect flows. The GUI spawns the same commands in background
/// threads and drives the UI through `<id>:qr` / `<id>:connected` events;
/// the CLI runs them in the foreground, prints the login URL(s) (no QR
/// image render — spec: GUI-bound), and polls the connected predicate until
/// success or `--timeout`.
/// Both halves the GUI performs the moment a connection lands, so the CLI
/// must not stop at the first:
/// - the bundle-store mirror write (`bundle_store_on_connected`) — both
///   surfaces' connect flows call it inline;
/// - the connect consent write (feat/connector-connect-grants-enable). The
///   GUI runs it through the
///   `*_apply_skills` command the frontend invokes right after `connected`
///   fires (`ToolStoreView.jsx` calls `cfg.commands.applySkills` on the
///   connect-completion handler), whose `show` branch records the connect
///   ENABLE grant (`skill_gate.rs::apply_skills_command` →
///   `deny_first_register_connector`, fail-closed). The CLI drives the SAME
///   gated entry here (round-2 review: the bare grant skipped the
///   owner-claim refusal and the ledger gate). The connect gesture is
///   itself the consent, so a freshly connected connector lands ENABLED in
///   every DenyAll scope on BOTH surfaces (a stale default-off row is a
///   previous verdict the fresh gesture overrides; a LEDGER-backed
///   toggle-off stays — the ledger gate preserves it, so reconnecting
///   cannot revert an explicit disable on either surface). The CLI's former
///   install-semantics write here (`sync_deny_all_scopes_after_install`)
///   diverged from that twice over: a fresh CLI connection stayed OFF in
///   code sessions where a GUI connect had it ON, and the CLI-written
///   sync-ledger entry permanently suppressed the GUI's own connect grant
///   (`deny_first_register_connector`'s ledger gate short-circuits on it).
///
/// `Ok(true)` = THIS connect recorded the consent grant; `Ok(false)` = the
/// gates declined (a recorded consent, or `consent_show == false` — the
/// legacy `<id>_disabled` marker: round-2 review — the GUI's gate computes
/// `show = !legacy_marker && probe`, so a marker-present CLI connect must
/// decline the same way instead of granting over a disable the app's own
/// gate would honor; `enable` is the one path that clears the marker),
/// surfaced as `consent_granted` in the connect JSON.
fn finish_connect_side_effects(spec: &VendorSpec, consent_show: bool) -> Result<bool, CliError> {
    bundle_store_on_connected(spec.id);
    // GUI parity (round-18 finding 2; grant semantics since
    // feat/connector-connect-grants-enable): the desktop connect flow ends
    // in the `<id>_apply_skills` follow-up, whose `apply_skills_command`
    // (features/connectors/skill_gate.rs) records the connect ENABLE grant
    // through `deny_first_register_connector` — the exact gated entry this
    // CLI write now drives too (round-2 review BLOCKER fix: same
    // owner-claim refusal, same ledger gate, so a claimant state refuses
    // here like on the GUI and a reconnect can never revert a ledger-backed
    // disable) —
    // 「连接动作本身就是同意：连接成功即授予启用」— so a freshly connected
    // connector lands ENABLED in every DenyAll scope (stale default-off
    // rows lifted, `connect_granted` + the sync-ledger pairs written so the
    // startup refresh never re-denies). CLI and GUI agree: connect =
    // consent = enabled. The GUI fails visibly on a failed consent write
    // (the deny-first contract: nothing materializes); the CLI mirrors that
    // instead of reporting a connection whose consent never landed — the
    // scope layer logs nothing on write failure, so the error carries the
    // reason.
    let outcome = sync_consent_after_connect(spec.id, consent_show)?;
    // Round-7 review P2, generalized by the round-12 review (P2 + P3): the
    // gate write here is this connect's ONLY consent write, so ITS outcome is
    // the completion's whole claim set (no tail — `None`) via
    // `complete_connect_grant`. Three shapes reach it: a fresh own grant is
    // FINALIZED (its token cleared while it stands — the round-12 P3; the
    // CLI's fresh completion used to skip the commit entirely, leaving its
    // token indistinguishable from an in-flight owner's); a declined write
    // over standing consent — the relied token EMPTY included, i.e. already-
    // committed tokenless consent — is committed/validated (the round-12 P2:
    // the old empty-token short-circuit reported success while a newer
    // owner's still-armed compensating revoke stood behind it); a write that
    // neither granted nor relied (`show == false`) stood on nothing —
    // `NotRelied`, nothing to secure. REQUIRED (rounds 8 and 11): a grant
    // that is GONE by completion time, or one that now stands under a newer
    // PENDING token (that operation's compensation is still armed and can
    // still strip this connect's consent), fails the connect instead of
    // reporting a connection whose consent computes (or can be computed) OFF.
    use pinvou3_lib::features::marketplace::ReliedGrantCommit;
    match pinvou3_lib::features::marketplace::complete_connect_grant(spec.id, &outcome, None) {
        Ok(ReliedGrantCommit::NotRelied | ReliedGrantCommit::Committed) => {}
        Ok(ReliedGrantCommit::Superseded) => note!(
            "pinvou: connectors connect: the relied-upon connect grant was replaced by a newer owner's committed consent; leaving it untouched"
        ),
        Ok(ReliedGrantCommit::ReplacementPending) => {
            return Err(CliError::failed(format!(
                "pinvou: connectors connect: {} — the completed connect's consent is not secured; reconnect to retry",
                pinvou3_lib::features::marketplace::RELIED_GRANT_REPLACEMENT_PENDING_CAUSE
            )));
        }
        Ok(ReliedGrantCommit::GrantLost) => {
            return Err(CliError::failed(format!(
                "pinvou: connectors connect: {} — the completed connect's consent is gone; reconnect to retry",
                pinvou3_lib::features::marketplace::RELIED_GRANT_LOST_CAUSE
            )));
        }
        Err(error) => {
            return Err(CliError::failed(format!(
                "pinvou: connectors connect: committing the relied-upon connect grant failed: {error}"
            )));
        }
    }
    Ok(outcome.granted)
}

fn connect(kind: ConnectorKind, timeout: u64, output: OutputMode) -> Result<CliOutcome, CliError> {
    let spec = kind.spec();
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut notes: Vec<String> = Vec::new();
    // Whether THIS connect's consent write landed the grant (the gates can
    // decline — a recorded consent or a hidden connector — leaving the
    // standing verdict in place). Surfaced in the JSON so scripts can tell a
    // fresh grant from a declined one without a follow-up `status` call.
    // Definite assignment: each vendor arm's only non-return path records
    // the consent outcome (or errors) before the JSON below reads it.
    let consent_granted;
    // Bounded, redacted tail of what the vendor CLI itself printed. Its
    // stdout/stderr are piped (the drainer needs them to find the login
    // link), so without this the user never sees the vendor's own failure
    // reason — the commonest dingtalk onboarding blocker ("CLI data access
    // is not enabled") arrives as one such line and is otherwise dropped on
    // the floor. Deliberately NOT streamed live: the link and the QR path
    // are the only things worth interrupting the terminal for, and a chatty
    // vendor CLI would bury them. It is attached to failure messages only.
    let mut tail: Vec<String> = Vec::new();
    match kind {
        ConnectorKind::Feishu => {
            // Phase 1 (register app): `config init --new` until exit. The
            // register link is printed and noted live by
            // `spawn_and_capture_url` while the vendor CLI runs.
            let (_url, _user_code, status_ok) = spawn_and_capture_url(
                spec,
                &["config", "init", "--new"],
                &mut notes,
                &mut tail,
                deadline,
                None,
            )?;
            if !status_ok {
                return Err(CliError::failed(format!(
                    "feishu app registration did not complete (cancelled or timed out){}",
                    connect_failure_suffix(spec, &notes, &tail)
                )));
            }
            // Phase 2 (authorize user): device-code login + polling.
            let (ok, stdout, stderr) = run_cli_bounded(
                spec,
                &["auth", "login", "--no-wait", "--json", "--recommend"],
                deadline,
            )?;
            if !ok {
                // Round-40 review: phase 1 and the timeout paths attach the
                // captured vendor output; this arm dropped it, so a failed
                // authorize left the user with no vendor reason at all.
                return Err(CliError::failed(format!(
                    "feishu auth login did not return a link{}",
                    connect_failure_suffix(spec, &notes, &tail)
                )));
            }
            let payload = parse_json(&stdout).or_else(|| parse_json(&stderr));
            // The vendor's field naming drifted across releases, so each
            // value is probed under both spellings in first-match order.
            let first_str = |keys: &[&str]| {
                keys.iter()
                    .find_map(|key| {
                        payload
                            .as_ref()
                            .and_then(|p| p.get(*key))
                            .and_then(Value::as_str)
                    })
                    .map(str::to_owned)
            };
            let url = first_str(&[
                "verification_uri_complete",
                "verification_url",
                "verificationUrl",
                "url",
            ])
            .ok_or_else(|| CliError::failed("feishu auth login did not return a link"))?;
            let device_code = first_str(&["device_code", "deviceCode"]).ok_or_else(|| {
                CliError::failed("feishu auth login did not return a device code")
            })?;
            // Vendor-controlled URL into human output: same collapse as the
            // login link and version cells.
            let printable = crate::support::collapse_control_characters(&url);
            notes.push(format!("authorize-url: {printable}"));
            note!("lark-cli authorize-url: {printable}");
            loop {
                if Instant::now() >= deadline {
                    return Err(CliError::failed(format!(
                        "feishu authorization timed out before the scan completed{}",
                        connect_failure_suffix(spec, &notes, &tail)
                    )));
                }
                std::thread::sleep(Duration::from_secs(3));
                // This call may block until completion or return pending;
                // readiness is judged by the auth status probe either way.
                // Bounded so a hung vendor CLI cannot outlive the deadline.
                let _ = run_cli_bounded(
                    spec,
                    &["auth", "login", "--device-code", &device_code, "--json"],
                    deadline,
                );
                // A probe error counts as not-connected, exactly like the
                // GUI's poll folds `run_probe` errors to false (feishu.rs
                // `is_user_ready`): a spawn failure or probe timeout must
                // not abort the connect after a successful login — the next
                // tick retries and the loop deadline still bounds the wait.
                if cli_connected_bounded(kind, deadline) {
                    consent_granted =
                        finish_connect_side_effects(spec, !legacy_disabled_marker(kind))?;
                    break;
                }
            }
        }
        ConnectorKind::Wecom => {
            let qr_dir = std::env::temp_dir().join(format!(
                "pinvou-cli-wecom-qr-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            // The QR encodes a one-scan login grant (credential-equivalent),
            // so the directory is created owner-only from the start (no
            // world-readable window between create and tighten) and a failed
            // tightening is an error, not a silent downgrade: writing the
            // grant into a directory the chmod could not secure would defeat
            // the whole measure.
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&qr_dir)
                    .map_err(|error| {
                        CliError::failed(format!("cannot create the scan QR temp dir: {error}"))
                    })?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(&qr_dir).map_err(|error| {
                CliError::failed(format!("cannot create the scan QR temp dir: {error}"))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&qr_dir, std::fs::Permissions::from_mode(0o700)).map_err(
                    |error| {
                        CliError::failed(format!(
                            "cannot tighten the scan QR temp dir to owner-only: {error}"
                        ))
                    },
                )?;
            }
            // The vendor CLI writes the relative `qr.png` next to its cwd; the
            // GUI redirects it into a temp dir the same way (`wecom.rs` sets
            // `current_dir`), so the user's working directory stays clean.
            let flow = spawn_and_capture_url(
                spec,
                &[
                    "auth",
                    "init",
                    "--noninteractive",
                    "--no-browser",
                    "--output-qrcode",
                    "qr.png",
                ],
                &mut notes,
                &mut tail,
                deadline,
                Some(&qr_dir),
            );
            // The stdout URL is the landing page (which asks for another
            // scan); the live `scan-qr-file` note from
            // `spawn_and_capture_url` points at the PNG that authorizes in
            // one scan. On failure the QR dir is deliberately KEPT: the
            // error's captured notes point at the PNG, and deleting it
            // before returning would erase the one artifact the user can
            // still act on.
            let outcome = flow.and_then(|(_url, _user_code, _status_ok)| {
                // Judge by the auth probe alone like the GUI (`wecom.rs`
                // binds the child exit status to `_`): a wecom-cli that
                // authorizes successfully but exits non-zero connects in
                // the GUI and must not fail here. A probe error also folds
                // to not-connected (the GUI's `is_ready` fold), so a probe
                // hiccup reports the honest "did not complete" verdict
                // below instead of surfacing the probe's own error as the
                // connect failure.
                if !cli_connected_bounded(kind, deadline) {
                    return Err(CliError::failed(format!(
                        "wecom authorization did not complete (cancelled or timed out){}",
                        connect_failure_suffix(spec, &notes, &tail)
                    )));
                }
                Ok(())
            });
            if let Err(error) = outcome {
                // Kept on authorization failure: the notes point at the QR
                // PNG the user can still scan. A spawn/capture failure
                // produced no artifact — an empty dir would litter $TMPDIR
                // forever, so clean it up.
                if !qr_dir.join("qr.png").is_file() {
                    let _ = std::fs::remove_dir_all(&qr_dir);
                }
                return Err(error);
            }
            consent_granted = finish_connect_side_effects(spec, !legacy_disabled_marker(kind))
                .inspect_err(|_| {
                    // The login itself succeeded, so the one-scan grant already
                    // took effect and the QR note promises removal once it does:
                    // a failed post-login store sync must not leave the
                    // credential-equivalent PNG behind.
                    let _ = std::fs::remove_dir_all(&qr_dir);
                })?;
            let _ = std::fs::remove_dir_all(&qr_dir);
        }
        ConnectorKind::Dingtalk | ConnectorKind::Tmeet => {
            let args: &[&str] = if spec.id == "dingtalk" {
                &["auth", "login", "--device"]
            } else {
                &["auth", "login", "--no-browser"]
            };
            let (url, user_code, _status_ok) =
                spawn_and_capture_url(spec, args, &mut notes, &mut tail, deadline, None)?;
            if let Some(url) = compose_user_code(url.as_deref(), user_code.as_deref()) {
                // Same collapse as the feishu lane: the URL is vendor output
                // and reaches the terminal through the notes.
                notes.push(format!(
                    "authorize-url: {}",
                    crate::support::collapse_control_characters(&url)
                ));
            }
            // Mirror the GUI's exit handling: judge by the auth probe alone —
            // a CLI that authorizes successfully but exits non-zero connects
            // there and must connect here too, while an exit-0 logout that
            // never authenticated must fail instead of passing. Vendor
            // output was piped (not shown), so the error carries the login
            // material captured so far instead of pointing at a terminal
            // that never saw it. This single probe after exit is the whole
            // wait — the vendor CLI itself blocks until authorization (or
            // its own timeout), and the spawn deadline above already bounds
            // the process.
            // The GUI polls `wait_logged_in` for up to 5 s after the child
            // exits because `tmeet auth status` can lag credential
            // persistence at process exit; mirror that so a successful login
            // is not misreported as a failure.
            let mut connected = cli_connected_bounded(kind, deadline);
            let grace_started = std::time::Instant::now();
            while !connected && grace_started.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(200));
                connected = cli_connected_bounded(kind, deadline);
            }
            if !connected {
                return Err(CliError::failed(format!(
                    "{} login exited before authorization completed{}",
                    spec.display_name,
                    connect_failure_suffix(spec, &notes, &tail)
                )));
            }
            consent_granted = finish_connect_side_effects(spec, !legacy_disabled_marker(kind))?;
        }
    }
    notes.push(format!("{} connected", spec.id));
    // The connect consent write (the ENABLE grant) ran inside
    // `finish_connect_side_effects` on each vendor arm — running it twice
    // per connect only doubled the last-writer-wins window against a
    // concurrently persisting desktop app, so it lives in exactly one place.
    let value = json!({
        "ok": true,
        "id": spec.id,
        "connected": true,
        "consent_granted": consent_granted,
        "notes": notes,
    });
    Ok(success(render(output, notes.join("\n"), &value)))
}

/// Spawns a long-running login command, captures the first authorization URL
/// from its output (auth-domain filtered, mirror of `drain_for_url` /
/// `CliCtx::extract_url`), waits for exit within `deadline` and returns
/// `(url, user_code, status_ok)`: the captured URL, the separately drained
/// user code (dingtalk prints it on its own line and the caller composes it
/// into the login URL), and whether the child exited successfully. stdin is
/// nulled like the GUI flows; `work_dir` keeps relative scratch output
/// (wecom's `qr.png`) out of the user's cwd.
fn spawn_and_capture_url(
    spec: &VendorSpec,
    args: &[&str],
    notes: &mut Vec<String>,
    tail: &mut Vec<String>,
    deadline: Instant,
    work_dir: Option<&Path>,
) -> Result<(Option<String>, Option<String>, bool), CliError> {
    let mut cmd = spawn_vendor_command(spec, args, work_dir)?;
    // RAII around the login child: see [`LoginChildGuard`]. `connect` blocks
    // for up to five minutes here waiting for a human to scan, and every
    // error path below (plus a panic unwind) would otherwise leave the
    // vendor CLI and its node/shell descendants running unreaped in their
    // own process group.
    // `spawn_supervised` registers the group with the interrupt signals
    // blocked across the spawn, so an interrupt cannot land in the gap
    // between a bare spawn and the bracket taking effect.
    let mut guard = LoginChildGuard::new(
        crate::support::supervise::spawn_supervised(&mut cmd).map_err(|error| {
            CliError::failed(format!(
                "{} failed to start: {error} (install the connector CLI first: pinvou connectors \
                 ensure-cli {})",
                spec.cli_bin, spec.id
            ))
        })?,
    );
    // Two rendezvous slots: first auth-domain URL and first user code.
    // Vendor CLIs that never print a separate code line (feishu phase 1,
    // wecom, tmeet, dws) must not burn the whole `login_url_wait_secs`
    // window after the link is already in hand, so the wait ends at the
    // first URL for them — like the GUI loops (feishu.rs takes a single
    // `recv_timeout`, tmeet.rs `break`s on the first auth line). dingtalk
    // is the exception: its login page needs the `user_code` the vendor
    // prints on a separate line, and the GUI loop keeps draining after the
    // bare URL (`dingtalk.rs` stashes `plain_url` and returns only once
    // both halves are in hand). For dingtalk the CLI therefore keeps
    // draining for a short grace after a bare URL — long enough for the
    // code line that follows the link in practice, while a CLI that
    // already exited (no code is coming) falls through immediately via
    // the `Disconnected` branch instead of waiting the window out.
    // Whatever code has arrived is composed into the URL by the caller
    // (`compose_user_code`) because the login page asks for a code the
    // raw URL does not carry.
    let (tx, rx) = mpsc::channel::<LoginStreamEvent>();
    if let Some(stdout) = guard.child.stdout.take() {
        drain_for_url(spec, stdout, tx.clone());
    }
    if let Some(stderr) = guard.child.stderr.take() {
        drain_for_url(spec, stderr, tx.clone());
    }
    drop(tx);
    // Bounded tail of the vendor's own output, mirroring the GUI's 32-entry
    // ring buffer (`tmeet.rs::remember_auth_line`). Dropping the oldest line
    // keeps the newest ones — the failure reason is at the end.
    let mut remember = |line: String| {
        if tail.len() >= VENDOR_LOG_TAIL_LINES {
            tail.remove(0);
        }
        tail.push(line);
    };
    // The 1 s floor applies only while budget remains: a spent deadline must
    // not buy an extra second past it.
    let remaining = deadline.saturating_duration_since(Instant::now());
    let url_wait = if remaining.is_zero() {
        Duration::ZERO
    } else {
        // The 1 s floor applies only while the remaining budget can afford
        // it: a sub-second remainder must not be rounded UP past the
        // connect deadline. (The trailing `.min(remaining)` the chain used
        // to carry was redundant: `.max(1s).min(remaining)` already pins
        // the result at or under `remaining` in every branch.)
        Duration::from_secs(spec.login_url_wait_secs)
            .max(Duration::from_secs(1))
            .min(remaining)
    };
    let mut url: Option<String> = None;
    let mut user_code: Option<String> = None;
    let needs_code_line = spec.id == "dingtalk";
    // Once a bare URL is in hand, the code line — when the vendor emits one
    // — follows within moments of the same login initiation, so a short
    // grace (the qr.png precedent) suffices; the full window stays reserved
    // for capturing the URL itself.
    let code_line_grace = Duration::from_secs(10);
    let mut code_line_deadline: Option<Instant> = None;
    // wecom writes the one-scan `qr.png` around the time it prints the
    // landing-page URL. Poll it on the same tick as the login events: the
    // path is the actionable artifact and must be visible while the login
    // process runs, not 40s later when the URL window expires.
    let qr_png = work_dir.map(|dir| dir.join("qr.png"));
    let mut qr_announced = false;
    let deadline_wait = Instant::now() + url_wait;
    while url.is_none() || code_line_deadline.is_some() {
        let wait_until = code_line_deadline.unwrap_or(deadline_wait);
        let remaining = wait_until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Some(qr) = &qr_png
            && !qr_announced
        {
            qr_announced = announce_wecom_qr(qr, notes);
        }
        match rx.recv_timeout(Duration::from_millis(200).min(remaining)) {
            Ok(LoginStreamEvent::Url(found)) => {
                // The vendor CLI stays alive until the user authorizes, so
                // this is the only moment the link is actionable — surface
                // it immediately (stderr keeps `--output json` stdout
                // single-line) and record it for the final summary and any
                // later error. The printed/recorded form is control-char
                // collapsed like every other human cell; the event keeps
                // the raw capture for the `user_code=` logic below.
                let printable = crate::support::collapse_control_characters(&found);
                note!("{} login link: {printable}", spec.cli_bin);
                notes.push(format!("login link: {printable}"));
                let carries_code = found.contains("user_code=");
                url = Some(found);
                if needs_code_line && !carries_code && user_code.is_none() {
                    code_line_deadline = Some(
                        Instant::now()
                            + code_line_grace
                                .min(deadline_wait.saturating_duration_since(Instant::now())),
                    );
                }
            }
            Ok(LoginStreamEvent::Code(code)) => {
                note!("{} user code: {code}", spec.cli_bin);
                notes.push(format!("user code: {code}"));
                user_code = Some(code);
            }
            Ok(LoginStreamEvent::Log(line)) => {
                remember(line);
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let url_complete = url
            .as_deref()
            .is_some_and(|found| found.contains("user_code="));
        if url.is_some() && (!needs_code_line || url_complete || user_code.is_some()) {
            break;
        }
    }
    if let Some(qr) = &qr_png
        && !qr_announced
    {
        // Breaking on the first URL can win the race against the vendor
        // writing `qr.png` (the GUI polls the PNG for up to 6s after the
        // URL — `wecom.rs::poll_qr_png`); give the file the same short
        // grace window, capped by the connect budget, so the one-scan
        // note is not lost.
        let qr_deadline = (Instant::now() + Duration::from_secs(6)).min(deadline);
        while !qr.is_file() && Instant::now() < qr_deadline {
            std::thread::sleep(Duration::from_millis(150));
        }
        announce_wecom_qr(qr, notes);
    }
    if url.is_none() {
        // The remedy is already known when the URL window lapses — a
        // headless user staring at a silent terminal for the rest of the
        // connect budget gets the diagnosis live (the GUI errors outright
        // at its per-connector 40-60s window); the wait itself stays, since
        // a late link is still worth capturing.
        let note = format!(
            "no login link within {url_wait:?} (check network / proxy); still waiting for the CLI to exit"
        );
        note!("{note}");
        notes.push(note);
    } else if needs_code_line
        && user_code.is_none()
        && !url
            .as_deref()
            .is_some_and(|found| found.contains("user_code="))
    {
        notes.push(
            "no separate user code line arrived; the dingtalk login page asks for a code the \
             CLI never printed, so the link alone cannot complete the login"
                .to_string(),
        );
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let wait = guard.child.wait_timeout(remaining);
    // Whatever the drain threads produced after the loop above stopped
    // reading (it breaks at the first URL) is still queued; absorb it
    // non-blockingly before the verdict is formatted, so the failure message
    // carries the vendor's last words and not just its first. The drains are
    // byte-capped (`LOGIN_DRAIN_CAP_BYTES`) and each event kind carries its
    // own count budget (`drain_for_url`), so the queue is bounded too.
    for event in rx.try_iter() {
        match event {
            // The queue after the loop still carries events the loop never
            // consumed: a `Code` (or `Url`) queued in the final tick before
            // the break is the vendor's real pairing material — dropping it
            // composes a URL without its code, the one-way-code-drop class
            // the round-24/25 fixes closed on the forward path.
            LoginStreamEvent::Code(code) => {
                if user_code.is_none() {
                    note!("{} user code: {code}", spec.cli_bin);
                    notes.push(format!("user code: {code}"));
                    user_code = Some(code);
                }
            }
            LoginStreamEvent::Url(found) => {
                if url.is_none() {
                    url = Some(found);
                }
            }
            LoginStreamEvent::Log(line) => remember(line),
        }
    }
    let status = match wait {
        Ok(Some(status)) => {
            // `wait_timeout` reaped the child; killing its process group now
            // could hit a reused pid, so the guard is disarmed without a
            // kill (the same hazard `run_cli_bounded` documents).
            guard.disarm();
            status
        }
        Ok(None) => {
            // Still alive and verifiably unreaped: kill the group, then
            // disarm so Drop does not repeat it.
            guard.kill_and_disarm();
            return Err(CliError::failed(format!(
                "{} login timed out (connect budget exhausted; retry with a larger --timeout){}",
                spec.cli_bin,
                connect_failure_suffix(spec, notes.as_slice(), tail.as_slice()),
            )));
        }
        Err(error) => {
            // The child's fate is unknown, so the guard stays armed and kills
            // the group on the way out.
            return Err(CliError::failed(format!(
                "waiting for {} failed: {error}{}",
                spec.cli_bin,
                vendor_output_tail(spec, tail.as_slice())
            )));
        }
    };
    Ok((url, user_code, status.success()))
}

/// Bounded tail of the vendor CLI's own output kept for failure messages,
/// mirroring the 32-entry ring buffer the GUI keeps per login
/// (`tmeet.rs::remember_auth_line`, `dingtalk.rs`).
const VENDOR_LOG_TAIL_LINES: usize = 32;

/// RAII around a spawned vendor login child. `connect` can sit in
/// `wait_timeout` for the full `--timeout` budget (5 minutes by default)
/// while a human scans a QR code, and the child was put in its own process
/// group by `set_process_group` — so nothing else reaps it. Before this
/// guard, `kill_process_tree` was reached only on the deadline branch, and
/// every other early return (a wait error, `?` on a helper, a panic unwind)
/// orphaned `lark-cli` / `dws` and their node descendants.
///
/// Scope, stated plainly: Drop covers the RETURN and UNWIND paths only. A
/// bare terminal SIGINT terminates the process without unwinding, so no
/// Drop runs there — which is why the child's group stays registered with
/// `crate::support::supervise` for the guard's whole lifetime
/// (`spawn_supervised`, which produced the child, registered it in-window)
/// and the settled-fate paths forget it: the supervisor's watcher is what
/// takes the group down on a terminal interrupt (the hole the old comment
/// claimed needed a dependency the CLI does not carry; it carries `libc`
/// and installs the handler in `main`, and `code login`/`voice` have
/// bracketed their children this way since round 18). The GUI's equivalent
/// is `ConnectorConn::kill_all_pids()` on `RunEvent::Exit`, a different
/// mechanism for a process that owns a runtime; a one-shot CLI takes the
/// signal-handler route.
struct LoginChildGuard {
    child: std::process::Child,
    /// Set once the child's fate is settled; Drop then does nothing.
    disarmed: bool,
}

impl LoginChildGuard {
    fn new(child: std::process::Child) -> Self {
        // The SIGINT guard every other long-running child in this crate is
        // bracketed with (`code login`, `voice`): this login child can sit
        // in its wait for the whole `--timeout` budget (default 300 s, up
        // to 604800 s) while a human scans, and a terminal SIGINT must take
        // it down with the CLI. The child always comes from
        // `spawn_supervised`, whose in-window registration this guard's
        // paired forgets release (`disarm` / `kill_and_disarm` / Drop, the
        // settled-fate paths), so the pgid never stays registered for the
        // OS to recycle onto an unrelated process.
        Self {
            child,
            disarmed: false,
        }
    }

    /// The child was reaped: killing its group afterwards could race a reused
    /// pid, so stand down without killing. The supervise registration is
    /// released with it — the group is no longer this process's to signal.
    fn disarm(&mut self) {
        crate::support::supervise::forget_child_group(self.child.id());
        self.disarmed = true;
    }

    /// Kill the group now (the caller has verified the child is still alive)
    /// and stand down so Drop does not repeat it. The kill already takes the
    /// whole group down, so the supervise registration is released here.
    fn kill_and_disarm(&mut self) {
        crate::support::kill_process_tree(&mut self.child);
        crate::support::supervise::forget_child_group(self.child.id());
        self.disarmed = true;
    }
}

impl Drop for LoginChildGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        crate::support::kill_process_tree(&mut self.child);
        // The group kill and the exit both ran: the registration has no
        // child left to cover, so it leaves with this guard.
        crate::support::supervise::forget_child_group(self.child.id());
    }
}

/// Announce the wecom one-scan `qr.png` once (stderr + the notes a failure
/// carries), mirroring the GUI's `wecom:qr` emit. Returns whether the file
/// was there to announce.
///
/// The announcement states the file's lifetime, because the CLI's differs
/// from the GUI's on purpose. The GUI renders the QR into the window and
/// always `remove_dir_all`s the temp dir; a headless user needs the PNG to
/// survive so they can open it, so the failure path deliberately keeps it
/// (`connect`'s wecom arm). Deleting it there is not an option — it is the
/// only artifact that can still finish the login — so the honest fix is to
/// tell the user what it is and that its removal is theirs: the image
/// encodes a one-scan login grant, i.e. credential-equivalent material, and
/// on non-unix hosts it is not even behind the `0o700` directory mode.
fn announce_wecom_qr(qr: &Path, notes: &mut Vec<String>) -> bool {
    if !qr.is_file() {
        return false;
    }
    note!(
        "wecom scan-qr-file: {} (scan this PNG to authorize in one step; it holds a one-scan \
         login grant — delete it once you are done, it is only removed automatically when the \
         login succeeds)",
        qr.display()
    );
    notes.push(format!(
        "scan-qr-file: {} (the login link is a landing page; scan this PNG to \
         authorize in one step; it holds a one-scan login grant — delete it once you are done, \
         it is only removed automatically when the login succeeds)",
        qr.display()
    ));
    true
}

/// Suffix carrying the vendor CLI's own last words, already redacted by
/// [`safe_auth_log_line`]. The vendor's stdout/stderr are piped so the
/// drainer can find the login link, which means the terminal never shows
/// them: without this a headless user hitting the commonest dingtalk
/// onboarding blocker ("CLI data access is not enabled", which needs an
/// admin to flip a switch in the DingTalk developer console) gets a bare
/// "login exited before authorization completed" and no reason at all. The
/// GUI turns the same lines into actionable guidance
/// (`dingtalk.rs::dingtalk_auth_error_hint`, `tmeet.rs::auth_failure_message`).
/// Failure path only — see `connect`'s `tail`.
fn vendor_output_tail(spec: &VendorSpec, tail: &[String]) -> String {
    if tail.is_empty() {
        return String::new();
    }
    format!(
        "; last {} line(s) of {} output (redacted): {}",
        tail.len(),
        spec.cli_bin,
        tail.join(" | ")
    )
}

/// The suffix pair every connect failure carries: the login material
/// captured so far — after a timeout the notes are often all the user has
/// (the vendor CLI is gone and its output was piped, not printed) —
/// followed by the vendor CLI's own redacted last words
/// ([`vendor_output_tail`]). One copy of the pairing shared by the failure
/// sites, so the two parts cannot drift apart or drop from one of them.
/// (The bare wait-error arm in `spawn_and_capture_url` keeps its tail-only
/// suffix; only the notes+tail pairs are unified here.)
fn connect_failure_suffix(spec: &VendorSpec, notes: &[String], tail: &[String]) -> String {
    format!(
        "{}{}",
        if notes.is_empty() {
            String::new()
        } else {
            format!("; captured so far: {}", notes.join(" | "))
        },
        vendor_output_tail(spec, tail)
    )
}

/// Mirror of `features/connectors/connector_cli.rs::safe_auth_log_line`
/// (crate-private to the app, so it cannot be imported — that function is
/// the source of truth and this copy must follow it): drop blank lines,
/// replace a line carrying credential material wholesale, and truncate the
/// rest to 320 characters.
///
/// `redact_bare_token` follows the GUI's per-connector choice: tmeet passes
/// `true` because its output says "token" without an underscore, dingtalk
/// passes `false` because its ordinary JSON lines contain camelCase token
/// FIELD NAMES and the fallback would swallow every non-sensitive line.
fn safe_auth_log_line(line: &str, redact_bare_token: bool) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut sensitive = lower.contains("access_token")
        || lower.contains("refresh_token")
        || lower.contains("authorization:")
        || lower.contains("bearer ");
    if redact_bare_token {
        sensitive = sensitive || lower.contains("token");
    }
    if sensitive {
        return Some("[redacted credential line]".to_string());
    }
    // Truncate by chars, not bytes: a byte slice could split a multi-byte
    // character and the vendor CLIs emit Chinese diagnostics. The tail is
    // human-facing diagnostic text, so control characters (ESC/CSI from a
    // chatty vendor's coloring, CR redraws) are collapsed like every other
    // human cell in this CLI.
    Some(crate::support::collapse_control_characters(
        &trimmed.chars().take(320).collect::<String>(),
    ))
}

/// Per-connector `redact_bare_token` setting for [`safe_auth_log_line`],
/// mirroring the GUI's per-drain choice exactly: the shared `drain_for_url`
/// hard-codes `safe_auth_log_line(&line, false)` for every connector (its
/// documented reason: feishu/wecom normal output lines carry `token`-shaped
/// FIELD names, so bare-token redaction wholesale-replaces non-sensitive
/// lines and the failure reason is lost); only tmeet's own drain passes
/// `true`. Over-redaction here would reintroduce exactly the swallowed
/// failure reasons the shared drain's comment warns about.
fn redact_bare_token_for(spec: &VendorSpec) -> bool {
    spec.id == "tmeet"
}

/// Stream event collected while a login command runs.
#[derive(Debug)]
enum LoginStreamEvent {
    Url(String),
    Code(String),
    /// One redacted output line, kept only for the bounded failure tail.
    Log(String),
}

/// Mirror of dingtalk `with_user_code_param`: attach the drained user code to
/// the login URL when the URL does not already carry it.
fn compose_user_code(url: Option<&str>, user_code: Option<&str>) -> Option<String> {
    let url = url?;
    let Some(code) = user_code else {
        return Some(url.to_owned());
    };
    if url.contains("user_code=") {
        return Some(url.to_owned());
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    Some(format!("{url}{sep}user_code={code}"))
}

/// Whether the URL's HOST matches one of the connector's auth domains —
/// exact or dot-boundary subdomain. Deliberately stricter than the GUI's
/// `extract_url` substring filter it mirrors: a substring match lets
/// `https://login.dingtalk.com.evil.com/` or
/// `https://attacker.example/?r=dingtalk.com` through as an actionable
/// login link, which is this flow's phishing main channel. A URL that does
/// not parse is not a link worth surfacing.
fn url_host_matches_auth_domain(url: &str, domains: &[&str]) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|parsed| {
        parsed.host_str().is_some_and(|host| {
            let host = host.to_ascii_lowercase();
            domains.iter().any(|domain| {
                let domain = domain.to_ascii_lowercase();
                host == domain
                    || host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|rest| rest.ends_with('.'))
            })
        })
    })
}

/// Background pipe drainer capturing the first URL whose host matches the
/// connector's auth domains — mirror of `connector_cli::drain_for_url` and
/// `CliCtx::extract_url` (truncate at whitespace, keep query strings) — plus
/// the first `user_code`-style line (mirror of dingtalk `extract_user_code`).
/// Line processing keeps within [`LOGIN_DRAIN_CAP_BYTES`] like
/// `run_cli_bounded`'s drains, and the per-kind event budgets below bound
/// the queue the caller absorbs; past the byte cap the drainer keeps
/// READING — and discarding — until true EOF, so a chatty or hostile vendor
/// CLI (or a descendant that inherited the pipes) can still finish instead
/// of blocking on a full pipe and being misreported as a login timeout.
fn drain_for_url<R: std::io::Read + Send + 'static>(
    spec: &VendorSpec,
    reader: R,
    tx: mpsc::Sender<LoginStreamEvent>,
) -> std::thread::JoinHandle<()> {
    let domains = spec.auth_domains;
    let redact_bare_token = redact_bare_token_for(spec);
    // The budget note names the vendor binary, and `spec` cannot cross the
    // thread boundary by reference — clone the one field the note needs.
    let spec_cli_bin = spec.cli_bin.to_owned();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        // The caller stops consuming Log events once the URL is in hand and
        // keeps only a bounded tail (`VENDOR_LOG_TAIL_LINES`), so events
        // past this cap would otherwise pile up unbounded in the channel
        // while the login wait blocks (a hostile vendor emitting millions
        // of 1-byte lines would balloon memory before the drain cap ends
        // the stream).
        const LOGIN_LOG_EVENT_CAP: usize = 512;
        // The Code and Url kinds carry the same budget: their sends run per
        // matching LINE, so a chatty vendor whose every line matches queues
        // an unbounded-count backlog the caller absorbs only after the wait
        // ends. The consumers keep the FIRST capture of each kind (the wait
        // loop breaks at the first URL; the post-wait absorb guards on
        // `user_code.is_none()` / `url.is_none()`), so first-N-wins drops
        // nothing any consumer would have used — the budget bounds the
        // queue, it does not change which capture lands.
        const LOGIN_CODE_EVENT_CAP: usize = 512;
        const LOGIN_URL_EVENT_CAP: usize = 512;
        let mut log_events = 0usize;
        let mut code_events = 0usize;
        let mut url_events = 0usize;
        // One stderr note when a kind first crosses its budget; the drops
        // are invisible by construction (the consumers already hold their
        // capture), so silent loss of the vendor's later repeats deserves
        // the same point-of-action disclosure as every other budget here.
        let mut budget_noted = false;
        let mut note_budget_once = || {
            if !budget_noted {
                budget_noted = true;
                note!(
                    "{} vendor output exceeded the code/link event budget; further code and \
                     link captures are dropped",
                    spec_cli_bin
                );
            }
        };
        for line in (&mut reader).take(LOGIN_DRAIN_CAP_BYTES).lines() {
            let line = match line {
                Ok(line) => line,
                Err(_) => break,
            };
            // Every line also goes out as a redacted `Log` event so the
            // caller can keep a bounded tail for failure diagnostics; the
            // vendor's reason for failing is otherwise dropped on the floor
            // here. Receiver-gone ends the drain as with the other events.
            // The event budget bounds only the LOG channel: past it the log
            // send is skipped (with one truncation marker), but the code and
            // URL scans below still run — a chatty vendor whose authorize
            // link arrives after 512 diagnostic lines still gets its link
            // through, which is the whole point of this drain.
            if let Some(safe) = safe_auth_log_line(&line, redact_bare_token) {
                log_events += 1;
                let event = if log_events <= LOGIN_LOG_EVENT_CAP {
                    Some(LoginStreamEvent::Log(safe))
                } else if log_events == LOGIN_LOG_EVENT_CAP + 1 {
                    Some(LoginStreamEvent::Log(
                        "[truncated: vendor diagnostic output exceeded the event budget]"
                            .to_owned(),
                    ))
                } else {
                    None
                };
                if let Some(event) = event
                    && tx.send(event).is_err()
                {
                    return;
                }
            }
            if let Some(code) = extract_user_code(&line) {
                code_events += 1;
                if code_events <= LOGIN_CODE_EVENT_CAP
                    && tx.send(LoginStreamEvent::Code(code)).is_err()
                {
                    return;
                }
                if code_events == LOGIN_CODE_EVENT_CAP + 1 {
                    note_budget_once();
                }
            }
            let Some(index) = line.find("https://") else {
                continue;
            };
            let url: String = line[index..]
                .chars()
                .take_while(|c| !c.is_whitespace())
                .collect();
            if url_host_matches_auth_domain(&url, domains) {
                url_events += 1;
                if url_events <= LOGIN_URL_EVENT_CAP && tx.send(LoginStreamEvent::Url(url)).is_err()
                {
                    return;
                }
                if url_events == LOGIN_URL_EVENT_CAP + 1 {
                    note_budget_once();
                }
            }
        }
        // Past the cap: same loop as `drain_vendor_output` — drain to EOF in
        // fixed chunks so the writer can never block on a full pipe. Events
        // stop here: the cap is what bounds the caller's event queue.
        let mut chunk = [0u8; 64 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
}

/// Mirror of dingtalk `extract_user_code`: the last 6-32 char uppercase-ish
/// token on a code-labelled line.
fn extract_user_code(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let has_code_label = lower.contains("user_code")
        || lower.contains("user code")
        || lower.contains("device code")
        || lower.contains("code:")
        || line.contains("\u{7528}\u{6237}\u{7801}")
        || line.contains("\u{9a8c}\u{8bc1}\u{7801}")
        || line.contains("\u{6388}\u{6743}\u{7801}");
    if !has_code_label {
        return None;
    }
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .rfind(|token| {
            (6..=32).contains(&token.len())
                && token
                    .chars()
                    .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && token
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
        })
        .map(str::to_owned)
}

// ─────────────────────────────── ima ───────────────────────────────

fn execute_ima(action: ImaCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    match action {
        ImaCommand::Status => {
            let entry = ima_status_entry()?;
            let human = format!("ima\t{}", ima_status_cells(&entry));
            Ok(success(render(output, human, &entry)))
        }
        ImaCommand::Connect {
            client_id_env,
            api_key_env,
            api_key_stdin,
        } => ima_connect(&client_id_env, api_key_env, api_key_stdin, output),
        ImaCommand::Logout { yes } => ima_logout(yes, output),
    }
}

/// Mirror of `features/connectors/ima.rs::status_with_store` over the pub
/// credential store + skill marketplace: connected = both credentials
/// present AND the ima-skills package installed.
fn ima_status_entry() -> Result<Value, CliError> {
    let store = SystemCredentialStore::new();
    let client_id = store
        .get(&CredentialReference::for_ima_secret("client_id"))
        .map_err(credential_error)?
        .filter(|value| !value.trim().is_empty());
    let api_key = store
        .get(&CredentialReference::for_ima_secret("api_key"))
        .map_err(credential_error)?
        .filter(|value| !value.trim().is_empty());
    let credentials_present = client_id.is_some() && api_key.is_some();
    let skill_installed = SkillMarketplaceManager::new()
        .list_skills()
        .into_iter()
        .any(|skill| skill.id == IMA_SKILL_ID && skill.installed);
    Ok(json!({
        "id": "ima",
        "connected": credentials_present && skill_installed,
        "credentials_present": credentials_present,
        "skill_installed": skill_installed,
    }))
}

fn credential_error(error: impl std::fmt::Display) -> CliError {
    // Round-45: code-prefixed per the family error-code convention; the
    // store's own detail stays as the human explanation.
    CliError::failed(format!(
        "connectors_ima_credential_store_unavailable: ima credential store unavailable: {error}"
    ))
}

/// Mirror of `ima_connect`: network-validate the credentials against the ima
/// OpenAPI (check_skill_update), store both secrets, install ima-skills and
/// sync the DenyAll scopes. The live network + system keyring success path is
/// excluded from the contract tests by design; the hermetic tests cover the
/// failure paths that fire before any network or keyring access (missing
/// client id environment variable, missing api key).
fn ima_connect(
    client_id_env: &str,
    api_key_env: Option<String>,
    api_key_stdin: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let client_id = std::env::var(client_id_env).map_err(|_| {
        CliError::failed(format!(
            // Round-40 review: distinguish set-but-non-UTF-8 from unset,
            // like `resolve_secret`'s documented lanes — "is not set" for a
            // variable the environment does carry sends the operator
            // hunting in the wrong place.
            "client id environment variable {client_id_env} is not set or not valid UTF-8"
        ))
    })?;
    let api_key = resolve_secret(&api_key_env, api_key_stdin)?.ok_or_else(|| {
        CliError::usage("connectors ima connect requires --api-key-env VAR or --api-key-stdin")
    })?;
    if client_id.trim().is_empty() || api_key.trim().is_empty() {
        return Err(CliError::failed(
            "ima client id and api key must both be non-empty",
        ));
    }
    validate_ima_credentials(client_id.trim(), api_key.trim())?;

    let store = SystemCredentialStore::new();
    let client_ref = CredentialReference::for_ima_secret("client_id");
    let api_ref = CredentialReference::for_ima_secret("api_key");
    // Round-6 review: the rollback restores what was committed BEFORE this
    // connect, so both captures read the BACKEND (`get_authoritative`), never
    // the plain `get` — the process VALUE_CACHE can hold a value a peer has
    // since replaced, and restoring that stale capture would silently revert
    // a committed rotation. Mirrors `features/connectors/ima.rs`.
    let previous_client_id = store
        .get_authoritative(&client_ref)
        .map_err(credential_error)?;
    let previous_api_key = store
        .get_authoritative(&api_ref)
        .map_err(credential_error)?;
    // Whether each of this connect's own writes actually landed: a reference
    // this call never committed to holds nothing of ours, so the rollback
    // must leave whatever is there alone.
    let mut wrote_client_id = false;
    let mut wrote_api_key = false;
    let result = (|| -> Result<(), CliError> {
        store
            .set(&client_ref, client_id.trim())
            .map_err(|error| credential_error(error.user_message()))?;
        wrote_client_id = true;
        store
            .set(&api_ref, api_key.trim())
            .map_err(|error| credential_error(error.user_message()))?;
        wrote_api_key = true;
        SkillMarketplaceManager::new()
            .install(IMA_SKILL_ID)
            .map_err(|error| CliError::failed(format!("ima skill install failed: {error}")))?;
        // Same entry point the app's `ima_connect` uses (the skill id is
        // normalized to its package id inside the scope layer), with the
        // app's fail-visible contract (review #455 R13-B3): a failed consent
        // write ERRORS the closure — which rolls the just-stored secrets
        // back below — so the reconnect never completes with credentials
        // committed and consent state lost. The pack itself is not
        // uninstalled (live-by-absence until the denied state applies on
        // reconnect); that residual is what the marker message names.
        sync_consent_after_install(IMA_SKILL_ID, "ima skills installed", "them")?;
        Ok(())
    })();
    if let Err(error) = result {
        // Mirror `rollback_secret`: restore the previous credential state
        // before surfacing the failure, and propagate a failed rollback (a
        // silently half-written credential state is worse than the original
        // error).
        // Mirror `rollback_secret` (and the GUI's Round-37 C5 shape): attempt
        // BOTH restores even when the first fails — a `?` on the first would
        // strand a half-old/half-new credential pair with `ima status` still
        // reporting connected. Each failure is collected, both are reported,
        // and the primary error still wins.
        let mut rollback_failures: Vec<String> = Vec::new();
        for (reference, previous, wrote, written) in [
            (
                &client_ref,
                previous_client_id,
                wrote_client_id,
                client_id.trim(),
            ),
            (&api_ref, previous_api_key, wrote_api_key, api_key.trim()),
        ] {
            if let Err(rollback_error) =
                rollback_ima_secret(&store, reference, previous, wrote, written)
            {
                rollback_failures.push(rollback_error);
            }
        }
        if !rollback_failures.is_empty() {
            return Err(CliError::failed(format!(
                "ima connect failed ({error}) and the credential rollback also failed: {}",
                rollback_failures.join("; ")
            )));
        }
        return Err(error);
    }
    let value = json!({ "ok": true, "id": "ima", "connected": true });
    Ok(success(render(output, "ima connected".to_owned(), &value)))
}

/// Mirrors `features/connectors/ima.rs::rollback_secret`: rolls one secret
/// back to what this connect found before it wrote.
///
/// Peer guard: the decision reads the BACKEND (`get_authoritative`), never
/// the plain `get` — this connect's own `set` populated the process cache,
/// so a cached read always answers `written`, the guard could never fire,
/// and the restore would silently clobber a peer process's committed secret.
/// A read error aborts the restore (returned to the caller). `wrote` is
/// false when this connect's own `set` never landed — nothing of ours is in
/// the slot, so a value present now belongs to someone else and is left
/// alone.
///
/// Residuals (shared with the GUI mirror): the snapshot→own-write window is
/// NOT covered by this guard (a peer connect completing between our
/// snapshot and our write is overwritten by our write, and a later rollback
/// restores our older snapshot because the guard sees only our value), and
/// the guard is value-blind to a peer writing the byte-identical value.
/// The guard-read→restore-write sub-window is also unclosed on both
/// surfaces because neither connect holds the settings flock across the
/// connect.
fn rollback_ima_secret<S: CredentialStore>(
    store: &S,
    reference: &CredentialReference,
    previous: Option<String>,
    wrote: bool,
    written: &str,
) -> Result<(), String> {
    if !wrote {
        return Ok(());
    }
    let restore = CredentialRestore::for_write(reference.clone(), previous, written.to_string());
    restore_credential_after_failed_commit(store, &restore).map_err(shared_restore_failure_message)
}

/// Mirror of `ima.rs::validate_credentials` + `request_ima`: one POST to the
/// allowlisted `openapi/check_skill_update` path; `code == 0` means the
/// credentials are accepted.
/// Response cap mirroring `ima.rs` (`MAX_RESPONSE_BYTES`, 16 MiB since the
/// GUI side's r2 raise — the mirror contract these comments claim must track it).
const IMA_MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

fn validate_ima_credentials(client_id: &str, api_key: &str) -> Result<(), CliError> {
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| CliError::failed(format!("cannot build ima client: {error}")))?
        .post("https://ima.qq.com/openapi/check_skill_update")
        .timeout(Duration::from_secs(30))
        .header("ima-openapi-clientid", client_id)
        .header("ima-openapi-apikey", api_key)
        .header(
            "ima-openapi-ctx",
            format!("skill_version={IMA_SKILL_VERSION}"),
        )
        .json(&json!({ "version": IMA_SKILL_VERSION }))
        .send()
        .map_err(|error| {
            CliError::failed(format!(
                "cannot reach ima.qq.com (check network / proxy): {error}"
            ))
        })?;
    if !response.status().is_success() {
        return Err(CliError::failed(format!(
            "ima request failed with HTTP {}",
            response.status()
        )));
    }
    // Mirror the GUI's 16 MiB response cap: a hostile or broken server must
    // not be able to balloon the CLI's memory.
    let mut bytes = Vec::new();
    response
        .take(IMA_MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CliError::failed("cannot read the ima response"))?;
    if bytes.len() as u64 > IMA_MAX_RESPONSE_BYTES {
        return Err(CliError::failed(format!(
            "ima response exceeds the {} MiB cap",
            IMA_MAX_RESPONSE_BYTES / (1024 * 1024)
        )));
    }
    let payload: Value = serde_json::from_slice(&bytes)
        .map_err(|_| CliError::failed("ima response is not valid JSON"))?;
    let code = payload
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| CliError::failed("ima validation response has no code field"))?;
    if code == 0 {
        return Ok(());
    }
    // The server message may echo request material (client id / api key) on
    // hostile or misbehaving responses; strip the exact known values like
    // `ima.rs::redact_known_credentials` — the heuristic `redact_secret`
    // alone can miss short or punctuation-heavy credentials — then run the
    // heuristic for anything secret-shaped left over.
    let message = payload
        .get("msg")
        .and_then(Value::as_str)
        .unwrap_or("ima OpenAPI authentication failed; check client id / api key");
    Err(CliError::failed(redact_secret(
        &redact_ima_known_credentials(message.to_owned(), client_id, api_key),
    )))
}

/// Mirror of `ima.rs::redact_known_credentials`: remove the exact client id /
/// api key values from a server-supplied message before it reaches the user.
fn redact_ima_known_credentials(mut text: String, client_id: &str, api_key: &str) -> String {
    for secret in [client_id, api_key] {
        if secret.is_empty() {
            continue;
        }
        // GUI parity: the JSON-quoted form (`ima.rs` redacts serialized
        // response payloads)…
        if let Ok(json_secret) = serde_json::to_string(secret) {
            text = text.replace(&json_secret, "\"[REDACTED]\"");
        }
        // …and the bare value: the CLI surfaces the plain `msg` field, where
        // an echoed credential carries no JSON quotes.
        text = text.replace(secret, "[REDACTED]");
    }
    text
}

/// Mirror of `ima_logout`: delete both secrets, uninstall ima-skills, then
/// remove its consent rows.
///
/// Deviations from the GUI, on purpose:
/// - Reporting (round-18 finding 4): the GUI degrades a cleanup persist
///   failure to `log::warn!`, but this logout reports itself complete, so
///   the CLI cannot swallow a failed cleanup — a stale disabled entry would
///   keep a reconnected ima hidden from the very scopes that just wrote it.
///   The same error the GUI logs is surfaced here instead.
/// - Ordering (GUI parity, `ima.rs`): a failed skill uninstall stops the run
///   BEFORE the consent cleanup. With `bundles/ima/` still on disk, stripping
///   the consent rows would set ima-skills live with zero consent in every
///   initialized scope — the fail-open direction; keeping the rows leaves
///   the logout retryable (rows and pack dir both intact).
///
/// The cleanup uses the GUI's exact-owner raw-file form
/// (`remove_bundle_from_disabled_scopes_exact`), not a normalized
/// load/modify/save: the normalized load re-owns dir-absent ids onto foreign
/// packs and persists the remap before the removal runs (the round-26 MAJOR
/// the exact form exists to prevent), and it would also miss the default-off
/// markers and the install-default sync ledger the exact form clears.
fn ima_logout(yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let store = SystemCredentialStore::new();
    let client_result = store.delete(&CredentialReference::for_ima_secret("client_id"));
    let api_result = store.delete(&CredentialReference::for_ima_secret("api_key"));
    // The skill uninstall is part of this logout's promised state: a failed
    // one is collected here and named in the error below rather than being
    // swallowed — and it GATES the consent cleanup (see the module doc).
    let skill_uninstall_failure = match SkillMarketplaceManager::new().uninstall(IMA_SKILL_ID) {
        Ok(_) => None,
        Err(error) => Some(format!("skill uninstall: {error}")),
    };
    let cleanup_note = if skill_uninstall_failure.is_some() {
        "the skill uninstall FAILED (its consent rows were kept, GUI parity)"
    } else {
        "the skill uninstall succeeded and the consent cleanup already ran"
    };
    // Consent cleanup runs only when the uninstall landed, through the
    // GUI's exact-owner form (all scopes, hidden rows, default-off markers,
    // and the install-default ledger in one raw-file pass).
    let scope_failures: Vec<String> = match skill_uninstall_failure {
        Some(_) => Vec::new(),
        None => {
            use pinvou3_lib::features::marketplace::scope::{
                remove_bundle_from_disabled_scopes_exact, resolve_pack_owner_id,
            };
            let package_id = resolve_pack_owner_id(IMA_SKILL_ID);
            match remove_bundle_from_disabled_scopes_exact(&package_id) {
                Ok(()) => Vec::new(),
                Err(error) => vec![format!("consent cleanup: {error}")],
            }
        }
    };
    // Round-38 review: both keyring deletes are surfaced together, like the
    // connect path's rollback deliberately collects both — reporting only
    // the client-id failure made a second retry look like a fresh attempt
    // while the api-key delete had failed for its own reason all along.
    let store_failures: Vec<String> = client_result
        .err()
        .map(|error| format!("client id delete failed: {error}"))
        .into_iter()
        .chain(
            api_result
                .err()
                .map(|error| format!("api key delete failed: {error}")),
        )
        .collect();
    if !store_failures.is_empty() {
        return Err(credential_error(format!(
            "{}. Note: {cleanup_note} before this failure; retrying only \
             repeats the credential store step",
            store_failures.join("; ")
        )));
    }
    // A skill-uninstall or consent-cleanup failure is partial state, not a
    // masked success: both join in one honest report naming what landed and
    // what did not.
    let mut partial: Vec<String> = Vec::new();
    if let Some(failure) = skill_uninstall_failure {
        partial.push(failure);
    }
    partial.extend(scope_failures);
    if !partial.is_empty() {
        return Err(CliError::failed(format!(
            "connectors ima logout: partial state — the ima secrets were deleted, but \
             ({}); fix and retry the failed halves. What landed stays landed",
            partial.join("; "),
        )));
    }
    let value = json!({ "ok": true, "id": "ima", "connected": false });
    Ok(success(render(output, "ima logged out".to_owned(), &value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExitCode;
    use std::ffi::OsString;

    #[test]
    fn ima_response_cap_stays_at_16mib() {
        // Mutation tripwire for the `ima.rs` mirror: the two constants live in
        // crates that cannot import each other's `pub(crate)` const, so this
        // pins the shipped value — the exact desync class this mirror already
        // hit once (1 MiB vs 16 MiB) (r5 review).
        assert_eq!(IMA_MAX_RESPONSE_BYTES, 16 * 1024 * 1024);
    }

    /// Cache/backend split double for the CLI IMA rollback guard pins: models
    /// `SystemCredentialStore`'s process-local VALUE_CACHE so a cache-served
    /// `get` and `get_authoritative` answer differently after a backend-only
    /// peer commit (mirrors the library RecordingCredentialStore contract,
    /// which is compiled out of dependency builds).
    #[derive(Default)]
    struct CacheSplitStore {
        backend: std::sync::Mutex<Vec<(String, String)>>,
        cache: std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
        fail_authoritative: std::sync::Mutex<bool>,
        fail_set: bool,
        fail_delete: bool,
    }

    impl CacheSplitStore {
        fn label(reference: &CredentialReference) -> String {
            format!("{}:{}", reference.service, reference.account)
        }
        fn backend_get(&self, reference: &CredentialReference) -> Option<String> {
            let label = Self::label(reference);
            self.backend
                .lock()
                .unwrap()
                .iter()
                .find(|(entry, _)| *entry == label)
                .map(|(_, value)| value.clone())
        }
        fn backend_set(&self, reference: &CredentialReference, value: &str) {
            let label = Self::label(reference);
            let mut backend = self.backend.lock().unwrap();
            backend.retain(|(entry, _)| *entry != label);
            backend.push((label, value.to_owned()));
        }
        fn backend_delete(&self, reference: &CredentialReference) {
            let label = Self::label(reference);
            self.backend
                .lock()
                .unwrap()
                .retain(|(entry, _)| *entry != label);
        }
        /// A peer process commits backend-only: this process's cache keeps its
        /// own value.
        fn seed_backend_only(&self, reference: &CredentialReference, value: &str) {
            self.backend_set(reference, value);
        }
        fn set_authoritative_failure(&self, fail: bool) {
            *self.fail_authoritative.lock().unwrap() = fail;
        }
    }

    impl CredentialStore for CacheSplitStore {
        fn get(
            &self,
            reference: &CredentialReference,
        ) -> Result<Option<String>, pinvou3_lib::platform::credential_store::CredentialError>
        {
            let label = Self::label(reference);
            if let Some(cached) = self.cache.lock().unwrap().get(&label).cloned() {
                return Ok(cached);
            }
            let value = self.backend_get(reference);
            self.cache.lock().unwrap().insert(label, value.clone());
            Ok(value)
        }
        fn get_authoritative(
            &self,
            reference: &CredentialReference,
        ) -> Result<Option<String>, pinvou3_lib::platform::credential_store::CredentialError>
        {
            if *self.fail_authoritative.lock().unwrap() {
                return Err(
                    pinvou3_lib::platform::credential_store::CredentialError::new(
                        "backend read failed",
                    ),
                );
            }
            let value = self.backend_get(reference);
            self.cache
                .lock()
                .unwrap()
                .insert(Self::label(reference), value.clone());
            Ok(value)
        }
        fn set(
            &self,
            reference: &CredentialReference,
            value: &str,
        ) -> Result<(), pinvou3_lib::platform::credential_store::CredentialError> {
            if self.fail_set {
                return Err(
                    pinvou3_lib::platform::credential_store::CredentialError::new(
                        "backend set failed",
                    ),
                );
            }
            self.backend_set(reference, value);
            self.cache
                .lock()
                .unwrap()
                .insert(Self::label(reference), Some(value.to_owned()));
            Ok(())
        }
        fn delete(
            &self,
            reference: &CredentialReference,
        ) -> Result<(), pinvou3_lib::platform::credential_store::CredentialError> {
            if self.fail_delete {
                return Err(
                    pinvou3_lib::platform::credential_store::CredentialError::new(
                        "backend delete failed",
                    ),
                );
            }
            self.backend_delete(reference);
            self.cache.lock().unwrap().remove(&Self::label(reference));
            Ok(())
        }
    }

    /// Round-6 review R2: the CLI mirror's rollback guard must read the
    /// BACKEND (`get_authoritative`), never the plain `get` — this connect's
    /// own `set` populated the process cache, so a cached read always answers
    /// `written`, the guard could never fire, and the restore would clobber a
    /// peer process's committed secret.
    #[test]
    fn rollback_ima_secret_skips_a_peer_after_our_write() {
        let store = CacheSplitStore::default();
        let reference = CredentialReference::for_ima_secret("client_id");
        store.set(&reference, "client-v2").unwrap();
        store.seed_backend_only(&reference, "client-peer");
        assert_eq!(
            store.get(&reference).unwrap().as_deref(),
            Some("client-v2"),
            "the cache must still answer the stale own value so the pin discriminates a cached read"
        );

        rollback_ima_secret(
            &store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap();

        assert_eq!(
            store.backend_get(&reference).as_deref(),
            Some("client-peer"),
            "a peer's committed secret must survive the rollback"
        );
    }

    /// The Absent arm (nothing was stored before this connect) must not
    /// delete a peer's committed secret either.
    #[test]
    fn rollback_ima_secret_absent_arm_skips_a_peer_after_our_write() {
        let store = CacheSplitStore::default();
        let reference = CredentialReference::for_ima_secret("api_key");
        store.set(&reference, "key-v2").unwrap();
        store.seed_backend_only(&reference, "key-peer");

        rollback_ima_secret(&store, &reference, None, true, "key-v2").unwrap();

        assert_eq!(store.backend_get(&reference).as_deref(), Some("key-peer"));
    }

    /// Happy path: while the slot still holds what this connect wrote, the
    /// guard lets the restore (replace) and the delete (absent arm) through.
    #[test]
    fn rollback_ima_secret_restores_and_deletes_when_the_slot_is_ours() {
        let store = CacheSplitStore::default();
        let reference = CredentialReference::for_ima_secret("client_id");
        store.set(&reference, "client-v2").unwrap();
        rollback_ima_secret(
            &store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap();
        assert_eq!(store.backend_get(&reference).as_deref(), Some("client-v1"));

        store.delete(&reference).unwrap();
        store.set(&reference, "client-v3").unwrap();
        rollback_ima_secret(&store, &reference, None, true, "client-v3").unwrap();
        assert_eq!(store.backend_get(&reference), None);
    }

    /// A write of this connect that never landed leaves nothing of ours in
    /// the slot, so the rollback must not touch whatever is there now — the
    /// seed deliberately equals `written` so only the `wrote` flag can block.
    #[test]
    fn rollback_ima_secret_skips_a_reference_this_connect_never_wrote() {
        let store = CacheSplitStore::default();
        let reference = CredentialReference::for_ima_secret("client_id");
        store.seed_backend_only(&reference, "client-v2");

        rollback_ima_secret(&store, &reference, None, false, "client-v2").unwrap();

        assert_eq!(store.backend_get(&reference).as_deref(), Some("client-v2"));
    }

    /// An unverifiable reference is never overwritten: a guard read failure
    /// aborts the restore instead of falling through to a blind write.
    #[test]
    fn rollback_ima_secret_read_failure_never_overwrites() {
        let store = CacheSplitStore::default();
        let reference = CredentialReference::for_ima_secret("client_id");
        store.set(&reference, "client-v2").unwrap();
        store.set_authoritative_failure(true);

        let error = rollback_ima_secret(
            &store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap_err();
        assert!(
            error.contains("verifying the failed save's credential also failed")
                && error.contains("the rollback was skipped"),
            "the peer-check clause must name the skipped verification: {error}"
        );
        assert_eq!(store.backend_get(&reference).as_deref(), Some("client-v2"));
    }

    /// The Previous arm's restore failure and the Absent arm's delete failure
    /// must each surface their OWN clause (never swap or blur the two) and
    /// leave the reference un-restored/un-deleted rather than blind-writing.
    #[test]
    fn rollback_ima_secret_restore_and_delete_failures_report_distinct_clauses() {
        let restore_store = CacheSplitStore {
            fail_set: true,
            ..CacheSplitStore::default()
        };
        let reference = CredentialReference::for_ima_secret("client_id");
        restore_store.seed_backend_only(&reference, "client-v2");

        let restore_error = rollback_ima_secret(
            &restore_store,
            &reference,
            Some("client-v1".into()),
            true,
            "client-v2",
        )
        .unwrap_err();
        assert!(
            restore_error.contains("restoring the previous credential failed")
                && restore_error.contains("backend set failed")
                && !restore_error.contains("removing the failed save's credential failed"),
            "the Previous arm must report the restore clause: {restore_error}"
        );
        assert_eq!(
            restore_store.backend_get(&reference).as_deref(),
            Some("client-v2"),
            "a failed restore must not have replaced the slot with a partial write"
        );

        let delete_store = CacheSplitStore {
            fail_delete: true,
            ..CacheSplitStore::default()
        };
        delete_store.set(&reference, "key-v2").unwrap();

        let delete_error =
            rollback_ima_secret(&delete_store, &reference, None, true, "key-v2").unwrap_err();
        assert!(
            delete_error.contains("removing the failed save's credential failed")
                && delete_error.contains("backend delete failed")
                && !delete_error.contains("restoring the previous credential failed"),
            "the Absent arm must report the delete clause: {delete_error}"
        );
        assert_eq!(
            delete_store.backend_get(&reference).as_deref(),
            Some("key-v2"),
            "a failed delete must leave the un-restored slot visible rather than silently dropping it"
        );
    }

    /// Unique temp root for this process: `<label>-<pid>-<nanos>` under the
    /// system temp dir. Path construction only — callers keep their own
    /// create/write/cleanup. (Deliberately NOT used where the path must key
    /// by thread name, e.g. `EnvSwapGuard::stage_fake`.)
    fn unique_temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        ))
    }

    // ── env-swapping test guard (the single ENV_LOCK-holding sandbox shared
    // by the execution-verdict and install-lock tests) ───────────────────

    /// Environment swap held under the crate's shared env lock: a thin
    /// constructor snapshots the keys it is about to touch, applies its
    /// overrides while the lock is held, and the guard restores the exact
    /// previous values — and removes the constructor's scratch directories —
    /// on drop.
    struct EnvSwapGuard {
        saved: Vec<(&'static str, Option<OsString>)>,
        // Held for the guard's whole lifetime: PATH/PINVOU3_HOME mutation is
        // process-global, and the crate's shared ENV_LOCK is what every other
        // env-touching unit test in this binary serializes on (the models
        // TempHome holds it for its whole lifetime), so this test cannot
        // interleave its env swaps with theirs.
        _lock: std::sync::MutexGuard<'static, ()>,
        cleanup_dirs: Vec<PathBuf>,
    }

    impl EnvSwapGuard {
        fn acquire_env_lock() -> std::sync::MutexGuard<'static, ()> {
            crate::support::ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        }

        /// Points `PINVOU3_HOME` at a fresh throwaway root for the duration
        /// of the test (ENV_LOCK held for the guard's whole lifetime, like
        /// every env-touching unit test in this binary) and restores the
        /// previous value on drop.
        fn stage_home(label: &str) -> Self {
            let lock = Self::acquire_env_lock();
            let root = unique_temp_root(&format!("pinvou-connectors-lock-home-{label}"));
            std::fs::create_dir_all(&root).unwrap();
            let saved = vec![("PINVOU3_HOME", std::env::var_os("PINVOU3_HOME"))];
            // SAFETY: ENV_LOCK serializes every env access in this binary.
            unsafe { std::env::set_var("PINVOU3_HOME", &root) };
            Self {
                saved,
                _lock: lock,
                cleanup_dirs: vec![root],
            }
        }

        /// Stages a fake `<binary>` in a throwaway bin dir (prepended to
        /// PATH) plus a throwaway home (`PINVOU3_HOME` + `HOME`), with the
        /// npm prefix variables cleared — the sandbox the execution-verdict
        /// tests resolve the vendor CLI under.
        #[cfg(unix)]
        fn stage_fake(binary: &str, executable: bool) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            let lock = Self::acquire_env_lock();
            let test = std::thread::current()
                .name()
                .unwrap_or_default()
                .replace(['/', '\\', ':'], "_");
            let bin_dir = std::env::temp_dir().join(format!(
                "pinvou-connectors-verdict-bin-{test}-{}",
                std::process::id()
            ));
            let home_dir = std::env::temp_dir().join(format!(
                "pinvou-connectors-verdict-home-{test}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&bin_dir);
            let _ = std::fs::remove_dir_all(&home_dir);
            std::fs::create_dir_all(&bin_dir).unwrap();
            std::fs::create_dir_all(&home_dir).unwrap();
            let fake = bin_dir.join(binary);
            // Round-49: the fake's version sits AT the feishu gate
            // (`FEISHU_MIN_VERSION`, the GUI's LARK_MIN_VERSION baseline) —
            // these tests pin the EXECUTION verdict, not the version gate,
            // and a below-baseline fake would now be refused by
            // `cli_installed` before the execution check could run.
            std::fs::write(&fake, "#!/bin/sh\necho 'fake 1.0.98'\n").unwrap();
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(mode)).unwrap();
            // Round-37: HOME joins the sandbox — the vendor resolution
            // consults $HOME/.npm-global/bin and $HOME/.local/bin BEFORE
            // PATH, so a real vendor CLI in either directory resolved ahead
            // of the staged fake and the verdict tests lost hermeticity on
            // such machines.
            let keys = [
                "PATH",
                "PINVOU3_HOME",
                "HOME",
                "NPM_CONFIG_PREFIX",
                "npm_config_prefix",
            ];
            let saved: Vec<(&'static str, Option<OsString>)> = keys
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            // The managed install paths resolve under PINVOU3_HOME; an empty
            // sandbox keeps resolution off a real machine's vendor install.
            // PATH is PREPENDED, not replaced: sibling tests in this binary
            // spawn real tools (`tar`) via the ambient PATH and must keep
            // resolving while these tests run.
            // SAFETY: VERDICT_ENV_LOCK serializes every env access in this
            // test binary (the only threads are the test runner's, and all
            // env-mutating tests hold the lock).
            let prepared_path = match std::env::var_os("PATH") {
                Some(existing) => std::env::join_paths(
                    std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&existing)),
                )
                .expect("the staged PATH stays representable"),
                None => bin_dir.clone().into_os_string(),
            };
            unsafe {
                std::env::set_var("PATH", prepared_path);
                std::env::set_var("PINVOU3_HOME", &home_dir);
                std::env::set_var("HOME", &home_dir);
                std::env::remove_var("NPM_CONFIG_PREFIX");
                std::env::remove_var("npm_config_prefix");
            }
            Self {
                saved,
                _lock: lock,
                cleanup_dirs: vec![bin_dir, home_dir],
            }
        }
    }

    impl Drop for EnvSwapGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                // SAFETY: ENV_LOCK is held for the guard's whole lifetime
                // (same serialization as staging).
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
            for dir in &self.cleanup_dirs {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    // ── install-lane hash gate (round-38 review: the gate primitive had no
    // negative coverage — a refactor that verified after the rename or
    // dropped the archive check would have passed the whole suite) ──────

    const KNOWN_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"; // sha256("")

    fn hash_fixture(name: &str, contents: &[u8]) -> PathBuf {
        let path = unique_temp_root(&format!("pinvou-connectors-hash-{name}"));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn file_is_sha256_accepts_the_matching_payload_and_nothing_else() {
        let empty = hash_fixture("empty", b"");
        assert!(file_is_sha256(&empty, KNOWN_SHA256));
        // One flipped byte must not match, and the mismatch must be against
        // the CONTENT hash, not a prefix/length artifact.
        let flipped = hash_fixture("flipped", b"x");
        assert!(!file_is_sha256(&flipped, KNOWN_SHA256));
        let _ = std::fs::remove_file(&empty);
        let _ = std::fs::remove_file(&flipped);
    }

    #[test]
    fn file_is_sha256_refuses_missing_and_unreadable_paths() {
        // A missing file (the common "download never landed" shape) must
        // read as a mismatch, not panic the install lane.
        assert!(!file_is_sha256(
            &PathBuf::from("/nonexistent/pinvou-hash-probe"),
            KNOWN_SHA256
        ));
        #[cfg(unix)]
        {
            let dir_as_file = hash_fixture("dir", b"placeholder");
            std::fs::remove_file(&dir_as_file).unwrap();
            std::fs::create_dir_all(&dir_as_file).unwrap();
            assert!(!file_is_sha256(&dir_as_file, KNOWN_SHA256));
            let _ = std::fs::remove_dir_all(&dir_as_file);
        }
    }

    // ── ensure-cli execution verdict (hermetic) ─────────────────────────
    // The end-to-end `ensure-cli` test executes the live download lane (its
    // verdict is coupled to network reachability, so it is `#[ignore]`
    // opt-in); these unit tests pin the hermetic half — the verdict tail
    // that must refuse exit 0 while the resolved binary cannot execute, and
    // report success once it can.

    // The fake's executability is a unix permission bit, so fake staging
    // (`EnvSwapGuard::stage_fake`) and its tests stay unix-only.

    #[test]
    #[cfg(unix)]
    fn execution_verdict_refuses_a_present_but_unspawnable_binary() {
        let _guard = EnvSwapGuard::stage_fake("lark-cli", false);
        let outcome = ensure_cli_execution_verdict(ConnectorKind::Feishu.spec(), OutputMode::Human);
        let error = outcome.expect_err("an unexecutable binary must not pass the verdict");
        assert!(
            error.to_string().contains("will not execute"),
            "the refusal must name the real state: {error}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn execution_verdict_reports_success_once_the_binary_runs() {
        let _guard = EnvSwapGuard::stage_fake("lark-cli", true);
        let outcome = ensure_cli_execution_verdict(ConnectorKind::Feishu.spec(), OutputMode::Human);
        outcome.expect("an executable binary must pass the verdict");
    }

    /// `download_https`' stale-`.part` pre-clean is one best-effort stdlib
    /// call (`let _ = std::fs::remove_file(&part);` — the crashed-debris
    /// unlink of round-35 M2), so what is worth pinning here is exactly the
    /// two std semantics the surrounding defence relies on: a planted
    /// symlink is unlinked ITSELF, never followed (the symlink-plant defense
    /// stays intact and the exclusive `create_new` below still refuses any
    /// entry the pre-clean did not remove), and a planted directory is NOT
    /// recursed into (the removal fails best-effort, and the exclusive
    /// create then fails loudly with the path named — the safe direction).
    #[test]
    fn stale_part_preclean_unlinks_links_without_following_and_leaves_directories() {
        let workspace = unique_temp_root("pinvou-cli-connectors-part-preclean");
        std::fs::create_dir_all(&workspace).expect("test workspace");
        // A directory at the path is not download debris; the best-effort
        // removal must not recurse.
        let dir_part = workspace.join("tmeet-1.2.3.tar.gz.part");
        std::fs::create_dir(&dir_part).expect("plant the directory");
        let _ = std::fs::remove_file(&dir_part);
        assert!(
            dir_part.is_dir(),
            "the directory must be left for create_new to refuse"
        );
        // `remove_file` unlinks the LINK, never its target.
        #[cfg(unix)]
        {
            let victim = workspace.join("victim.txt");
            std::fs::write(&victim, b"keep").expect("seed the victim");
            let link_part = workspace.join("feishu-1.2.3.tar.gz.part");
            std::os::unix::fs::symlink(&victim, &link_part).expect("plant the symlink");
            let _ = std::fs::remove_file(&link_part);
            assert!(!link_part.exists(), "the planted link must be unlinked");
            assert_eq!(
                std::fs::read(&victim).expect("the victim must stay readable"),
                b"keep",
                "the planted link's target must survive untouched"
            );
        }
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[test]
    fn ima_error_redaction_removes_the_exact_credential_values() {
        // A misbehaving validation endpoint can echo the request material in
        // `msg`; the exact client id / api key must be gone even when the
        // heuristic `redact_secret` would not flag them (short, unprefixed).
        let message =
            "authentication failed for client id ima-client-1 and api key ima-key-2".to_owned();
        let redacted = redact_ima_known_credentials(message, "ima-client-1", "ima-key-2");
        assert!(!redacted.contains("ima-client-1"), "{redacted}");
        assert!(!redacted.contains("ima-key-2"), "{redacted}");
        assert!(redacted.contains("[REDACTED]"), "{redacted}");
    }

    #[test]
    fn ima_error_redaction_keeps_the_gui_quoted_form() {
        // GUI parity (`ima.rs::redact_known_credentials`): the JSON-quoted
        // echo in a serialized payload is replaced without corrupting the
        // surrounding text.
        let message = r#"{"error":"client_id ima-client-1 rejected"}"#.to_owned();
        let redacted = redact_ima_known_credentials(message, "ima-client-1", "api-key-ignored");
        assert!(!redacted.contains("ima-client-1"), "{redacted}");
        assert!(redacted.contains("rejected"), "{redacted}");
    }

    #[test]
    fn drain_for_url_drains_past_the_cap_and_reaches_eof() {
        // A drainer that only kept the capped prefix would leave a writer
        // blocked on a full pipe — the exact "healthy vendor misreported as
        // timed out" failure `run_cli_bounded`'s drain-past-cap discipline
        // exists to prevent. The input is newline-free (the hostile single
        // giant line) and longer than the cap: the drainer must consume the
        // WHOLE stream and finish, not stop at the cap.
        struct Counting {
            inner: std::io::Cursor<Vec<u8>>,
            read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl std::io::Read for Counting {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.read.fetch_add(n, std::sync::atomic::Ordering::SeqCst);
                Ok(n)
            }
        }
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let total = LOGIN_DRAIN_CAP_BYTES as usize + 4096;
        let counter = Counting {
            inner: std::io::Cursor::new(vec![b'x'; total]),
            read: std::sync::Arc::clone(&read),
        };
        let (tx, _rx) = mpsc::channel::<LoginStreamEvent>();
        let drain = drain_for_url(ConnectorKind::Dingtalk.spec(), counter, tx);
        drain
            .join()
            .expect("drainer must reach EOF past the cap instead of blocking forever");
        assert_eq!(
            read.load(std::sync::atomic::Ordering::SeqCst),
            total,
            "the drainer must consume the whole stream, not stop at the cap"
        );
    }

    #[test]
    fn drain_for_url_forwards_code_and_url_and_mirrors_every_line_as_a_log() {
        let (tx, rx) = mpsc::channel::<LoginStreamEvent>();
        let input: &[u8] = b"noise\nUser Code: ZXCV1234\nvisit https://login.dingtalk.com/oauth/authorize?x=1 now\n";
        let drain = drain_for_url(ConnectorKind::Dingtalk.spec(), input, tx);
        let mut logs = Vec::new();
        let mut code = None;
        let mut url = None;
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
            match event {
                LoginStreamEvent::Log(line) => logs.push(line),
                LoginStreamEvent::Code(found) => code = Some(found),
                LoginStreamEvent::Url(found) => url = Some(found),
            }
        }
        assert_eq!(code.as_deref(), Some("ZXCV1234"));
        assert_eq!(
            url.as_deref(),
            Some("https://login.dingtalk.com/oauth/authorize?x=1")
        );
        // Every non-blank line is also mirrored as a `Log` so the caller can
        // keep a bounded tail for the failure message; a line that matches
        // nothing (`noise`) is exactly the kind the vendor puts its failure
        // reason on, so it may not be dropped.
        assert_eq!(logs.len(), 3, "{logs:?}");
        assert_eq!(logs[0], "noise");
        drain.join().expect("drainer thread must not panic");
    }

    /// `member_path_is_safe` is the tar lane's one gatekeeper: every
    /// non-normal component must be refused so a traversal- or root-shaped
    /// member name can never reach `tar` as an extraction target, while
    /// ordinary nested and `.`-relative names stay selectable (the connector
    /// archives lay the binary out in nested directories).
    #[test]
    fn member_path_is_safe_rejects_every_non_normal_component() {
        // Selectable: normal components, nesting, and `.`-relative names.
        assert!(member_path_is_safe("payload/spool/wecom-cli"));
        assert!(member_path_is_safe("wecom-cli"));
        assert!(member_path_is_safe("./payload/wecom-cli"));
        assert!(member_path_is_safe("payload/./wecom-cli"));
        // Refused: parent traversal in every position, absolute roots,
        // Windows drive prefixes (backslash check: unix `Path` parses
        // `C:\Windows` as one Normal component, so the components check
        // alone would pass Windows-shaped names through), and an empty
        // name. (`~` is NOT refused: it is a Normal component that tar
        // receives as a literal operand — no shell expansion happens on
        // this path, so it cannot steer extraction anywhere.)
        for entry in [
            "../../etc/passwd",
            "a/../../b",
            "payload/..",
            "../x",
            "/abs/wecom-cli",
            "C:\\Windows\\system32\\wecom-cli",
            "\\\\server\\share\\wecom-cli",
            "",
        ] {
            assert!(
                !member_path_is_safe(entry),
                "`{entry}` must never be handed to tar as an extraction target"
            );
        }
    }

    /// The listing feed skips (not merely unselects) traversal-shaped member
    /// lines — the wanted file name could otherwise be reached through a
    /// `..` chain on an archive that also carries a same-named nested file.
    /// Drives the REAL `extract_member` (both production children) against a
    /// hand-built archive carrying both shapes under one wanted file name,
    /// traversal-shaped first — the exact list `find` would fall for without
    /// the filter — and pins that the SAFE member's bytes are what land.
    #[test]
    fn listing_selection_prefers_a_safe_member_over_traversal_shaped_ones() {
        // Round-48 review: soft-skip on a tar-less host like the sibling
        // separator test does — the assertion needs a real tar.
        if std::process::Command::new("tar")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping tar selection test: tar binary not available");
            return;
        }
        let workspace = unique_temp_root("pinvou-cli-connectors-safe-select");
        // The archive is written as raw ustar bytes because no tar create can
        // produce this fixture: GNU tar strips every leading component chain
        // that ends in `..` at create time ("Removing leading `a/b/../../'
        // from member names"), so a tar-built bait would come out with a
        // clean, selectable name on Linux and the scenario would silently
        // degenerate. Bait first — the exact list `find` would fall for.
        let mut archive_bytes = Vec::new();
        append_ustar_member(&mut archive_bytes, "../../wecom-cli", b"traversal-bait");
        append_ustar_member(&mut archive_bytes, "safe/dir/wecom-cli", b"safe-binary");
        // Two zero blocks end the archive; the reader stops there.
        archive_bytes.extend_from_slice(&[0u8; 1024]);
        let archive = workspace.join("a.tar");
        std::fs::create_dir_all(&workspace).expect("test workspace");
        std::fs::write(&archive, &archive_bytes).expect("write the hand-built archive");
        let target = workspace.join("out");
        std::fs::create_dir_all(&target).expect("target dir");
        extract_member(&archive, "wecom-cli", &target)
            .expect("the safe member must extract past the traversal-shaped sibling");
        assert_eq!(
            std::fs::read(target.join("wecom-cli")).expect("extracted member lands under target"),
            b"safe-binary" as &[u8],
            "the SAFE member must be selected; the traversal-shaped bait must never win"
        );
        let _ = std::fs::remove_dir_all(&workspace);
    }

    /// Appends one minimal ustar member (header + `contents`, padded to the
    /// 512-byte block) to `out`. Header layout per POSIX.1-1988; the checksum
    /// is the byte sum over the header with its own field counted as eight
    /// spaces, written as six octal digits, NUL, space.
    fn append_ustar_member(out: &mut Vec<u8>, name: &str, contents: &[u8]) {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..107].copy_from_slice(b"0000644"); // mode
        header[108..115].copy_from_slice(b"0000000"); // uid
        header[116..123].copy_from_slice(b"0000000"); // gid
        header[124..124 + 12].copy_from_slice(format!("{:011o}\0", contents.len()).as_bytes());
        header[136..147].copy_from_slice(b"00000000000"); // mtime 0
        header[156] = b'0'; // typeflag: regular file
        header[257..262].copy_from_slice(b"ustar");
        header[263..265].copy_from_slice(b"00");
        header[148..156].copy_from_slice(b"        ");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(contents);
        let padding = (512 - contents.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, padding));
    }

    /// Both tar child constructions must carry the `--` operator separator
    /// before any operand the archive controls, so a member whose name begins
    /// with a dash is treated as an operand, not parsed as options. Runs the
    /// REAL `extract_member` (both production children: the `-tf` listing and
    /// the `-xOf` extraction) against a hand-built archive whose wanted
    /// member is dash-prefixed — the exact shape that flips from extracted
    /// to option-parsed without the separator, verified live against bsdtar:
    /// `-xOf a.tar -- -dashmember.txt` extracts, `-xOf a.tar -dashmember.txt`
    /// prints a usage screen and exits 1.
    #[test]
    fn tar_children_carry_the_operand_separator_after_the_archive() {
        // Round-48 review: soft-skip on a tar-less host like the sibling
        // `run_with_timeout` tests do — the assertion needs a real tar.
        if std::process::Command::new("tar")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping tar separator test: tar binary not available");
            return;
        }
        let workspace = unique_temp_root("pinvou-cli-connectors-tar-sep");
        std::fs::create_dir_all(&workspace).expect("test workspace");
        let archive = workspace.join("a.tar");
        let member = "-dashmember.txt";
        let contents = b"separator-works";
        std::fs::write(workspace.join(member), contents).expect("seed the member file");
        // Create with a separator (same reason: tar -c would parse the
        // dash-prefixed name as options without one).
        let create = Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("--")
            .arg(member)
            .current_dir(&workspace)
            .output()
            .expect("tar create must run");
        assert!(create.status.success(), "tar create: {create:?}");
        let target = workspace.join("out");
        std::fs::create_dir_all(&target).expect("target dir");
        extract_member(&archive, member, &target)
            .expect("the dash-prefixed member must extract through the production argv with `--`");
        assert_eq!(
            std::fs::read(target.join(member)).expect("extracted member lands under target"),
            contents
        );
        let _ = std::fs::remove_dir_all(&workspace);
    }

    /// The tail must never carry credential material: the redaction mirrors
    /// `connector_cli::safe_auth_log_line`, including its per-connector
    /// `redact_bare_token` split — the GUI's shared drain passes `false` for
    /// EVERY connector (feishu/wecom ordinary lines carry token-shaped FIELD
    /// names), and only tmeet's own drain passes `true`.
    #[test]
    fn safe_auth_log_line_mirrors_the_gui_redaction() {
        assert_eq!(
            safe_auth_log_line("access_token=secret", false).as_deref(),
            Some("[redacted credential line]")
        );
        assert_eq!(
            safe_auth_log_line("Authorization: Bearer secret", false).as_deref(),
            Some("[redacted credential line]")
        );
        assert_eq!(
            safe_auth_log_line("  hello  ", false).as_deref(),
            Some("hello")
        );
        assert_eq!(safe_auth_log_line("   ", false), None);
        // A bare `token` word: kept for dingtalk (its ordinary JSON lines
        // carry camelCase token FIELD names and the fallback would swallow
        // every one of them), redacted everywhere else.
        assert_eq!(
            safe_auth_log_line("refreshing the token now", false).as_deref(),
            Some("refreshing the token now")
        );
        assert_eq!(
            safe_auth_log_line("refreshing the token now", true).as_deref(),
            Some("[redacted credential line]")
        );
        assert!(!redact_bare_token_for(ConnectorKind::Dingtalk.spec()));
        // feishu/wecom stay at `false` with the GUI's shared drain; only
        // tmeet opts in.
        assert!(!redact_bare_token_for(ConnectorKind::Feishu.spec()));
        assert!(!redact_bare_token_for(ConnectorKind::Wecom.spec()));
        assert!(redact_bare_token_for(ConnectorKind::Tmeet.spec()));

        // The auth-domain matcher is host-suffix based, so the feishu spec
        // must carry REGISTRABLE domains: the GUI's bare labels ("feishu")
        // can never suffix-match open.feishu.cn, and the phase-1 register
        // URL was silently dropped (the BLOCKER this pins).
        let domains = ConnectorKind::Feishu.spec().auth_domains;
        assert!(url_host_matches_auth_domain(
            "https://open.feishu.cn/app?ticket=reg",
            domains
        ));
        assert!(url_host_matches_auth_domain(
            "https://accounts.feishu.cn/authorize?x=1",
            domains
        ));
        assert!(url_host_matches_auth_domain(
            "https://open.larksuite.com/app?ticket=reg",
            domains
        ));
        // A lookalike host is still rejected: suffix semantics, not substring.
        assert!(!url_host_matches_auth_domain(
            "https://evil.example.com/feishu-phish",
            domains
        ));

        // Truncation is by chars, not bytes: the vendor CLIs emit Chinese
        // diagnostics and a byte slice would split a code point.
        let long: String = "字".repeat(400);
        assert_eq!(
            safe_auth_log_line(&long, false).map(|line| line.chars().count()),
            Some(320)
        );
    }

    // ── install-lock refusal message (round-45 error-code convention) ───
    // Both lanes that take the cross-process install lock build the refusal
    // through `install_lock_unavailable`; the contention lane itself cannot
    // be driven by a test (the acquire is a blocking flock by design, so a
    // held lock makes the loser WAIT — see the helper's doc comment), so the
    // code prefix is pinned on the one seam both call sites share. Reverting
    // either call site to a hand-rolled human phrase fails this test only if
    // the seam is kept, and the contract test
    // `connectors_enable_failure_lane_reports_the_code_prefix_first` covers
    // the family's code-first shape end to end on a drivable lane.

    #[test]
    fn install_lock_refusal_carries_the_code_prefix() {
        let error = install_lock_unavailable("flock: resource temporarily unavailable");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        let message = error.to_string();
        assert!(
            message.starts_with("connectors_install_lock_unavailable:"),
            "the refusal must lead with the family error code: {message}"
        );
        // Only the prefix changed: the human explanation (and the underlying
        // OS error) stays behind the code.
        assert!(
            message.contains(
                "cannot acquire the install lock: flock: resource temporarily \
                              unavailable"
            ),
            "the human explanation must survive behind the code: {message}"
        );
    }

    // ── install-lock open failures carry the code (round-50 review) ─────
    // The directory-create and open arms of `open_install_lock` are drivable
    // without any privilege games: `open_family_lock_file` resolves the home
    // through `PINVOU3_HOME`, so a FILE standing in for `locks/` forces the
    // create arm and a DIRECTORY at the lock path forces the open arm (a
    // directory cannot be opened for writing on any platform). Both must
    // lead with the same `connectors_install_lock_unavailable` code the
    // acquire arm pins above — a script matching the documented code must
    // not depend on WHICH lock step failed.

    #[test]
    fn install_lock_dir_create_failure_carries_the_code_prefix() {
        let guard = EnvSwapGuard::stage_home("dir-arm");
        // A FILE at the locks path: create_dir_all cannot create the
        // directory, which is the CreateDir arm.
        std::fs::write(guard.cleanup_dirs[0].join("locks"), b"not a directory").unwrap();
        let error = match open_install_lock() {
            Ok(_) => panic!("a file standing in for locks/ must fail the create arm"),
            Err(error) => error,
        };
        let message = error.to_string();
        assert!(
            message.starts_with("connectors_install_lock_unavailable:"),
            "the create arm must lead with the family error code: {message}"
        );
        assert!(
            message.contains("cannot create the connector lock directory"),
            "the human explanation must survive behind the code: {message}"
        );
    }

    #[test]
    fn install_lock_file_open_failure_carries_the_code_prefix() {
        let guard = EnvSwapGuard::stage_home("open-arm");
        // A DIRECTORY at the lock path: create_dir_all succeeds, the open
        // cannot — the Open arm, deterministically and on every platform.
        std::fs::create_dir_all(
            guard.cleanup_dirs[0]
                .join("locks")
                .join("connector-install.lock"),
        )
        .unwrap();
        let error = match open_install_lock() {
            Ok(_) => panic!("a directory at the lock path must fail the open arm"),
            Err(error) => error,
        };
        let message = error.to_string();
        assert!(
            message.starts_with("connectors_install_lock_unavailable:"),
            "the open arm must lead with the family error code: {message}"
        );
        assert!(
            message.contains("cannot open the install lock"),
            "the human explanation must survive behind the code: {message}"
        );
    }

    // ── wecom Windows home precedence (round-50 review) ──────────────────
    // The Windows arm used to resolve USERPROFILE → HOME only, skipping the
    // GUI's `user_home_dir` middle tier (HOMEDRIVE+HOMEPATH) its own comment
    // claimed parity with. The helper is pure, so the whole precedence
    // table is pinned on every platform the tests build on.

    #[test]
    fn wecom_windows_home_follows_the_gui_tier_order() {
        // All four set: USERPROFILE wins outright.
        assert_eq!(
            wecom_windows_home(
                Some(r"C:\Users\profile"),
                Some(r"C:\Users\home"),
                Some("C:"),
                Some(r"\Users\drivepath"),
            ),
            Some(PathBuf::from(r"C:\Users\profile"))
        );
        // USERPROFILE unset: the HOMEDRIVE+HOMEPATH join outranks HOME —
        // the middle tier the old two-tier fallback skipped.
        assert_eq!(
            wecom_windows_home(
                None,
                Some(r"C:\Users\home"),
                Some("C:"),
                Some(r"\Users\drivepath"),
            ),
            Some(PathBuf::from(r"C:\Users\drivepath"))
        );
        // HOMEPATH missing: the join needs BOTH halves, so HOME answers.
        assert_eq!(
            wecom_windows_home(None, Some(r"C:\Users\home"), Some("C:"), None),
            Some(PathBuf::from(r"C:\Users\home"))
        );
        // Nothing set: None — the caller renders the error (no temp-dir
        // fallback: the directory feeds a destructive remove_dir_all).
        assert_eq!(wecom_windows_home(None, None, None, None), None);
    }

    #[test]
    fn wecom_windows_home_blank_values_do_not_qualify_as_a_tier() {
        // The GUI's trim check: a set-but-blank USERPROFILE falls through
        // to the next tier instead of winning with an empty path.
        assert_eq!(
            wecom_windows_home(Some("   "), None, Some("C:"), Some(r"\Users\drivepath")),
            Some(PathBuf::from(r"C:\Users\drivepath"))
        );
        // Both halves set but the JOIN trims empty: the tier does not
        // answer either.
        assert_eq!(
            wecom_windows_home(None, Some(r"C:\Users\home"), Some(""), Some("  ")),
            Some(PathBuf::from(r"C:\Users\home"))
        );
    }

    // ── dead-pid install debris sweep (round-45) ─────────────────────────
    // A signal-killed install never unwinds, so its extract/staging cleanup
    // closures never run; only the current pid's paths are pre-cleaned by
    // the ensure path. The sweeper is the unit: entries whose
    // `-extract-<pid>` / `.installing-<pid>` suffix names a pid the kernel
    // no longer has are removed, everything else survives.

    #[cfg(unix)]
    fn debris_fixture(label: &str) -> PathBuf {
        let path = unique_temp_root(&format!("pinvou-connectors-debris-{label}"));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    #[cfg(unix)]
    fn sweep_removes_debris_whose_pid_the_kernel_no_longer_has() {
        let dir = debris_fixture("dead");
        // Far above every platform's pid range (macOS caps at 99999, Linux
        // at pid_max ≤ 2^22), so the pid cannot be alive — and pid 0 must
        // never appear here: kill(0, 0) probes the caller's whole process
        // group, so a "pid 0" fixture would say nothing about the sweep.
        let dead_dir = dir.join("dws-extract-99999999");
        std::fs::create_dir_all(&dead_dir).unwrap();
        let dead_file = dir.join(".dws.installing-99999999");
        std::fs::write(&dead_file, b"partial binary").unwrap();

        sweep_dead_pid_debris(&dir);

        assert!(
            !dead_dir.exists(),
            "a dead pid's extract directory must be swept"
        );
        assert!(
            !dead_file.exists(),
            "a dead pid's staging file must be swept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn sweep_leaves_the_current_process_debris_and_non_matching_entries() {
        let dir = debris_fixture("alive");
        let current = std::process::id();
        let live_dir = dir.join(format!("dws-extract-{current}"));
        std::fs::create_dir_all(&live_dir).unwrap();
        let live_file = dir.join(format!(".dws.installing-{current}"));
        std::fs::write(&live_file, b"partial binary").unwrap();
        // Non-matching siblings: the real binary the version dir also holds,
        // and a debris-shaped name whose suffix is not a pid.
        let unrelated = dir.join("dws");
        std::fs::write(&unrelated, b"binary").unwrap();
        let not_a_pid = dir.join("dws-extract-notapid");
        std::fs::write(&not_a_pid, b"binary").unwrap();

        sweep_dead_pid_debris(&dir);

        assert!(
            live_dir.exists(),
            "the current pid's extract debris must survive its own run's sweep"
        );
        assert!(
            live_file.exists(),
            "the current pid's staging debris must survive its own run's sweep"
        );
        assert!(
            unrelated.exists(),
            "an entry without a debris suffix must survive the sweep"
        );
        assert!(
            not_a_pid.exists(),
            "a debris-shaped name with no pid digits must survive the sweep"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── version-parse arms + spec parity (round-52 review) ──────────────

    /// `TMEET_NPM_SPEC` is imported from the feature layer together with
    /// `TMEET_MIN_VERSION` (the install AND upgrade gate), so a GUI-side
    /// spec bump now moves this crate's install lane by construction. This
    /// pin keeps the underlying invariant visible from the CLI side: the
    /// spec's version suffix must parse to exactly the imported floor, so a
    /// floor raise that forgets the spec turns red HERE too instead of only
    /// in the app's own parity test — the freshly installed CLI would fail
    /// the new floor and every connect would answer "upgrade required"
    /// forever.
    #[test]
    fn tmeet_npm_spec_version_matches_the_imported_min_version_floor() {
        let suffix = TMEET_NPM_SPEC
            .rsplit('@')
            .next()
            .expect("the spec carries an @version suffix");
        let parsed =
            parse_semver3(suffix).unwrap_or_else(|| panic!("'{suffix}' must be a semver3"));
        assert_eq!(
            parsed, TMEET_MIN_VERSION,
            "TMEET_NPM_SPEC must pin exactly the imported TMEET_MIN_VERSION floor; \
             raise TMEET_NPM_SPEC in the same change as the GUI floor"
        );
        // And the package half is untouched — only the version may move.
        assert!(
            TMEET_NPM_SPEC.starts_with("@tencentcloud/tmeet@"),
            "the spec must keep installing the tmeet package: {TMEET_NPM_SPEC}"
        );
    }

    /// Each per-connector `--version` parse arm at the odd output shape it
    /// exists for, plus the shared default's leading-numeric-noise behavior.
    /// The arms mirror the GUI's per-connector parsers; a refactor that
    /// collapses them to one `parse_semver3` call passes the happy paths and
    /// silently misparses exactly these shapes.
    #[test]
    fn semver_from_stream_matches_each_connector_version_shape() {
        // wecom: the version is the token AFTER the one containing
        // `wecom-cli`, with build-timestamp noise around it — a plain
        // whole-output parse would answer the timestamp (`wecom-cli 1.1.0
        // (wecom 2026-08-17T03:14:38Z 889c555)` is the real 1.1.0+ shape).
        let wecom = ConnectorKind::Wecom.spec();
        assert_eq!(
            semver_from_stream(
                wecom,
                "wecom-cli 1.2.3 (wecom 2026-08-17T03:14:38Z 889c555)"
            ),
            Some((1, 2, 3)),
            "the token after the wecom-cli token is the version"
        );
        assert_eq!(
            semver_from_stream(wecom, "1.9.9 noise wecom-cli  0.2.1"),
            Some((0, 2, 1)),
            "position, not order, selects the version token"
        );
        assert_eq!(
            semver_from_stream(wecom, "no marker here 1.2.3"),
            None,
            "without the marker the arm refuses instead of guessing"
        );

        // tmeet: skip to the `version` marker, then the first
        // digit-or-`v` run, then strip a `v` prefix — the banner puts
        // package/scope text (which parses as numbers) BEFORE the version.
        let tmeet = ConnectorKind::Tmeet.spec();
        assert_eq!(
            semver_from_stream(tmeet, "@tencentcloud/tmeet version v1.0.18"),
            Some((1, 0, 18)),
            "the marker skip survives a v-prefixed version"
        );
        assert_eq!(
            semver_from_stream(tmeet, "TMEET VERSION 2.3.4"),
            Some((2, 3, 4)),
            "the marker match is case-insensitive"
        );
        assert_eq!(
            semver_from_stream(tmeet, "tmeet 9.9.9"),
            Some((9, 9, 9)),
            "without a `version` marker the scan starts at 0 and answers the \
             first number (the GUI parses both streams the same way)"
        );

        // feishu/dingtalk take the default arm: a whole-output three-segment
        // parse from the FIRST numeric run. Leading numeric noise therefore
        // wins over a later real version — current behavior, documented
        // here so a change to it is a decision, not an accident (dingtalk
        // is version-ungated; feishu's floor sits at the first number).
        let feishu = ConnectorKind::Feishu.spec();
        assert_eq!(
            semver_from_stream(feishu, "2024.01.09 lark-cli 1.0.95"),
            Some((2024, 1, 9)),
            "the default arm answers the leading numeric run, noise included"
        );
        assert_eq!(
            semver_from_stream(feishu, "lark-cli version 1.0.95"),
            Some((1, 0, 95)),
            "the happy path still parses the real version"
        );
    }

    /// The timeout error redacts the `--device-code` value BY EXACT VALUE
    /// before the heuristic pass: a short device code is not
    /// secret-shaped, so the heuristic alone would echo it back in the
    /// `timed out` error the user pastes into an issue.
    #[test]
    fn redact_argv_pairing_strips_the_device_code_value_from_the_error_text() {
        // Short, non-secret-shaped: survives `redact_secret`'s heuristic,
        // must still be gone by exact-value strip.
        let redacted =
            redact_argv_pairing(&["connect", "--device-code", "abc123", "--timeout", "30"]);
        assert!(
            !redacted.contains("abc123"),
            "the exact device-code value must not survive: {redacted}"
        );
        assert!(
            redacted.contains("[REDACTED]"),
            "the value is replaced by the redaction marker: {redacted}"
        );
        // The rest of the argv stays readable (the error must keep its
        // shape and its non-pairing values).
        assert!(
            redacted.contains("connect") && redacted.contains("30"),
            "unrelated argv must survive: {redacted}"
        );
        // Secret-shaped values keep the heuristic as the second net.
        let redacted =
            redact_argv_pairing(&["connect", "--device-code", "sk-live-pasted-literal-987654"]);
        assert!(
            !redacted.contains("sk-live-pasted-literal-987654"),
            "a secret-shaped value must not survive either: {redacted}"
        );
    }

    /// The CLI arm of the composer toggle's P2: an explicit `connectors
    /// enable` names its target as the write's toggle intent, so the same
    /// locked write commits the standing connect grant's ownership token.
    /// The reachable cohort is the stale-snapshot shape — the store already
    /// agrees with the enable (connect A's gesture grant lifted the
    /// no-ledger row), so no row delta exists to carry the decision and only
    /// the declared intent distinguishes this verdict from an unrelated
    /// write. Without the commit, A's materialization failure revokes
    /// through the still-standing token (its ownership predicate, pinned in
    /// the scope layer's tests) and restores the lifted row over the ON this
    /// command just persisted.
    #[test]
    fn connectors_enable_commits_the_standing_connect_grant_it_accepts() {
        // Lock first, fixture second: the fixture's Drop restores the
        // previous PINVOU3_HOME while the lock is still held.
        let _env_lock = crate::support::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = crate::support::test_support::TempHome::new("connectors-enable-grant");
        let store = home.join("disabled_bundles.json");
        std::fs::write(
            &store,
            r#"{"scopes":{"plain":["feishu"]},"initialized":["plain"]}"#,
        )
        .unwrap();

        // Connect A's gesture grant through the same gated entry the CLI
        // connect drives: it lifts plain's explicit row and lands grant +
        // ownership token; A's materialization is now in flight.
        let grant_a =
            pinvou3_lib::features::marketplace::deny_first_register_connector("feishu", true)
                .unwrap();
        assert!(
            grant_a.granted && grant_a.lifted_scopes.iter().any(|key| key == "plain"),
            "fixture: the gesture grants and lifts plain's row: {grant_a:?}"
        );

        // The CLI enable through the real command writer; the probe, gate,
        // and skill lanes behind the save are report-only for an enable and
        // write nothing.
        set_enabled(ConnectorKind::Feishu, true, OutputMode::Json)
            .expect("the enable must succeed");
        let persisted = pinvou3_lib::features::marketplace::load_disabled_bundles_for(
            pinvou3_lib::features::marketplace::ConnectorScope::Plain,
        );
        assert!(
            !persisted.iter().any(|id| id == "feishu"),
            "the enable must read back ON: {persisted:?}"
        );

        // The verdict is defended: the ownership token is consumed in the
        // same write, so A's compensating revoke — which matches only while
        // its token still stands — has nothing left to match. The commit is
        // token-only: the grant itself stays standing behind the accepted ON
        // and the lifted row stays absent.
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        assert!(
            file["connect_grant_tokens"].get("feishu").is_none(),
            "the CLI enable must commit the standing ownership token: {file}"
        );
        assert!(
            file["connect_granted"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
            "the commit is token-only: the grant stands behind the accepted ON: {file}"
        );
        assert!(
            !file["scopes"]["plain"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
            "the lifted row must stay absent behind the accepted ON: {file}"
        );
        // The production ownership predicate the compensating revoke
        // evaluates, driven through the pub commit entry (the bare revoke is
        // deliberately crate-internal): the older connect's pending
        // compensation no longer matches the state the enable left behind.
        assert_eq!(
            pinvou3_lib::features::marketplace::commit_relied_connect_grant(
                "feishu",
                &grant_a.grant_token
            )
            .unwrap(),
            pinvou3_lib::features::marketplace::ReliedGrantCommit::Superseded,
            "the older connect's compensation must no longer match the token the enable committed"
        );
    }

    /// Round-11 review P2: a completion that captured A's token must not
    /// secure (or report) success while the standing grant belongs to a
    /// newer in-flight operation C. The commit reports ReplacementPending
    /// without writing, leaving C's pending compensation armed — the CLI
    /// connect fails instead of reporting a connection whose consent C can
    /// still strip. (The compensating revoke is deliberately crate-internal
    /// to pinvou3_lib; the store rewrite below stands in for exactly the
    /// state A's revoke leaves — grant, ledger, and token gone.)
    #[test]
    fn commit_declines_a_rollback_capable_replacement_grant() {
        let _env_lock = crate::support::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = crate::support::test_support::TempHome::new("connectors-replacement-pending");
        let store = home.join("disabled_bundles.json");

        // Connect A grants on the fresh home; B's gate (the same gated entry
        // the connect drives) captures A's standing token.
        let grant_a =
            pinvou3_lib::features::marketplace::deny_first_register_connector("feishu", true)
                .unwrap();
        assert!(grant_a.granted, "fixture: A's connect grants");
        let gate_b =
            pinvou3_lib::features::marketplace::deny_first_register_connector("feishu", true)
                .unwrap();
        assert!(
            !gate_b.granted && gate_b.relied_grant_token == grant_a.grant_token,
            "fixture: B relies on A's grant: {gate_b:?}"
        );

        // A's materialization fails (the store rewrite = the crate-internal
        // revoke's end state), then C reconnects and grants afresh under a
        // NEW pending token — its materialization is now the one in flight.
        std::fs::write(&store, r#"{"scopes":{"plain":[]},"initialized":["plain"]}"#).unwrap();
        let grant_c =
            pinvou3_lib::features::marketplace::deny_first_register_connector("feishu", true)
                .unwrap();
        assert!(
            grant_c.granted && grant_c.grant_token != grant_a.grant_token,
            "fixture: C re-grants afresh under a new pending token: {grant_c:?}"
        );

        // B's completion commits the token it captured: the commit must
        // decline without writing — C's compensation stays armed.
        let commit = pinvou3_lib::features::marketplace::commit_relied_connect_grant(
            "feishu",
            &gate_b.relied_grant_token,
        )
        .unwrap();
        assert_eq!(
            commit,
            pinvou3_lib::features::marketplace::ReliedGrantCommit::ReplacementPending,
            "the commit must report the rollback-capable replacement, not secured consent"
        );
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        assert_eq!(
            file["connect_grant_tokens"]["feishu"],
            serde_json::json!(grant_c.grant_token),
            "the declined commit must leave C's pending compensation armed: {file}"
        );
        assert!(
            file["connect_granted"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
            "C's grant stands behind B's declined completion: {file}"
        );
    }
}
