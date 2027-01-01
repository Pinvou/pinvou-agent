//! `code` family: the GUI's Code mode surface (ACP agents, providers,
//! code sessions, workspace browsing, checkpoints), mirroring
//! `pinvou3-app/src-tauri/src/app/commands/{codex,acp_providers,checkpoints}.rs`.
//!
//! Data access mapping (feature layer reached directly; no Tauri host):
//! - agents/catalog → `codex_acp::AcpPool::agent_catalog()` (the static
//!   registry the GUI list command renders) plus a local PATH/`--version`
//!   CLI probe mirroring `features::codex_acp::{runtime,login}` (those
//!   helpers are `pub(super)` and unreachable from the CLI crate).
//! - providers → `codex_acp::ProviderManager`, the exact orchestration the
//!   GUI provider commands call (`acp-providers.json` + system credential
//!   store + per-CLI config writers).
//! - sessions → `SessionStore` + `SessionAgentStore` (`session-agents.json`)
//!   with the same code-session filter as `list_codex_acp_sessions`, and the
//!   persisted `acp-timeline.jsonl` behind `AcpPool::timeline`.
//! - workspace → read-only ops (list/search/preview/changes/branches) call
//!   `features::codex_acp::workspace` directly and serialize its types, so
//!   CLI output is byte-identical to the GUI's. Two pieces stay local: the
//!   per-file/whole-workspace diff mirror (bounded untracked reads, English
//!   copy, whole-workspace composition — differentially pinned against the
//!   app module by a contract test) and `workspace checkout` (cross-process
//!   locks, an explicit `--yes` gate, and commit-identity hardening are
//!   CLI-specific value). Every git call of these lanes runs with the GUI's
//!   environment handling — ambient redirection variables stripped, the
//!   user's `~/.gitconfig`/`/etc/gitconfig` honoured — because they act on
//!   the user's real working tree. Path validation stays a CLI pre-check so
//!   escapes remain usage errors (exit 2).
//! - checkpoints → `features::code_checkpoints` public functions plus the
//!   `SessionStore` rewind sidecar methods, mirroring the
//!   `rewind_to_turn` / `undo_last_rewind` orchestration. User-turn counting
//!   goes through `code_checkpoints::count_user_turns_in_json`, which reads
//!   the transcript JSON through the engine's own era form
//!   (`user_turn_prompt_indices`; the single-message
//!   `is_user_turn_prompt` predicate it historically matched is retired)
//!   (the CLI cannot depend on the foundation crate directly, so the
//!   shared entry point lives in the app crate — no local approximation to
//!   drift).
//!
//! Concurrency: `checkpoints rewind` / `undo` and `workspace checkout`
//! serialize through a cross-process advisory lock under
//! `~/.pinvou3/locks/` (CLI×CLI). The GUI's busy guards are process-local
//! and cannot be observed from the CLI, so a GUI turn running on the same
//! session is not detectable — see the `checkpoints rewind` doc comment.
//! - run/permissions/respond → stable honest errors: driving the ACP adapter
//!   (async protocol client, adapter process, pending-permission store) is
//!   bound to the product host; the pending-permission store is process-local
//!   to the GUI's `AcpPool` and cannot be reached from another process.
//!
//! Exit codes: 0 success, 1 host failure, 2 usage error. JSON output is a
//! single serde_json line mirroring the GUI DTOs' own serialization (their
//! field casing varies — do not assume camelCase).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::support::{read_text_file_capped, render, require_yes, resolve_secret, success};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::code_checkpoints as checkpoints;
use pinvou3_lib::features::codex_acp::workspace;
use pinvou3_lib::features::codex_acp::{
    AcpAgentDescriptor, AcpPool, AcpProvidersView, AgentBackend, CLAUDE_MODEL_SLOTS,
    CodexWorkspaceKind, GIT_IDENTITY_KEYS, GIT_OVERRIDE_KEYS, MIN_CLAUDE_VERSION,
    MIN_CODEX_VERSION, MIN_KIMI_VERSION, ProviderManager, ProviderWireApi, SessionAgentStore,
    acp_session_model_name, version_at_least,
};
use pinvou3_lib::features::sessions::{SessionKind, SessionStore, is_aux_session_id};
use pinvou3_lib::platform::credential_store::{
    CredentialEditAction, CredentialStore, SystemCredentialStore,
};
use pinvou3_lib::platform::paths;
use wait_timeout::ChildExt;

const USAGE: &str = "usage: pinvou code <agents|login|logout|providers|sessions|workspace|checkpoints|run|permissions|respond> <subcommand>";

const AGENTS_USAGE: &str =
    "usage: pinvou code agents <list|status <agent>|install <agent>>  (agent: codex|claude|kimi)";
const LOGIN_USAGE: &str = "usage: pinvou code login <agent> [--code C|--code-env VAR|--code-stdin]  \
     (agent: codex|claude|kimi; the claude flow consumes an authorization code)";
const LOGOUT_USAGE: &str = "usage: pinvou code logout <agent> --yes  (agent: codex|claude|kimi)";

/// The providers usage string formats the claude model-slot list from the
/// imported `CLAUDE_MODEL_SLOTS` instead of spelling the slot ids out: the
/// pre-check error below and the store it mirrors both iterate that list, so
/// a hardcoded copy in the usage text was the one remaining place a slot
/// added app-side would silently fail to appear.
fn providers_usage() -> String {
    let slots: Vec<&str> = CLAUDE_MODEL_SLOTS.iter().map(|(slot, _)| *slot).collect();
    format!(
        "usage: pinvou code providers <list [--agent A]|add --agent A --name N --base-url U \
         [--wire-api anthropic|openai|kimi (aliases: openai_compatible|chat)] [--model M] \
         [--model-slot SLOT=M]... [--context-window N] \
         (--api-key-env V|--api-key-stdin)|update <id> --agent A [--model M] \
         [--model-slot SLOT=M]... [--context-window N] \
         (--api-key-env V|--api-key-stdin|--delete-key --yes)|remove <id> --agent A --yes \
         |switch <agent> <provider-id>|switch-official <agent>|export --agent A [--output PATH] \
         |import --agent A <PATH>|probe <provider-id> --agent A>  \
         (claude --model-slot SLOT: {}; add requires every slot, a missing slot falls back to \
         official traffic)",
        slots.join("|"),
    )
}

const SESSIONS_USAGE: &str = "usage: pinvou code sessions <list|info <id>|timeline <id>>";
const WORKSPACE_USAGE: &str = "usage: pinvou code workspace <list <session> [path]|search <session> Q|preview <session> FILE|changes <session>|diff <session> [FILE]|branches <session>|checkout <session> BRANCH --mode carry|stash|commit [--message M] --yes>";
const CHECKPOINTS_USAGE: &str = "usage: pinvou code checkpoints <list <session>|diff <session> <checkpoint-id>|rewind <session> <turn> --yes|undo <session> --yes>";
/// Parse-time cap for `code run --timeout-secs`, identical to the library
/// clamp the wired consumers use (`MAX_TIMEOUT_SECS` in `agent_task.rs`, the
/// connect lanes in `connectors.rs`): the refusal must stay in lockstep so
/// the day the one-shot turn is wired, no new value class appears.
const CODE_RUN_TIMEOUT_SECS_MAX: u64 = 7 * 24 * 60 * 60;

const RUN_USAGE: &str = "usage: pinvou code run <agent> --workspace DIR (--prompt-file F|--prompt S) [--timeout-secs N]";
const PERMISSIONS_USAGE: &str = "usage: pinvou code permissions <session>";
const RESPOND_USAGE: &str = "usage: pinvou code respond <session> <request-id> <allow|deny>";

/// Minimum agent CLI versions enforced by the GUI runtime probes
/// (`features::codex_acp`): codex via `runtime::MIN_CODEX_VERSION`, claude/kimi
/// via `codex_acp::{MIN_CLAUDE_VERSION, MIN_KIMI_VERSION}`.
///
/// Direct references, not a mirror — the CLI consumes the same `pub` constants
/// the app's runtime probes and install gates use, so an app-side bump breaks
/// this build instead of silently diverging (the same discipline as
/// `workspace::{SEARCH_LIMIT, PREVIEW_LIMIT, DIFF_LIMIT}`).
const MIN_VERSIONS: [(&str, &str); 3] = [
    ("codex", MIN_CODEX_VERSION),
    ("claude", MIN_CLAUDE_VERSION),
    ("kimi", MIN_KIMI_VERSION),
];

// The claude model slot list is imported, not mirrored: the module-level use
// pulls `features::codex_acp::CLAUDE_MODEL_SLOTS` (the re-export of
// `providers::CLAUDE_MODEL_SLOTS` through the facade, the exact list
// `ProviderManager::save` enforces) into this module, pairing each slot id
// with the settings.json env variable it writes. `ProviderManager::save`
// requires a non-empty model for every one of them when it stores a claude
// provider; a missing slot makes Claude Code's sub-agent and helper calls
// fall back to official models (official traffic), which is why the store
// treats them as mandatory rather than optional. Iterating the imported list
// keeps this family's English pre-check automatically in step with the
// store, so a slot added there can never slip past this gate and surface the
// store's untranslated "<slot> is a required field" message through
// `store_error` — the same translation-boundary rule the marketplace
// importer follows.

/// Hard deadline for the vendor logout subcommand (login uses 600/1800s
/// because it waits for the user; logout is a fast local call).
const LOGOUT_TIMEOUT_SECS: u64 = 120;

// ── command tree ────────────────────────────────────────────────────────────

/// Where the claude authorization code comes from; plaintext argv exists only
/// for callers that already hold the code in argv (env/stdin are the
/// policy-compliant forms, mirroring every other secret in this CLI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginCodeSource {
    Arg(String),
    Env(String),
    Stdin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeCommand {
    AgentsList,
    AgentsStatus {
        agent: String,
    },
    AgentsInstall {
        agent: String,
    },
    Login {
        agent: String,
        code: Option<LoginCodeSource>,
    },
    Logout {
        agent: String,
        yes: bool,
    },
    ProvidersList {
        agent: Option<String>,
    },
    ProvidersAdd {
        agent: String,
        name: String,
        base_url: String,
        wire_api: Option<String>,
        model: Option<String>,
        model_slots: Vec<(String, String)>,
        context_window: Option<i64>,
        api_key_env: Option<String>,
        api_key_stdin: bool,
    },
    ProvidersUpdate {
        provider_id: String,
        agent: String,
        name: Option<String>,
        base_url: Option<String>,
        wire_api: Option<String>,
        model: Option<String>,
        model_slots: Vec<(String, String)>,
        context_window: Option<i64>,
        api_key_env: Option<String>,
        api_key_stdin: bool,
        delete_key: bool,
        yes: bool,
    },
    ProvidersRemove {
        provider_id: String,
        agent: String,
        yes: bool,
    },
    ProvidersSwitch {
        agent: String,
        provider_id: String,
    },
    ProvidersSwitchOfficial {
        agent: String,
    },
    ProvidersExport {
        agent: String,
        output: Option<PathBuf>,
    },
    ProvidersImport {
        agent: String,
        path: PathBuf,
    },
    ProvidersProbe {
        provider_id: String,
        agent: String,
    },
    SessionsList,
    SessionsInfo {
        id: String,
    },
    SessionsTimeline {
        id: String,
    },
    WorkspaceList {
        session: String,
        path: Option<String>,
    },
    WorkspaceSearch {
        session: String,
        query: String,
    },
    WorkspacePreview {
        session: String,
        file: String,
    },
    WorkspaceChanges {
        session: String,
    },
    WorkspaceDiff {
        session: String,
        file: Option<String>,
    },
    WorkspaceBranches {
        session: String,
    },
    WorkspaceCheckout {
        session: String,
        branch: String,
        mode: workspace::BranchSwitchMode,
        message: Option<String>,
        yes: bool,
    },
    CheckpointsList {
        session: String,
    },
    CheckpointsDiff {
        session: String,
        checkpoint_id: String,
    },
    CheckpointsRewind {
        session: String,
        turn: u32,
        yes: bool,
    },
    CheckpointsUndo {
        session: String,
        yes: bool,
    },
    Run {
        agent: String,
        workspace: PathBuf,
        prompt_file: Option<PathBuf>,
        prompt: Option<String>,
        timeout_secs: Option<u64>,
    },
    Permissions {
        session: String,
    },
    Respond {
        session: String,
        request_id: String,
        allow: bool,
    },
}

pub fn parse(values: &[String]) -> Result<CodeCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    let rest = &values[2..];
    match subcommand.as_str() {
        "agents" => parse_agents(rest),
        "login" => {
            let agent = require_agent(rest.first().map(String::as_str), LOGIN_USAGE)?;
            let (options, booleans, _) = parse_flags(
                &rest[1..],
                &["--code", "--code-env"],
                &["--code-stdin"],
                "login",
            )?;
            let arg = option(&options, "--code");
            let env = option(&options, "--code-env");
            let stdin = booleans.contains(&"--code-stdin");
            let sources = [arg.is_some(), env.is_some(), stdin];
            if sources.iter().filter(|present| **present).count() > 1 {
                return Err(CliError::usage(
                    "use only one of --code, --code-env, or --code-stdin",
                ));
            }
            let code = if let Some(value) = arg {
                Some(LoginCodeSource::Arg(value.to_owned()))
            } else if let Some(var) = env {
                // Round-44 review: the value is an env-var NAME; a pasted
                // literal must be refused at parse time, not echoed back by
                // a later not-set error.
                crate::support::ensure_env_var_name("--code-env", var)?;
                Some(LoginCodeSource::Env(var.to_owned()))
            } else if stdin {
                Some(LoginCodeSource::Stdin)
            } else {
                None
            };
            Ok(CodeCommand::Login { agent, code })
        }
        "logout" => {
            let agent = require_agent(rest.first().map(String::as_str), LOGOUT_USAGE)?;
            let (_, flags, _) = parse_flags(&rest[1..], &[], &["--yes"], "logout")?;
            Ok(CodeCommand::Logout {
                agent,
                yes: flags.contains(&"--yes"),
            })
        }
        "providers" => parse_providers(rest),
        "sessions" => parse_sessions(rest),
        "workspace" => parse_workspace(rest),
        "checkpoints" => parse_checkpoints(rest),
        "run" => parse_run(rest),
        "permissions" => {
            let session = require_session_id(rest.first())?;
            if rest.len() > 1 {
                return Err(CliError::usage(PERMISSIONS_USAGE));
            }
            Ok(CodeCommand::Permissions { session })
        }
        "respond" => {
            let session = require_session_id(rest.first())?;
            let request_id = crate::support::require_family_id(
                rest.get(1),
                "code respond",
                "code",
                "a request id",
            )?;
            let allow = match rest.get(2).map(String::as_str) {
                Some("allow") => true,
                Some("deny") => false,
                _ => {
                    return Err(CliError::usage(RESPOND_USAGE));
                }
            };
            if rest.len() > 3 {
                return Err(CliError::usage(RESPOND_USAGE));
            }
            Ok(CodeCommand::Respond {
                session,
                request_id,
                allow,
            })
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

fn parse_agents(rest: &[String]) -> Result<CodeCommand, CliError> {
    match rest.first().map(String::as_str) {
        Some("list") => {
            if rest.len() > 1 {
                return Err(CliError::usage("code agents list accepts no options"));
            }
            Ok(CodeCommand::AgentsList)
        }
        Some("status") => {
            let agent = require_agent(rest.get(1).map(String::as_str), AGENTS_USAGE)?;
            if rest.len() > 2 {
                return Err(CliError::usage("code agents status accepts no options"));
            }
            Ok(CodeCommand::AgentsStatus { agent })
        }
        Some("install") => {
            let agent = require_agent(rest.get(1).map(String::as_str), AGENTS_USAGE)?;
            if rest.len() > 2 {
                return Err(CliError::usage("code agents install accepts no options"));
            }
            Ok(CodeCommand::AgentsInstall { agent })
        }
        _ => Err(CliError::usage(AGENTS_USAGE)),
    }
}

fn parse_providers(rest: &[String]) -> Result<CodeCommand, CliError> {
    let action = rest
        .first()
        .ok_or_else(|| CliError::usage(providers_usage()))?;
    let rest = &rest[1..];
    const AGENT: &str = "--agent";
    match action.as_str() {
        "list" => {
            let (options, _, _) = parse_flags(rest, &[AGENT], &[], "providers list")?;
            Ok(CodeCommand::ProvidersList {
                agent: option(&options, AGENT).map(str::to_owned),
            })
        }
        "add" => {
            let (options, flags, repeated) = parse_flags(
                rest,
                &[
                    AGENT,
                    "--name",
                    "--base-url",
                    "--wire-api",
                    "--model",
                    "--model-slot",
                    "--context-window",
                    "--api-key-env",
                ],
                &["--api-key-stdin"],
                "providers add",
            )?;
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            let name = option(&options, "--name").unwrap_or_default().to_owned();
            if name.trim().is_empty() {
                return Err(CliError::usage("code providers add requires --name"));
            }
            let base_url = option(&options, "--base-url")
                .unwrap_or_default()
                .to_owned();
            if base_url.trim().is_empty() {
                return Err(CliError::usage("code providers add requires --base-url"));
            }
            let model_slots = parse_model_slot_pairs(&repeated, "providers add")?;
            parse_wire_api_value(option(&options, "--wire-api"))?;
            if flags.contains(&"--api-key-stdin") && options.contains_key("--api-key-env") {
                return Err(CliError::usage(
                    "use only one of --api-key-env or --api-key-stdin",
                ));
            }
            // The usage text marks the key source required for `add` (unlike
            // `update`, where omitting it keeps the stored credential): a
            // keyless add would silently create an unusable provider whose
            // breakage only surfaces at the next `switch`.
            if !flags.contains(&"--api-key-stdin") && !options.contains_key("--api-key-env") {
                return Err(CliError::usage(
                    "code providers add requires --api-key-env or --api-key-stdin",
                ));
            }
            Ok(CodeCommand::ProvidersAdd {
                agent,
                name,
                base_url,
                wire_api: option(&options, "--wire-api").map(str::to_owned),
                model: option(&options, "--model").map(str::to_owned),
                model_slots,
                context_window: parse_context_window(&options, "providers add")?,
                api_key_env: gate_provider_env_var(option(&options, "--api-key-env"))?,
                api_key_stdin: flags.contains(&"--api-key-stdin"),
            })
        }
        "update" => {
            let (positionals, options, flags, repeated) = split_positional_flags(
                rest,
                &[
                    AGENT,
                    "--name",
                    "--base-url",
                    "--wire-api",
                    "--model",
                    "--model-slot",
                    "--context-window",
                    "--api-key-env",
                ],
                &["--api-key-stdin", "--delete-key", "--yes"],
                "providers update",
            )?;
            let provider_id = positionals
                .first()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CliError::usage("code providers update requires a provider id"))?;
            if positionals.len() > 1 {
                return Err(CliError::usage(
                    "code providers update accepts one provider id",
                ));
            }
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            parse_wire_api_value(option(&options, "--wire-api"))?;
            if flags.contains(&"--api-key-stdin") && options.contains_key("--api-key-env") {
                return Err(CliError::usage(
                    "use only one of --api-key-env or --api-key-stdin",
                ));
            }
            if flags.contains(&"--delete-key")
                && (flags.contains(&"--api-key-stdin") || options.contains_key("--api-key-env"))
            {
                return Err(CliError::usage(
                    "--delete-key cannot be combined with a new key",
                ));
            }
            Ok(CodeCommand::ProvidersUpdate {
                provider_id: provider_id.to_string(),
                agent,
                name: option(&options, "--name").map(str::to_owned),
                base_url: option(&options, "--base-url").map(str::to_owned),
                wire_api: option(&options, "--wire-api").map(str::to_owned),
                model: option(&options, "--model").map(str::to_owned),
                model_slots: parse_model_slot_pairs(&repeated, "providers update")?,
                context_window: parse_context_window(&options, "providers update")?,
                api_key_env: gate_provider_env_var(option(&options, "--api-key-env"))?,
                api_key_stdin: flags.contains(&"--api-key-stdin"),
                delete_key: flags.contains(&"--delete-key"),
                yes: flags.contains(&"--yes"),
            })
        }
        "remove" => {
            let (positionals, options, flags, _) =
                split_positional_flags(rest, &[AGENT], &["--yes"], "providers remove")?;
            let provider_id = positionals
                .first()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CliError::usage("code providers remove requires a provider id"))?;
            if positionals.len() > 1 {
                return Err(CliError::usage(
                    "code providers remove accepts one provider id",
                ));
            }
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            Ok(CodeCommand::ProvidersRemove {
                provider_id: provider_id.to_string(),
                agent,
                yes: flags.contains(&"--yes"),
            })
        }
        "switch" => {
            let agent = require_agent(rest.first().map(String::as_str), &providers_usage())?;
            let provider_id = crate::support::require_family_id(
                rest.get(1),
                "code providers switch",
                "code",
                "a provider id",
            )?;
            if rest.len() > 2 {
                return Err(CliError::usage("code providers switch accepts no options"));
            }
            Ok(CodeCommand::ProvidersSwitch { agent, provider_id })
        }
        "switch-official" => {
            let agent = require_agent(rest.first().map(String::as_str), &providers_usage())?;
            if rest.len() > 1 {
                return Err(CliError::usage(
                    "code providers switch-official accepts no options",
                ));
            }
            Ok(CodeCommand::ProvidersSwitchOfficial { agent })
        }
        "export" => {
            let (options, _, _) = parse_flags(rest, &[AGENT, "--output"], &[], "providers export")?;
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            Ok(CodeCommand::ProvidersExport {
                agent,
                output: option(&options, "--output").map(PathBuf::from),
            })
        }
        "import" => {
            let (positionals, options, _, _) =
                split_positional_flags(rest, &[AGENT], &[], "providers import")?;
            let path = positionals
                .first()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| CliError::usage("code providers import requires a file path"))?;
            if positionals.len() > 1 {
                return Err(CliError::usage(
                    "code providers import accepts one file path",
                ));
            }
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            Ok(CodeCommand::ProvidersImport {
                agent,
                path: PathBuf::from(path),
            })
        }
        "probe" => {
            let (positionals, options, _, _) =
                split_positional_flags(rest, &[AGENT], &[], "providers probe")?;
            let provider_id = positionals
                .first()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CliError::usage("code providers probe requires a provider id"))?;
            if positionals.len() > 1 {
                return Err(CliError::usage(
                    "code providers probe accepts one provider id",
                ));
            }
            let agent = require_agent(options.get(AGENT).copied(), &providers_usage())?;
            Ok(CodeCommand::ProvidersProbe {
                provider_id: provider_id.to_string(),
                agent,
            })
        }
        _ => Err(CliError::usage(providers_usage())),
    }
}

fn parse_sessions(rest: &[String]) -> Result<CodeCommand, CliError> {
    let action = rest
        .first()
        .ok_or_else(|| CliError::usage(SESSIONS_USAGE))?;
    match action.as_str() {
        "list" => {
            if rest.len() > 1 {
                return Err(CliError::usage("code sessions list accepts no options"));
            }
            Ok(CodeCommand::SessionsList)
        }
        "info" | "timeline" => {
            let id = require_session_id(rest.get(1))?;
            if rest.len() > 2 {
                return Err(CliError::usage(format!(
                    "code sessions {action} accepts no options"
                )));
            }
            if action == "info" {
                Ok(CodeCommand::SessionsInfo { id })
            } else {
                Ok(CodeCommand::SessionsTimeline { id })
            }
        }
        _ => Err(CliError::usage(SESSIONS_USAGE)),
    }
}

fn parse_workspace(rest: &[String]) -> Result<CodeCommand, CliError> {
    let action = rest
        .first()
        .ok_or_else(|| CliError::usage(WORKSPACE_USAGE))?;
    let action = action.as_str();
    // Every workspace subcommand addresses one session first; enforce the
    // shared id shape here so an invalid id is a usage error (exit 2), the
    // same contract `require_session_id` enforces everywhere else. Deep
    // existence validation stays with the store.
    if let Some(session) = rest.get(1)
        && !crate::support::valid_session_id(session)
    {
        return Err(CliError::usage("invalid session id"));
    }
    let positional = |index: usize, what: &str| -> Result<String, CliError> {
        rest.get(index)
            .filter(|value| !value.is_empty() && !value.starts_with("--"))
            .cloned()
            .ok_or_else(|| CliError::usage(format!("code workspace {action} requires {what}")))
    };
    match action {
        "list" => {
            let session = positional(1, "a session id")?;
            if rest.get(2).is_some_and(|value| value.starts_with("--")) {
                return Err(CliError::usage("code workspace list accepts no options"));
            }
            if rest.len() > 3 {
                return Err(CliError::usage("code workspace list accepts no options"));
            }
            Ok(CodeCommand::WorkspaceList {
                session,
                path: rest.get(2).cloned(),
            })
        }
        "search" => {
            let session = positional(1, "a session id")?;
            let query = positional(2, "a search query")?;
            if rest.len() > 3 {
                return Err(CliError::usage("code workspace search accepts no options"));
            }
            Ok(CodeCommand::WorkspaceSearch { session, query })
        }
        "preview" => {
            let session = positional(1, "a session id")?;
            let file = positional(2, "a file path")?;
            if rest.len() > 3 {
                return Err(CliError::usage("code workspace preview accepts no options"));
            }
            Ok(CodeCommand::WorkspacePreview { session, file })
        }
        "changes" => {
            let session = positional(1, "a session id")?;
            if rest.len() > 2 {
                return Err(CliError::usage("code workspace changes accepts no options"));
            }
            Ok(CodeCommand::WorkspaceChanges { session })
        }
        "diff" => {
            let session = positional(1, "a session id")?;
            if rest.get(2).is_some_and(|value| value.starts_with("--")) {
                return Err(CliError::usage("code workspace diff accepts no options"));
            }
            if rest.len() > 3 {
                return Err(CliError::usage("code workspace diff accepts no options"));
            }
            Ok(CodeCommand::WorkspaceDiff {
                session,
                file: rest.get(2).cloned(),
            })
        }
        "branches" => {
            let session = positional(1, "a session id")?;
            if rest.len() > 2 {
                return Err(CliError::usage(
                    "code workspace branches accepts no options",
                ));
            }
            Ok(CodeCommand::WorkspaceBranches { session })
        }
        "checkout" => {
            let session = positional(1, "a session id")?;
            let branch = positional(2, "a branch name")?;
            let (options, flags, _) = parse_flags(
                &rest[3..],
                &["--mode", "--message"],
                &["--yes"],
                "workspace checkout",
            )?;
            // The app type's own `parse` is the single source of truth for the
            // accepted set (carry|stash|commit); `None` (flag absent) and an
            // unlisted value share the usage refusal below.
            let mode = option(&options, "--mode")
                .and_then(|value| workspace::BranchSwitchMode::parse(value).ok())
                .ok_or_else(|| {
                    CliError::usage("code workspace checkout requires --mode carry|stash|commit")
                })?;
            let message = option(&options, "--message").map(str::to_owned);
            if mode == workspace::BranchSwitchMode::Commit
                && message
                    .as_deref()
                    .is_none_or(|message| message.trim().is_empty())
            {
                return Err(CliError::usage(
                    "code workspace checkout --mode commit requires --message",
                ));
            }
            // `--yes` parses here but is enforced at execute level (exit 2 via
            // `require_yes`), like `checkpoints rewind`/`undo`: a caller that
            // forgot it gets the same "pass --yes to confirm" message for every
            // destructive command instead of a per-command usage string.
            Ok(CodeCommand::WorkspaceCheckout {
                session,
                branch,
                mode,
                message,
                yes: flags.contains(&"--yes"),
            })
        }
        _ => Err(CliError::usage(WORKSPACE_USAGE)),
    }
}

fn parse_checkpoints(rest: &[String]) -> Result<CodeCommand, CliError> {
    let action = rest
        .first()
        .ok_or_else(|| CliError::usage(CHECKPOINTS_USAGE))?;
    match action.as_str() {
        "list" => {
            let session = require_session_id(rest.get(1))?;
            if rest.len() > 2 {
                return Err(CliError::usage("code checkpoints list accepts no options"));
            }
            Ok(CodeCommand::CheckpointsList { session })
        }
        "diff" => {
            let session = require_session_id(rest.get(1))?;
            let checkpoint_id = crate::support::require_family_id(
                rest.get(2),
                "code checkpoints diff",
                "code",
                "a checkpoint id",
            )?;
            if rest.len() > 3 {
                return Err(CliError::usage("code checkpoints diff accepts no options"));
            }
            Ok(CodeCommand::CheckpointsDiff {
                session,
                checkpoint_id,
            })
        }
        "rewind" => {
            let session = require_session_id(rest.get(1))?;
            let turn = rest
                .get(2)
                .and_then(|value| value.parse::<u32>().ok())
                .ok_or_else(|| {
                    CliError::usage("code checkpoints rewind requires a turn number (0..)")
                })?;
            let (_, flags, _) = parse_flags(&rest[3..], &[], &["--yes"], "checkpoints rewind")?;
            Ok(CodeCommand::CheckpointsRewind {
                session,
                turn,
                yes: flags.contains(&"--yes"),
            })
        }
        "undo" => {
            let session = require_session_id(rest.get(1))?;
            let (_, flags, _) = parse_flags(&rest[2..], &[], &["--yes"], "checkpoints undo")?;
            Ok(CodeCommand::CheckpointsUndo {
                session,
                yes: flags.contains(&"--yes"),
            })
        }
        _ => Err(CliError::usage(CHECKPOINTS_USAGE)),
    }
}

fn parse_run(rest: &[String]) -> Result<CodeCommand, CliError> {
    let agent = require_agent(rest.first().map(String::as_str), RUN_USAGE)?;
    let (options, _, _) = parse_flags(
        &rest[1..],
        &["--workspace", "--prompt-file", "--prompt", "--timeout-secs"],
        &[],
        "run",
    )?;
    if options.contains_key("--prompt-file") && options.contains_key("--prompt") {
        return Err(CliError::usage("use only one of --prompt-file or --prompt"));
    }
    let workspace = option(&options, "--workspace")
        .map(PathBuf::from)
        .ok_or_else(|| CliError::usage("code run requires --workspace DIR"))?;
    let prompt_file = option(&options, "--prompt-file").map(PathBuf::from);
    let prompt = option(&options, "--prompt").map(str::to_owned);
    if prompt_file.is_none() && prompt.is_none() {
        return Err(CliError::usage(
            "code run requires --prompt-file F or --prompt S",
        ));
    }
    let timeout_secs = match option(&options, "--timeout-secs") {
        Some(value) => {
            // Zero is refused, not just unparseable text: the message
            // promises a positive integer, and a 0 value would turn any
            // future wiring of this flag into an immediate timeout.
            let parsed = value.parse::<u64>().map_err(|_| {
                CliError::usage("code run --timeout-secs must be a positive integer")
            })?;
            if parsed == 0 {
                return Err(CliError::usage(
                    "code run --timeout-secs must be a positive integer",
                ));
            }
            // Same 7-day ceiling as the consumers that actually wire a
            // timeout (`agent_task.rs`'s library clamp, `connectors.rs`'s
            // connect lanes): an unbounded u64 would overflow
            // `Instant + Duration` and exit 101 with no report the day this
            // flag is wired. Refusing at parse time keeps the contract
            // identical across families.
            if parsed > CODE_RUN_TIMEOUT_SECS_MAX {
                return Err(CliError::usage(
                    "code run --timeout-secs must be at most 604800 (7 days)",
                ));
            }
            Some(parsed)
        }
        None => None,
    };
    Ok(CodeCommand::Run {
        agent,
        workspace,
        prompt_file,
        prompt,
        timeout_secs,
    })
}

// ── parse helpers (same conventions as the other families) ──────────────────

type Flags<'a> = HashMap<&'a str, &'a str>;

/// Mirrors the pair-based flag parsing of the other families: every token is a
/// known value flag (followed by a non-empty value), a known boolean flag, or
/// nothing. `--model-slot` and `--mode`-style repeats accumulate into a list.
/// What [`parse_flags`] hands back: value-flag pairs, the boolean flags
/// seen, and repeated flag pairs (`--model-slot`) in argv order.
type ParsedFlags<'a> = (Flags<'a>, Vec<&'a str>, Vec<(&'a str, &'a str)>);

/// [`split_positional_flags`]'s shape: positional tokens collected
/// separately (they may appear before or after the flags), then the
/// [`ParsedFlags`] sets in the same order.
type SplitFlags<'a> = (
    Vec<&'a str>,
    Flags<'a>,
    Vec<&'a str>,
    Vec<(&'a str, &'a str)>,
);

/// Shared implementation in `support::parse_family_flags_core`; `family`
/// only names this family in error messages. This shape has NO positional
/// slot: an unknown token is the unsupported-option usage error whether or
/// not it is `--`-prefixed (the ordering the inline loop pinned). The code
/// family's two parser quirks ride the extended parser's own parameters:
/// `--model-slot` is the repeatable flag, `--message` the one flag allowed
/// a `--`-prefixed value, and `duplicate_after_value` keeps the
/// read-and-shape-check-the-value-first order the hand-rolled loops this
/// parser replaces used to pin.
fn parse_flags<'a>(
    values: &'a [String],
    value_flags: &[&str],
    boolean_flags: &[&str],
    label: &str,
) -> Result<ParsedFlags<'a>, CliError> {
    let (options, flags) = crate::support::parse_family_flags_extended(
        values,
        value_flags,
        boolean_flags,
        &["--model-slot"],
        &format!("code {label}"),
        &mut reject_swallowed_boolean_flag(boolean_flags, label),
        &["--message"],
        true,
    )?;
    Ok(split_model_slot_repeats(options, flags))
}

/// Splits the shared parser's argv-order pairs into the shape the ~20
/// `Flags`/`option()` call sites keep: every `--model-slot` occurrence
/// lands in the repeats channel (`parse_model_slot_pairs`' input), the rest
/// file into the option map. Duplicates outside the repeatable flag are
/// already refused by the parser, so the map insert cannot overwrite.
fn split_model_slot_repeats<'a>(
    options: Vec<(&'a str, &'a str)>,
    flags: Vec<&'a str>,
) -> ParsedFlags<'a> {
    let mut map = Flags::new();
    let mut repeated = Vec::new();
    for (name, value) in options {
        if name == "--model-slot" {
            repeated.push((name, value));
        } else {
            map.insert(name, value);
        }
    }
    (map, flags, repeated)
}

/// The `--message` value-exemption guard the shared parser runs as its
/// `validate_value` hook at every value's own token (this factory builds
/// the closure the two wrappers hand it): a `--`-prefixed message is legal,
/// but when the value is verbatim one of this command's own boolean flags
/// the user almost certainly meant to pass the flag, not to name their
/// commit after it. Say so instead of consuming it — the exemption also
/// makes `--message --yes` swallow the confirmation flag, and the failure
/// then surfaces much later as the generic "pass --yes to confirm this
/// destructive action", which names neither `--message` nor the flag it
/// ate. Rejecting only the exact case where the value IS one of this
/// command's own boolean flags is the smaller fix than dropping the
/// exemption: every legitimate `--`-prefixed message keeps working, and the
/// one ambiguous spelling gets told what happened.
fn reject_swallowed_boolean_flag<'a>(
    boolean_flags: &'a [&'a str],
    label: &'a str,
) -> impl FnMut(&str, &str) -> Result<(), CliError> + 'a {
    move |token: &str, value: &str| {
        if token == "--message" && boolean_flags.contains(&value) {
            return Err(CliError::usage(format!(
                "code {label} option --message consumed {value} as its message text, so {value} \
                 was never applied; move {value} before --message (a message that must read \
                 exactly \"{value}\" is not expressible here)"
            )));
        }
        Ok(())
    }
}

fn option<'a>(options: &'a Flags, name: &str) -> Option<&'a str> {
    options.get(name).copied()
}

/// Flag splitter for subcommands whose positional argument may appear before
/// or after the flags (`providers import <PATH> --agent A`). Positional tokens
/// are collected in order; anything starting with `--` that is not a known
/// flag is a usage error. Same shared parser as [`parse_flags`], with the
/// positional channel the with-positionals shape adds.
fn split_positional_flags<'a>(
    values: &'a [String],
    value_flags: &[&str],
    boolean_flags: &[&str],
    label: &str,
) -> Result<SplitFlags<'a>, CliError> {
    let (positionals, options, flags) = crate::support::parse_family_flags_with_positionals(
        values,
        value_flags,
        boolean_flags,
        &["--model-slot"],
        &format!("code {label}"),
        &mut reject_swallowed_boolean_flag(boolean_flags, label),
        &["--message"],
        true,
    )?;
    let (options, flags, repeated) = split_model_slot_repeats(options, flags);
    Ok((positionals, options, flags, repeated))
}

fn require_agent(value: Option<&str>, usage: &str) -> Result<String, CliError> {
    let agent = value
        .filter(|agent| !agent.is_empty())
        .ok_or_else(|| CliError::usage(usage))?;
    match agent {
        "codex" | "claude" | "kimi" => Ok(agent.to_owned()),
        other => Err(CliError::usage(format!(
            "unknown agent '{other}'; valid agents are codex|claude|kimi"
        ))),
    }
}

/// The session-id slot's guard. Round-40 review: a flag-shaped token in a
/// non-session id slot is an argv-decidable mistake — refusing it at parse
/// keeps the exit-2 usage class instead of an exit-1 store lookup for an id
/// named after a flag; all four id slots route through the shared
/// `support::require_family_id` guard.
fn require_session_id(value: Option<&String>) -> Result<String, CliError> {
    let id = crate::support::require_family_id(value, "code command", "code", "a session id")?;
    if !crate::support::valid_session_id(&id) {
        return Err(CliError::usage("invalid session id"));
    }
    Ok(id)
}

/// Round-40 review: the human-mode echo applies the GUI's withhold posture —
/// the imported `KIMI_CREDENTIAL_MARKERS` are the GUI login sanitizer's own
/// vocabulary (any of them in a login transcript means credential material
/// may be present in a shape `redact_secret` cannot see — a JWT (`eyJ…`)
/// carries no redactable prefix — and the GUI refuses to surface such detail
/// at all), so the CLI withholds the dump instead of printing it partially
/// scrubbed. The list itself is imported, not mirrored: an app-side marker
/// tightens both surfaces at once.
fn login_echo_withheld(combined: &str) -> bool {
    let normalized = combined.to_ascii_lowercase();
    pinvou3_lib::features::codex_acp::KIMI_CREDENTIAL_MARKERS
        .into_iter()
        .any(|marker| normalized.contains(marker))
}

/// Converts repeated `--model-slot SLOT=MODEL` pairs collected by
/// `parse_flags` into the map form `ProviderManager::save` expects.
/// The claude required-slot ids missing non-empty models from `slots`
/// (empty = complete): the same set the store's own validation requires,
/// derived from the imported `CLAUDE_MODEL_SLOTS` so an app-side slot cannot
/// drift out of the English gates.
fn claude_missing_slots(slots: Option<&HashMap<String, String>>) -> Vec<&'static str> {
    CLAUDE_MODEL_SLOTS
        .iter()
        .map(|(slot, _)| *slot)
        .filter(|slot| {
            !slots.is_some_and(|slots| {
                slots
                    .get(*slot)
                    .is_some_and(|model| !model.trim().is_empty())
            })
        })
        .collect()
}

/// The shared claude required-slot message of the add lane (`usage`) and the
/// merged-update lane (`failed`) in `providers_save`: same bytes, only the
/// error class differs between the two call sites.
fn claude_slot_gap(lane: &str, missing: &[&str], valid: &str) -> String {
    format!(
        "code providers {lane}: claude requires --model-slot SLOT=MODEL for every Claude \
         model slot (a missing slot falls back to official traffic); missing: {} \
         (valid slots: {})",
        missing.join(", "),
        valid,
    )
}

fn parse_model_slot_pairs(
    repeated: &[(&str, &str)],
    label: &str,
) -> Result<Vec<(String, String)>, CliError> {
    // Round-52 review: an unknown slot id used to parse fine and then be
    // silently dropped — the add/update gates only check that the REQUIRED
    // slots are present, so `--model-slot bogus=X` exited 0 and the binding
    // vanished without a note on any channel. Validate at parse against the
    // same imported pair list the gates build `missing` from, so an
    // app-side slot change cannot drift out of this refusal.
    let valid_slots: Vec<&str> = CLAUDE_MODEL_SLOTS.iter().map(|(slot, _)| *slot).collect();
    let mut seen_slots = std::collections::BTreeSet::new();
    repeated
        .iter()
        .map(|(_, value)| {
            let (slot, model) = value.split_once('=').ok_or_else(|| {
                CliError::usage(format!(
                    "code {label} --model-slot must be SLOT=MODEL (for example \
                     --model-slot sonnet=claude-sonnet-4)"
                ))
            })?;
            let slot = slot.trim();
            let model = model.trim();
            if slot.is_empty() || model.is_empty() {
                return Err(CliError::usage(format!(
                    "code {label} --model-slot must be SLOT=MODEL"
                )));
            }
            if !valid_slots.contains(&slot) {
                return Err(CliError::usage(format!(
                    "code {label}: unknown --model-slot slot '{slot}' (valid slots: {})",
                    valid_slots.join(", "),
                )));
            }
            // Round-51 review: a repeated slot id used to be silently
            // last-wins at the HashMap insert downstream — every other
            // repeated flag in this parser refuses, and a dropped binding
            // reads as a silent config change. Refuse at parse.
            if !seen_slots.insert(slot.to_owned()) {
                return Err(CliError::usage(format!(
                    "code {label}: duplicate --model-slot for slot '{slot}'"
                )));
            }
            Ok((slot.to_owned(), model.to_owned()))
        })
        .collect()
}

/// Round-44 review: the providers `--api-key-env` value is an env-var NAME;
/// gate it at parse time so a pasted literal never rides argv.
fn gate_provider_env_var(value: Option<&str>) -> Result<Option<String>, CliError> {
    match value {
        Some(value) => {
            crate::support::ensure_env_var_name("--api-key-env", value)?;
            Ok(Some(value.to_owned()))
        }
        None => Ok(None),
    }
}

fn parse_context_window(options: &Flags, label: &str) -> Result<Option<i64>, CliError> {
    match option(options, "--context-window") {
        None => Ok(None),
        Some(value) => value
            .parse::<i64>()
            .ok()
            .filter(|window| *window > 0)
            .map(Some)
            .ok_or_else(|| {
                CliError::usage(format!(
                    "code {label} --context-window must be a positive integer"
                ))
            }),
    }
}

// ── execute ─────────────────────────────────────────────────────────────────

pub fn execute(command: CodeCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    match command {
        CodeCommand::AgentsList => agents_list(output),
        CodeCommand::AgentsStatus { agent } => agents_status(&agent, output),
        CodeCommand::AgentsInstall { agent } => Err(CliError::failed(format!(
            "code_install_requires_product_host: installing '{agent}' downloads and runs the \
             vendor install script under GUI host supervision (progress events, cancel, PATH \
             repair); install the CLI manually or use the desktop app"
        ))),
        CodeCommand::Login { agent, code } => login(&agent, code, output),
        CodeCommand::Logout { agent, yes } => logout(&agent, yes, output),
        CodeCommand::ProvidersList { agent } => providers_list(agent.as_deref(), output),
        CodeCommand::ProvidersAdd {
            agent,
            name,
            base_url,
            wire_api,
            model,
            model_slots,
            context_window,
            api_key_env,
            api_key_stdin,
        } => providers_save(
            ProviderSaveInput {
                // `add` never deletes a key (delete_key=false here), so the
                // update-lane --yes gate would never fire; pass false and let
                // require_yes see a non-destructive call.
                agent,
                provider_id: None,
                name: Some(name),
                base_url: Some(base_url),
                wire_api,
                model,
                model_slots,
                context_window,
                api_key_env,
                api_key_stdin,
                delete_key: false,
                yes: false,
            },
            output,
        ),
        CodeCommand::ProvidersUpdate {
            provider_id,
            agent,
            name,
            base_url,
            wire_api,
            model,
            model_slots,
            context_window,
            api_key_env,
            api_key_stdin,
            delete_key,
            yes,
        } => providers_save(
            ProviderSaveInput {
                agent,
                provider_id: Some(provider_id),
                name,
                base_url,
                wire_api,
                model,
                model_slots,
                context_window,
                api_key_env,
                api_key_stdin,
                delete_key,
                yes,
            },
            output,
        ),
        CodeCommand::ProvidersRemove {
            provider_id,
            agent,
            yes,
        } => providers_remove(&agent, &provider_id, yes, output),
        CodeCommand::ProvidersSwitch { agent, provider_id } => {
            providers_switch(&agent, &provider_id, output)
        }
        CodeCommand::ProvidersSwitchOfficial { agent } => providers_switch_official(&agent, output),
        CodeCommand::ProvidersExport {
            agent,
            output: destination,
        } => providers_export(&agent, destination, output),
        CodeCommand::ProvidersImport { agent, path } => providers_import(&agent, &path, output),
        // The parse lane already validated both fields (a missing provider id
        // or agent is a usage error before this command is constructed), and
        // the unconditional refusal below has no use for them, so the
        // destructure ignores them rather than binding names nothing reads.
        CodeCommand::ProvidersProbe { .. } => Err(CliError::failed(
            "code_probe_requires_product_host: the model probe spawns a disposable ACP \
                 session through the product host (adapter process + async protocol client); \
                 not available headless",
        )),
        CodeCommand::SessionsList => code_sessions_list(output),
        CodeCommand::SessionsInfo { id } => code_sessions_info(&id, output),
        CodeCommand::SessionsTimeline { id } => code_sessions_timeline(&id, output),
        CodeCommand::WorkspaceList { session, path } => {
            with_workspace_session(&session, |_, root| {
                workspace_list(root, path.as_deref(), output)
            })
        }
        CodeCommand::WorkspaceSearch { session, query } => {
            with_workspace_session(&session, |_, root| workspace_search(root, &query, output))
        }
        CodeCommand::WorkspacePreview { session, file } => {
            with_workspace_session(&session, |_, root| workspace_preview(root, &file, output))
        }
        CodeCommand::WorkspaceChanges { session } => {
            with_workspace_session(&session, |session_id, root| {
                workspace_changes(&session_id, root, output)
            })
        }
        CodeCommand::WorkspaceDiff { session, file } => {
            with_workspace_session(&session, |session_id, root| {
                workspace_diff(&session_id, root, file.as_deref(), output)
            })
        }
        CodeCommand::WorkspaceBranches { session } => {
            with_workspace_session(&session, |_, root| workspace_branches(root, output))
        }
        CodeCommand::WorkspaceCheckout {
            session,
            branch,
            mode,
            message,
            yes,
        } => {
            // The confirmation gate runs before the advisory locks, exactly
            // like `checkpoints_rewind`/`checkpoints_undo` run it before
            // theirs: an unconfirmed invocation must not create lock files,
            // and must not be able to answer `checkout_busy` (exit 1) when
            // another process holds the lock instead of the usage error.
            require_yes(yes)?;
            let mut mutation_lock = session_mutation_lock(&session, "checkout")?;
            let _mutation_guard =
                lock_session_for_mutation(&mut mutation_lock, &session, "checkout")?;
            with_workspace_session(&session, |_, root| {
                workspace_checkout(&session, root, &branch, mode, message.as_deref(), output)
            })
        }
        CodeCommand::CheckpointsList { session } => checkpoints_list(&session, output),
        CodeCommand::CheckpointsDiff {
            session,
            checkpoint_id,
        } => checkpoints_diff(&session, &checkpoint_id, output),
        CodeCommand::CheckpointsRewind { session, turn, yes } => {
            checkpoints_rewind(&session, turn, yes, output)
        }
        CodeCommand::CheckpointsUndo { session, yes } => checkpoints_undo(&session, yes, output),
        CodeCommand::Run { .. } => Err(CliError::failed(
            "code_run_requires_product_host: a one-shot ACP turn needs the product host's \
             adapter process and async protocol client (AcpPool + agent-client-protocol), \
             which are bound to the GUI session; use the desktop app to run turns and \
             `pinvou code sessions timeline` to read the persisted events",
        )),
        // Both refusals are unconditional and must fire before any store access, the
        // same refuse-before-store rule as `code run` and `providers probe` in the
        // dispatch: `open_store()` boots the session store, whose boot runs the
        // destructive retention sweep, and a command that can never succeed must not
        // be able to evict chat sessions. The refusal therefore does not depend on
        // session existence (no require-existing store gate); the session-id
        // shape is still enforced at parse time by `require_session_id`
        // (usage error).
        CodeCommand::Permissions { session } => Err(CliError::failed(format!(
            "code_permissions_requires_product_host: pending permissions live in the running app's \
             AcpPool memory for session {session}; no CLI process can observe them. Start the \
             desktop app (or a product-host run) and answer the permission there"
        ))),
        CodeCommand::Respond {
            session: _,
            request_id,
            allow: _,
        } => Err(CliError::failed(format!(
            "code_respond_requires_product_host: permission requests are answered inside the process \
             that owns the ACP connection (the GUI host); the pending store is process-local, so \
             request {request_id} cannot be answered from the CLI"
        ))),
    }
}

fn open_store() -> Result<SessionStore, CliError> {
    // Same absolute-path contract as the other families: a relative
    // PINVOU3_HOME would silently resolve against the cwd. The shared
    // `boot_session_store` deliberately carries only the boot; this gate
    // stays the caller's so the failure names this family's action.
    crate::support::sandbox_home()?;
    let store = crate::support::boot_session_store()?;
    // Same two-root wiring as the app startup (pinvou3-app/src-tauri/src/lib.rs):
    // project-bound native code sessions resolve their execution root through
    // the persisted SessionAgentStore; without this every root would fall back
    // to the session's private directory.
    let agents = SessionAgentStore::load_or_empty();
    store.set_execution_root_resolver(std::sync::Arc::new(move |session_id: &str| {
        agents.code_project_workspace(session_id)
    }));
    Ok(store)
}

fn provider_not_found(agent: &str, id: &str) -> CliError {
    CliError::failed(format!(
        "provider_not_found: no provider '{id}' for agent {agent}"
    ))
}

/// Restored by the round-52 rebase: `require_native_code_session` joined
/// `with_workspace_session` as a second caller, so the shared two-liner
/// is back (its not-found message is the sibling-lane contract the
/// checkpoints gate's doc cites).
fn require_existing(store: &SessionStore, id: &str, action: &str) -> Result<(), CliError> {
    store
        .load(id)
        .map(|_| ())
        .map_err(|error| crate::support::store_error("code", action, id, error))
}

fn open_providers() -> Result<ProviderManager, CliError> {
    // Same absolute-path contract as `open_store`: the provider store
    // resolves through `pinvou3_home()` and would silently land in a
    // cwd-relative directory.
    crate::support::sandbox_home()?;
    ProviderManager::new(SystemCredentialStore::new())
        .map_err(|error| CliError::failed(format!("providers unavailable: {error:#}")))
}

// ── agents ──────────────────────────────────────────────────────────────────

/// One agent probed the same way the GUI status probes do: PATH lookup +
/// `--version` + version gate + login-state probe (`features::codex_acp`
/// mirrors; those helpers are pub(super), so this is a local reimplementation).
struct AgentProbe {
    agent_id: String,
    agent_name: String,
    cli_path: Option<PathBuf>,
    version: Option<String>,
    /// Why `version` is None even though a binary was found — a genuinely
    /// too-old version is a different state from a probe that never
    /// returned.
    version_probe_failed: bool,
    version_supported: bool,
    min_version: &'static str,
    authenticated: bool,
}

impl AgentProbe {
    /// The installed verdict both the JSON and human renders report: the
    /// binary was found AND passes the version gate.
    fn installed(&self) -> bool {
        self.cli_path.is_some() && self.version_supported
    }
}

/// Mirror of `install::agent_cli_names`: the per-agent Windows candidate
/// order — codex's npm `.cmd` shim wins there, the native runtimes prefer
/// their `.exe`; Unix installs a single unadorned name.
fn agent_cli_names(agent: &str) -> Vec<std::borrow::Cow<'_, str>> {
    if cfg!(windows) {
        match agent {
            "codex" => vec!["codex.cmd".into(), "codex.exe".into()],
            "claude" => vec!["claude.exe".into(), "claude.cmd".into()],
            "kimi" => vec!["kimi.exe".into(), "kimi.cmd".into()],
            _ => vec![agent.into()],
        }
    } else {
        vec![agent.into()]
    }
}

/// Candidate-major PATH scan (each candidate name across every PATH dir
/// before the next), matching `install::find_agent_cli_in_path` — a
/// dir-major scan would pick dir1/codex.exe where the GUI picks dir2's
/// codex.cmd.
fn find_in_path(agent: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for candidate in agent_cli_names(agent) {
        let candidate = PathBuf::from(candidate.as_ref());
        if let Some(found) = std::env::split_paths(&path)
            .map(|dir| dir.join(&candidate))
            .find(|candidate| nonempty_file(candidate))
        {
            return Some(found);
        }
    }
    None
}

/// Mirror of the app's per-agent resolution order (`install::resolve_*` /
/// `runtime::probe_codex_runtime`): explicit override env vars and official
/// install locations win over PATH so a stale binary earlier in PATH cannot
/// shadow the real one (the app prefers `~/.kimi-code/bin/kimi` over PATH for
/// exactly that reason). Only codex gates its override through the
/// compatibility gate; claude/kimi overrides win unconditionally, like the
/// GUI. The app's adapter-beside claude runtime location is app-bundle-specific
/// and not mirrored here. The second tuple element carries the override
/// probe from the codex gate (see [`probe_override_gate`]) so the caller
/// need not spawn the same `--version` twice; callers that only resolve a
/// path discard it.
fn resolve_agent_cli(agent: &str) -> (Option<PathBuf>, Option<VersionProbe>) {
    let override_var = match agent {
        "codex" => Some("PINVOU3_CODEX_PATH"),
        "claude" => Some("PINVOU3_CLAUDE_CLI_PATH"),
        // Mirror of `install::resolve_kimi_path`, which checks the override
        // first.
        "kimi" => Some("PINVOU3_KIMI_ACP_BIN"),
        _ => None,
    };
    if let Some(var) = override_var
        && let Some(path) = std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|path| nonempty_file(path))
    {
        // Codex is the only agent whose GUI resolution gates the
        // override through the compatibility check
        // (`runtime::probe_codex_runtime`); claude
        // (`PINVOU3_CLAUDE_CLI_PATH`) and kimi (`PINVOU3_KIMI_ACP_BIN`)
        // honor a nonempty override file unconditionally
        // (`install::resolve_claude_cli`/`resolve_kimi_path`). Gating
        // them here made the CLI silently fall back to a different
        // binary than the GUI operates.
        if agent != "codex" {
            return (Some(path), None);
        }
        if let Some(probe) = probe_override_gate(agent, &path) {
            return (Some(path), Some(probe));
        }
    }
    let home = pinvou3_lib::platform::paths::user_home_dir();
    // Script-installed managed dirs before PATH, per agent, like the GUI's
    // resolve_* functions. `~/.local/bin` is the Unix codex/claude installer
    // default and `~\.local\bin` the Windows claude installer default
    // (install.rs checks it there on Windows too); codex on Windows resolves
    // through the official install below.
    let managed_dir: Option<PathBuf> = if agent == "kimi" {
        Some(home.join(".kimi-code").join("bin"))
    } else if agent == "codex" || agent == "claude" {
        {
            #[cfg(target_os = "windows")]
            {
                if agent == "claude" {
                    Some(home.join(".local").join("bin"))
                } else {
                    None
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                Some(home.join(".local").join("bin"))
            }
        }
    } else {
        None
    };
    if let Some(dir) = managed_dir
        && let Some(path) = agent_cli_names(agent)
            .iter()
            .map(|candidate| dir.join(candidate.as_ref()))
            .find(|candidate| nonempty_file(candidate))
    {
        return (Some(path), None);
    }
    #[cfg(target_os = "windows")]
    if agent == "codex" {
        // Mirror of `codex_official_install_path` (windows.rs): the official
        // Windows install lives under %LOCALAPPDATA% (falling back to
        // ~\AppData\Local) and is deliberately not PATH-dependent, so a
        // script-installed codex is found without a shell restart. The
        // installer writes a fixed codex.exe there.
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let path = local
            .join("Programs")
            .join("OpenAI")
            .join("Codex")
            .join("bin")
            .join("codex.exe");
        if nonempty_file(&path) {
            return (Some(path), None);
        }
    }
    (find_in_path(agent), None)
}

/// Runs `executable args...` with a hard timeout. `Err` = the process could
/// not be spawned at all; `Ok(None)` = no exit within the budget;
/// `Ok(Some(..))` = exited, with its trimmed stdout.
fn command_output_with_timeout(
    executable: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Option<(bool, String)>, std::io::Error> {
    let mut command = crate::support::build_command(executable, args);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    // The full override list, not a probe-specific subset: the probes never
    // run git, but strip_git_redirection_env is the file's single source of
    // truth for "no ambient git redirection reaches a spawned child", and a
    // hand-rolled subset here was re-seeding the exact drift the imported
    // list exists to prevent.
    strip_git_redirection_env(&mut command);
    crate::support::set_process_group(&mut command);
    // Spawn + register with the SIGINT supervisor in one step, the same
    // bracket `login`/`logout` use: the probe's kill loop dies with this
    // process on a terminal ^C, so an unregistered probe child (a
    // process-group leader, invisible to the terminal's SIGINT) would be
    // orphaned behind the exiting CLI — the outcome `support::supervise`
    // exists to prevent, and the reason even the short-lived voice ffmpeg
    // probe registers. Paired with a forget on every exit below so the pgid
    // is never left registered for the OS to recycle onto an unrelated
    // process.
    let mut child = crate::support::supervise::spawn_supervised(&mut command)?;
    // Drop covers every exit below (the kill arms kill BEFORE the drop's
    // forget), so a panic can no longer leave the group registered. The
    // reaped arm below releases the guard EARLY and explicitly.
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    let mut stdout = child.stdout.take();
    // The reader hands its buffer back through a channel so the wait stays
    // bounded: a vendor CLI's grandchild can inherit the pipe and outlive
    // the reaped child, and an unbounded `join()` there would hang this
    // probe well past its deadline.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Drains the probe's stdout into a bounded tail: the buffer keeps
        // the last 64 KiB so a chatty vendor CLI cannot grow it without
        // limit. The bytes are decoded once at the end: converting per
        // chunk mangles a multi-byte character split across a 2 KiB read
        // boundary into U+FFFD.
        let mut bytes: Vec<u8> = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            let mut chunk = [0u8; 2048];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        bytes.extend_from_slice(&chunk[..read]);
                        evict_past_cap(&mut bytes, 65_536);
                    }
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // The child is reaped; whatever still holds the pipe gets a
                // short grace before the probe reports whatever arrived.
                // Straggler descendants are deliberately left alone: killing
                // a reaped child's group would race pid reuse, and this
                // one-shot process exits right after the probe anyway.
                // Round-41 review: the registration is released BEFORE the
                // drain grace, the same discipline the login/logout lanes
                // pin — the grace can hold for seconds and a grandchild
                // inheriting the pipe is the exact case it exists for, so
                // an interrupt in that window must not forward-signal a
                // pgid the OS may already have recycled.
                group.release();
                let text = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
                return Ok(Some((status.success(), text.trim().to_string())));
            }
            Ok(None) => {}
            Err(error) => {
                // A failed wait is a probe failure, not a timeout: folding it
                // into `Ok(None)` misreported the enum (the JSON verdict is
                // the same either way, the classification was not).
                crate::support::kill_process_tree(&mut child);
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            // The bare `kill()` this site used before orphans process-group
            // descendants; every other spawn site goes through the tree kill.
            crate::support::kill_process_tree(&mut child);
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// UTF-8-safe byte-count eviction shared by the two transcript tails
/// (the `--version` probe's reader thread and the login drain): the cap can
/// land inside a multi-byte character; advance to the next UTF-8 boundary
/// (any non-continuation byte starts a character) so the buffer never
/// starts mid-character.
fn evict_past_cap(bytes: &mut Vec<u8>, cap: usize) {
    if bytes.len() > cap {
        let mut cut = bytes.len() - cap;
        while cut < bytes.len() && (bytes[cut] & 0xC0) == 0x80 {
            cut += 1;
        }
        bytes.drain(..cut);
    }
}

/// Outcome of a `--version` probe: a parsed version, or the reason there is
/// none. The GUI distinguishes probe failure/timeout from a genuinely
/// too-old version (and retries timeouts); the CLI at least must not label
/// a cold or hanging binary "version-too-old".
#[derive(Clone, Debug)]
enum VersionProbe {
    Version(String),
    /// The binary exited non-zero, could not be spawned, or produced no
    /// usable output.
    Failed,
    /// The binary did not finish within the probe budget.
    TimedOut,
}

fn probe_cli_version(executable: &Path) -> VersionProbe {
    match command_output_with_timeout(executable, &["--version"], Duration::from_secs(15)) {
        // The app treats empty output as a failed probe, not as a version.
        Ok(Some((true, text))) if !text.trim().is_empty() => VersionProbe::Version(text),
        Ok(Some(_)) | Err(_) => VersionProbe::Failed,
        Ok(None) => VersionProbe::TimedOut,
    }
}

/// The candidate rule both codex predicates share: a whitespace token whose
/// dot/dash/plus-separated head is all digits carries a version.
fn is_version_candidate(token: &str) -> bool {
    token
        .split(['.', '-', '+'])
        .next()
        .is_some_and(|head| !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()))
}

/// Mirror of `runtime::parse_codex_version_output`: codex prints a
/// package-prefixed line ("codex-cli 0.146.0"), so the version is the first
/// whitespace token whose dot/dash/plus-separated head is all digits.
fn codex_version_token(version: &str) -> &str {
    version
        .split_whitespace()
        .find(|token| is_version_candidate(token))
        .unwrap_or(version)
}

/// A codex `--version` whose output carries no digit-headed token (the
/// fallback-free precondition for treating probed output as a version) is a
/// banner, not a version: classify the probe as failed (the GUI's
/// `parse_codex_version_output` drops such a candidate outright) instead of
/// letting the token fallback masquerade the banner as an installed version
/// and read the row as the misleading "version-too-old".
fn classify_codex_probe(probe: VersionProbe) -> VersionProbe {
    match probe {
        VersionProbe::Version(text) if !text.split_whitespace().any(is_version_candidate) => {
            VersionProbe::Failed
        }
        other => other,
    }
}

/// Per-agent compatibility gate over probed version output — the single
/// comparison used by `agents status` and by the override resolution.
fn version_supported_for(agent: &str, version: &str, minimum: &str) -> bool {
    match agent {
        "codex" => version_at_least(codex_version_token(version), minimum),
        "claude" => claude_version_supported(version, minimum),
        "kimi" => kimi_version_supported(version, minimum),
        _ => false,
    }
}

/// Mirror of `install::nonempty_file`: the GUI's candidate checks require a
/// readable file with content, not mere existence (a 0-byte stub is not a
/// usable binary).
fn nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

/// An override binary must clear the same compatibility gate as any other
/// candidate (mirror of the GUI's `runtime_version_is_compatible` filter on
/// overrides). The `--version` probe runs ONCE here and is handed back to
/// the caller: `probe_agent` needs the same verdict for the override
/// resolution this gate just accepted, and re-spawning it would cost a
/// second 15 s-bounded spawn (the app threads the verdict the same way
/// through `runtime::probe_codex_runtime`; the process-global memo that
/// used to stand in for this threading is gone with it). `None` means the
/// override is refused: no probe at all, a failed/timed-out probe, or a
/// version under the agent's minimum.
fn probe_override_gate(agent: &str, path: &Path) -> Option<VersionProbe> {
    let probe = probe_cli_version(path);
    let passes = match &probe {
        // `min_version_for` falls back to "0.0.0" for an agent outside the
        // `MIN_VERSIONS` table, and every version passes a 0.0.0 gate — the
        // same verdict the former no-table arm stated inline (`None =>
        // true`), now decided in the one place the table is read.
        VersionProbe::Version(version) => {
            version_supported_for(agent, version, min_version_for(agent))
        }
        VersionProbe::Failed | VersionProbe::TimedOut => false,
    };
    passes.then_some(probe)
}

/// Mirror of `install::is_bare_semver`: exactly three all-digit parts.
fn is_bare_semver(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// Mirror of `install::claude_version_supported`: the first whitespace token
/// of `--version` output ("2.1.163 (Claude Code)") must be a bare semver.
fn claude_version_supported(version: &str, minimum: &str) -> bool {
    version
        .split_whitespace()
        .next()
        .is_some_and(|token| is_bare_semver(token) && version_at_least(token, minimum))
}

/// Mirror of `install::kimi_version_supported`: the whole output must be a
/// bare semver (non-standard kimi-cli output is always unsupported).
fn kimi_version_supported(version: &str, minimum: &str) -> bool {
    is_bare_semver(version) && version_at_least(version, minimum)
}

fn cli_status_success(executable: &Path, args: &[&str]) -> bool {
    matches!(
        command_output_with_timeout(executable, args, Duration::from_secs(15)),
        Ok(Some((true, _)))
    )
}

fn nonempty_env(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

/// Mirrors `codex_authenticated`: env credentials, the active relay
/// model_provider with an env_key in `~/.codex/config.toml`, or
/// `codex login status` success.
fn codex_authenticated(executable: &Path) -> bool {
    if [
        "OPENAI_API_KEY",
        "OPENAI_CODEX_ACCESS_TOKEN",
        "CODEX_ACCESS_TOKEN",
    ]
    .into_iter()
    .any(nonempty_env)
    {
        return true;
    }
    let home = pinvou3_lib::platform::paths::user_home_dir();
    // Round-43 review: capped like every other family lane — an over-cap
    // config degrades to the same "cannot confirm authentication" answer a
    // parse failure gives.
    if let Ok(raw) = crate::support::read_text_file_capped(
        &home.join(".codex").join("config.toml"),
        crate::support::VENDOR_CONFIG_READ_CAP_BYTES,
        "code codex config",
    ) {
        // Mirror of `providers::codex_config_relay_env_key_present`: the relay
        // provider counts only while it is the active `model_provider` and its
        // `env_key` is non-empty — a relay provider that was configured but
        // switched away from does not make codex authenticated.
        let active = toml::from_str::<toml::Value>(&raw)
            .ok()
            .and_then(|config| {
                let provider = config
                    .get("model_provider")
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())?
                    .to_owned();
                let env_key_present = config
                    .get("model_providers")
                    .and_then(|providers| providers.get(&provider))
                    .and_then(|provider| provider.get("env_key"))
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .is_some_and(|value| !value.is_empty());
                Some(env_key_present)
            })
            .unwrap_or(false);
        if active {
            return true;
        }
    }
    cli_status_success(executable, &["login", "status"])
}

/// Mirrors `claude_authenticated`: env credentials or `claude auth status`.
fn claude_authenticated(executable: &Path) -> bool {
    if [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ]
    .into_iter()
    .any(nonempty_env)
    {
        return true;
    }
    cli_status_success(executable, &["auth", "status"])
}

/// Mirrors `introspect::kimi_authenticated`: paired KIMI_MODEL_* overrides,
/// or a valid OAuth credential file plus a fully resolvable default model
/// (model → provider → type → api_key/env/oauth chain) in the kimi config.
fn kimi_authenticated() -> bool {
    if nonempty_env("KIMI_MODEL_NAME") && nonempty_env("KIMI_MODEL_API_KEY") {
        return true;
    }
    let root = kimi_data_root();
    // Round-43 review: capped like every other family lane — an over-cap
    // file degrades to the same "cannot confirm authentication" answer a
    // parse failure gives.
    let oauth_credentials_valid = crate::support::read_text_file_capped(
        &root.join("credentials").join("kimi-code.json"),
        crate::support::VENDOR_CONFIG_READ_CAP_BYTES,
        "code kimi credentials",
    )
    .is_ok_and(|raw| kimi_credentials_valid(&raw));
    let Ok(config) = crate::support::read_text_file_capped(
        &root.join("config.toml"),
        crate::support::VENDOR_CONFIG_READ_CAP_BYTES,
        "code kimi config",
    ) else {
        return false;
    };
    kimi_runtime_config_ready(&config, oauth_credentials_valid)
}

/// Mirror of `introspect::kimi_credentials_valid`: both tokens must be
/// non-empty strings and `expires_at` a positive timestamp. Expiry itself is
/// not disqualifying — the kimi CLI refreshes access tokens automatically —
/// it only identifies a corrupted credential file.
fn kimi_credentials_valid(raw: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let token_present = ["access_token", "refresh_token"].into_iter().all(|key| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|token| !token.trim().is_empty())
    });
    let expiry_valid = value
        .get("expires_at")
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|expiry| expiry > 0);
    token_present && expiry_valid
}

/// Faithful mirror of `introspect::kimi_runtime_config_ready`: a default
/// model that resolves through an existing provider entry to a usable
/// credential (direct api_key, a `*_API_KEY` env entry, or OAuth state).
fn kimi_runtime_config_ready(raw: &str, oauth_credentials_valid: bool) -> bool {
    let Ok(config) = toml::from_str::<toml::Value>(raw) else {
        return false;
    };
    let Some(default_model) = config
        .get("default_model")
        .and_then(toml::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return false;
    };
    let Some(model) = config
        .get("models")
        .and_then(|models| models.get(default_model))
        .and_then(toml::Value::as_table)
    else {
        return false;
    };
    let Some(provider) = model
        .get("provider")
        .and_then(toml::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return false;
    };
    let model_ready = model
        .get("model")
        .and_then(toml::Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
        && model
            .get("max_context_size")
            .and_then(toml::Value::as_integer)
            .is_some_and(|value| value > 0);
    if !model_ready {
        return false;
    }
    let Some(provider) = config
        .get("providers")
        .and_then(|providers| providers.get(provider))
        .and_then(toml::Value::as_table)
    else {
        return false;
    };
    if provider
        .get("type")
        .and_then(toml::Value::as_str)
        .is_none_or(|value| value.trim().is_empty())
    {
        return false;
    }
    let direct_api_key = provider
        .get("api_key")
        .and_then(toml::Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let configured_env_api_key = provider
        .get("env")
        .and_then(toml::Value::as_table)
        .is_some_and(|env| {
            env.iter().any(|(name, value)| {
                name.ends_with("_API_KEY")
                    && value.as_str().is_some_and(|value| !value.trim().is_empty())
            })
        });
    let oauth_ready =
        provider.get("oauth").is_some_and(toml::Value::is_table) && oauth_credentials_valid;
    direct_api_key || configured_env_api_key || oauth_ready
}

/// Mirror of `introspect::kimi_data_root`: KIMI_CODE_HOME when set, else
/// `~/.kimi-code` (through the app's `user_home_dir` so Windows USERPROFILE
/// roots resolve identically).
fn kimi_data_root() -> PathBuf {
    if let Some(root) = std::env::var_os("KIMI_CODE_HOME").map(PathBuf::from) {
        return root;
    }
    pinvou3_lib::platform::paths::user_home_dir().join(".kimi-code")
}

/// The per-agent authentication probe shared by the `agents` renders and the
/// post-login re-check: env credentials / vendor status for the resolved
/// binary. No binary, no authentication.
fn agent_authenticated(agent: &str, cli_path: Option<&Path>) -> bool {
    match cli_path {
        Some(path) => match agent {
            "codex" => codex_authenticated(path),
            "claude" => claude_authenticated(path),
            "kimi" => kimi_authenticated(),
            _ => false,
        },
        None => false,
    }
}

/// The agent's minimum version from the imported `MIN_VERSIONS` table. The
/// fallback never fires for the codex|claude|kimi the parse gate admits; a
/// catalog entry outside the table must still render a row.
fn min_version_for(agent: &str) -> &'static str {
    MIN_VERSIONS
        .iter()
        .find(|(id, _)| *id == agent)
        .map(|(_, min)| *min)
        .unwrap_or("0.0.0")
}

fn probe_agent(agent: &str, agent_name: &str) -> AgentProbe {
    // The codex override gate hands back the verdict it already produced for
    // this exact binary, so the same `--version` is never spawned twice;
    // every other resolution path probes here. Banner-only codex output
    // classifies as a failed probe (see `classify_codex_probe`).
    let (cli_path, override_probe) = resolve_agent_cli(agent);
    let probe = override_probe
        .or_else(|| cli_path.as_deref().map(probe_cli_version))
        .map(|probe| {
            if agent == "codex" {
                classify_codex_probe(probe)
            } else {
                probe
            }
        });
    let version = match &probe {
        Some(VersionProbe::Version(text)) => Some(text.clone()),
        _ => None,
    };
    let min_version = min_version_for(agent);
    let version_supported = version
        .as_deref()
        .is_some_and(|version| version_supported_for(agent, version, min_version));
    let authenticated = agent_authenticated(agent, cli_path.as_deref());
    AgentProbe {
        agent_id: agent.to_owned(),
        agent_name: agent_name.to_owned(),
        cli_path,
        version,
        version_probe_failed: matches!(
            probe,
            Some(VersionProbe::Failed) | Some(VersionProbe::TimedOut)
        ),
        version_supported,
        min_version,
        authenticated,
    }
}

fn probe_all_agents() -> Vec<AgentProbe> {
    // Each probe is a pair of vendor children with 15s timeouts (version +
    // auth): sequentially, a cold or hung binary pair costs 60-90s before
    // the first output line. The probes are independent, so run them
    // concurrently and join in catalog order — the output stays
    // deterministic, only the wall clock shrinks to the slowest probe.
    // One degraded-row constructor for both failure modes below (spawn
    // refusal, panicked thread): the dead probe keeps its catalog identity
    // while reading as `version_probe_failed` instead of aborting the whole
    // listing or fabricating an installed/authenticated fact.
    let degraded = |descriptor: &AcpAgentDescriptor| AgentProbe {
        min_version: min_version_for(descriptor.agent_id),
        agent_id: descriptor.agent_id.to_owned(),
        agent_name: descriptor.agent_name.to_owned(),
        cli_path: None,
        version: None,
        version_probe_failed: true,
        version_supported: false,
        authenticated: false,
    };
    AcpPool::agent_catalog()
        .into_iter()
        .map(|descriptor| {
            // Same degrade doctrine as the join below: a failed spawn
            // (fd/memory exhaustion) is one degraded row, not an abort of
            // the whole listing.
            let spawned = std::thread::Builder::new()
                .name(format!("agent-probe-{}", descriptor.agent_id))
                .spawn(move || probe_agent(descriptor.agent_id, descriptor.agent_name));
            match spawned {
                Ok(handle) => (descriptor, Some(handle)),
                Err(_) => (descriptor, None),
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(descriptor, handle)| match handle {
            // A panicking probe thread degrades to a failed probe instead
            // of aborting the whole listing (the same doctrine the models
            // probe-local round applies): the other agents' rows still
            // render.
            Some(handle) => handle.join().unwrap_or_else(|_| degraded(&descriptor)),
            None => degraded(&descriptor),
        })
        .collect()
}

fn probe_json(probe: &AgentProbe) -> serde_json::Value {
    serde_json::json!({
        "agent_id": probe.agent_id,
        "agent_name": probe.agent_name,
        "installed": probe.installed(),
        "cli_found": probe.cli_path.is_some(),
        "cli_path": probe.cli_path.as_ref().map(|path| path.display().to_string()),
        "version": probe.version,
        // Distinguishes "probe failed/hung" from a genuinely too-old version
        // for JSON consumers (`version: null` alone is ambiguous).
        "version_probe_failed": probe.version_probe_failed,
        "version_supported": probe.version_supported,
        "min_version": probe.min_version,
        "authenticated": probe.authenticated,
    })
}

fn agents_list(output: OutputMode) -> Result<CliOutcome, CliError> {
    let probes = probe_all_agents();
    let human = crate::support::join_rows(&probes, |probe| {
        format!(
            "{}\t{}\t{}\t{}\t{}",
            probe.agent_id,
            probe.agent_name,
            if probe.installed() {
                "installed"
            } else if probe.version_probe_failed {
                // A cold binary, an unprobing one, or a hang is not the
                // same fact as a too-old version (the GUI distinguishes
                // TimedOut/Failed from Found and retries timeouts).
                "probe-failed"
            } else if probe.cli_path.is_some() {
                "version-too-old"
            } else {
                "not-installed"
            },
            crate::support::collapse_control_characters(probe.version.as_deref().unwrap_or("-"),),
            if probe.authenticated {
                "authenticated"
            } else {
                "-"
            },
        )
    });
    let value = serde_json::json!({ "agents": probes.iter().map(probe_json).collect::<Vec<_>>() });
    Ok(success(render(output, human, &value)))
}

fn agents_status(agent: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let descriptor = AcpPool::agent_catalog()
        .into_iter()
        .find(|descriptor| descriptor.agent_id == agent);
    let agent_name = descriptor
        .map(|descriptor| descriptor.agent_name)
        .unwrap_or(agent);
    let probe = probe_agent(agent, agent_name);
    let value = probe_json(&probe);
    let human = format!(
        "agent: {}\nname: {}\ninstalled: {}\nversion: {}\nmin_version: {}\nauthenticated: {}\npath: {}",
        probe.agent_id,
        probe.agent_name,
        if probe.installed() { "yes" } else { "no" },
        crate::support::collapse_control_characters(probe.version.as_deref().unwrap_or("-")),
        probe.min_version,
        if probe.authenticated { "yes" } else { "no" },
        // The path comes from PATH resolution over user-controlled
        // directories, so the human block collapses it like the version cell
        // beside it (the JSON above keeps it verbatim).
        probe
            .cli_path
            .as_ref()
            .map(|path| crate::support::collapse_control_characters(&path.display().to_string()))
            .unwrap_or_else(|| "-".to_owned()),
    );
    Ok(success(render(output, human, &value)))
}

// ── login / logout ──────────────────────────────────────────────────────────

fn login_url_allowed(agent: &str, url: &str) -> bool {
    match agent {
        "codex" => {
            url.starts_with("https://auth.openai.com/")
                || url.starts_with("https://platform.openai.com/")
        }
        "claude" => {
            url.starts_with("https://claude.com/")
                || url.starts_with("https://claude.ai/")
                || url.starts_with("https://platform.claude.com/")
        }
        "kimi" => url.starts_with("https://www.kimi.com/") || url.starts_with("https://kimi.com/"),
        _ => false,
    }
}

/// Mirrors `login::extract_agent_login_url`: the last `https://` URL whose
/// host is on the agent's allow-list.
fn extract_login_url(agent: &str, output: &str) -> Option<String> {
    output
        .match_indices("https://")
        .filter_map(|(start, _)| {
            let tail = &output[start..];
            let end = tail
                .char_indices()
                .find_map(|(index, character)| {
                    (character.is_whitespace()
                        || character.is_control()
                        || matches!(character, '"' | '\'' | '<' | '>'))
                    .then_some(index)
                })
                .unwrap_or(tail.len());
            let candidate = tail[..end].trim_end_matches(['.', ',', ')', ']']);
            login_url_allowed(agent, candidate).then(|| candidate.to_string())
        })
        .last()
}

/// Shape gate for a claude authorization code, shared by the pre-spawn
/// validation of the `--code`/`--code-env` lanes and the deferred stdin read
/// (which must accept exactly what those lanes accept): non-empty, at most
/// 4096 bytes, no control characters. The value is trimmed before the check.
fn valid_login_code(trimmed: &str) -> bool {
    !trimmed.is_empty() && trimmed.len() <= 4096 && !trimmed.chars().any(char::is_control)
}

/// Exact-value strip of the authorization code this process wrote to the
/// child's stdin, applied to the captured transcript before the heuristic
/// redaction pass: a short, non-secret-shaped code the vendor CLI echoed
/// back would survive `redact_secret` alone. The value is trimmed the same
/// way the stdin write trims it, so the echoed copy matches byte for byte.
fn strip_login_code<'a>(combined: &'a str, code: Option<&str>) -> std::borrow::Cow<'a, str> {
    match code {
        Some(value) if !value.trim().is_empty() => {
            combined.replace(value.trim(), "[REDACTED]").into()
        }
        _ => combined.into(),
    }
}

/// Mirrors `login::extract_device_code`: `user_code=` in the URL, or the
/// "enter code:"/"user code:" prompt, validated like `valid_device_code`.
fn extract_device_code(output: &str, login_url: Option<&str>) -> Option<String> {
    let valid = |code: &str| {
        (4..=32).contains(&code.len())
            && code
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
    };
    if let Some(url) = login_url
        && let Some(value) = url.split("user_code=").nth(1)
    {
        let code = value
            .split(|character: char| character == '&' || character.is_whitespace())
            .next()
            .unwrap_or_default();
        if valid(code) {
            return Some(code.to_string());
        }
    }
    ["enter code:", "user code:"]
        .into_iter()
        .find_map(|marker| {
            let start = output.to_ascii_lowercase().rfind(marker)? + marker.len();
            let code = output[start..].split_whitespace().next()?;
            valid(code).then(|| code.to_string())
        })
}

/// Which login pipe a drain event came from; the two transcripts are
/// concatenated in a fixed order, so they cannot be pooled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginStream {
    Stdout,
    Stderr,
}

/// The two things a user must act on while the vendor CLI is still running.
#[derive(Debug)]
enum LoginArtifact {
    Url(String),
    Code(String),
}

/// What a login drain thread reports: artefacts the moment they appear in the
/// pipe, then the full captured transcript once that pipe reaches EOF.
#[derive(Debug)]
enum LoginDrainEvent {
    Artifact(LoginArtifact),
    Finished(LoginStream, String),
}

/// Incremental drain for the login pipes. It keeps everything the
/// `--version` probe's reader drain guarantees for the transcript — a
/// bounded 64 KiB tail with UTF-8-safe eviction, decoded once at the end so
/// no multi-byte character split across a read boundary becomes U+FFFD —
/// and adds a scan of each newly completed
/// line for the agent's login URL and device code, pushed onto `tx` at once.
/// Without this the whole point of `code login` was unreachable: the vendor
/// CLI holds the flow open until the user opens the link, but the link sat
/// unread in this buffer for the entire 600 s (kimi 1800 s) wait.
///
/// Structural mirror of `connectors::drain_for_url` (detached reader thread,
/// artefacts on an mpsc channel, each emitted at most once, the consumer
/// announcing them on stderr so `--output json` keeps stdout a single line).
/// The two cannot share one helper: that family matches a per-connector auth
/// domain allow-list line by line, while this family's extractors are
/// agent-aware whole-text scans (`extract_login_url` / `extract_device_code`)
/// that must run over a text slice, not a line.
///
/// Nothing else from the stream is streamed live — only the URL and the code
/// — and the authorization code is never re-emitted as a "device code".
/// `code` is the live strip set shared with the stdin writer: the
/// `--code`/`--code-env` lanes pre-load the value they already hold, and the
/// `--code-stdin` lane publishes the value it reads later (the scans re-read
/// the slot for every completed line), so a vendor CLI that echoes the code
/// back cannot have it re-emitted live on any lane. The final-transcript
/// exact-value strip at the end of `code login` stays as the second net.
fn spawn_login_drain<R: Read + Send + 'static>(
    agent: String,
    stream: LoginStream,
    pipe: Option<R>,
    code: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    tx: std::sync::mpsc::Sender<LoginDrainEvent>,
) {
    std::thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            let _ = tx.send(LoginDrainEvent::Finished(stream, String::new()));
            return;
        };
        let mut bytes: Vec<u8> = Vec::new();
        // Line-assembly buffer for the live scan, separate from the capped
        // transcript tail above: a URL or a code prompt can straddle a 2 KiB
        // read boundary, so only whole lines are ever scanned — emitting a
        // truncated authorize link would be worse than emitting none. A
        // newline can never fall inside a multi-byte character, so the lossy
        // decode of a completed-lines slice is exact.
        let mut scan: Vec<u8> = Vec::new();
        let mut url_sent = false;
        let mut code_sent = false;
        let mut chunk = [0u8; 2048];
        loop {
            let read = match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            bytes.extend_from_slice(&chunk[..read]);
            evict_past_cap(&mut bytes, 65_536);
            if url_sent && code_sent {
                // Both artefacts are out; the rest of this pipe is transcript
                // only, so skip the scan entirely.
                continue;
            }
            scan.extend_from_slice(&chunk[..read]);
            let Some(end) = scan.iter().rposition(|byte| *byte == b'\n') else {
                if scan.len() > 65_536 {
                    // A newline-free flood must not grow this buffer without
                    // limit. The transcript tail above still carries the
                    // bytes, so the post-exit extraction can still find an
                    // artefact this live scan gave up on.
                    scan.clear();
                }
                continue;
            };
            let completed: Vec<u8> = scan.drain(..=end).collect();
            let text = String::from_utf8_lossy(&completed);
            let held_code = code
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let text = strip_login_code(&text, held_code.as_deref());
            let mut artifacts: Vec<LoginArtifact> = Vec::new();
            if !url_sent && let Some(found) = extract_login_url(&agent, &text) {
                url_sent = true;
                // The device code frequently rides in the link itself
                // (`...authorize_device?user_code=...`); take it from
                // there rather than waiting for a separate prompt line
                // the vendor may never print.
                let from_url = extract_device_code("", Some(found.as_str()));
                artifacts.push(LoginArtifact::Url(found));
                if let Some(device) = from_url {
                    code_sent = true;
                    artifacts.push(LoginArtifact::Code(device));
                }
            }
            if !code_sent && let Some(device) = extract_device_code(&text, None) {
                code_sent = true;
                artifacts.push(LoginArtifact::Code(device));
            }
            // A closed channel means the wait loop is already gone, so there
            // is nobody left to report to — stop reading rather than keep
            // filling a buffer nothing will read.
            let mut consumer_gone = false;
            for artifact in artifacts {
                if tx.send(LoginDrainEvent::Artifact(artifact)).is_err() {
                    consumer_gone = true;
                    break;
                }
            }
            if consumer_gone {
                break;
            }
        }
        let _ = tx.send(LoginDrainEvent::Finished(
            stream,
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    });
}

/// Folds one drain event into the login wait state. Artefacts are announced
/// on stderr the first time they are seen — stdout and stderr can both carry
/// the link, and vendor CLIs repeat it, so the `is_none()` guards are what
/// make "emit each artefact once" hold across both pipes and both channels.
fn apply_login_event(
    event: LoginDrainEvent,
    streamed_url: &mut Option<String>,
    streamed_code: &mut Option<String>,
    transcripts: (&mut String, &mut String),
    finished: &mut usize,
) {
    let (out_text, err_text) = transcripts;
    match event {
        LoginDrainEvent::Artifact(LoginArtifact::Url(found)) => {
            if streamed_url.is_none() {
                note!("login link: {found}");
                *streamed_url = Some(found);
            }
        }
        LoginDrainEvent::Artifact(LoginArtifact::Code(found)) => {
            if streamed_code.is_none() {
                note!("device code: {found}");
                *streamed_code = Some(found);
            }
        }
        LoginDrainEvent::Finished(LoginStream::Stdout, text) => {
            *out_text = text;
            *finished += 1;
        }
        LoginDrainEvent::Finished(LoginStream::Stderr, text) => {
            *err_text = text;
            *finished += 1;
        }
    }
}

/// Reads the `--code-stdin` authorization code, once the wait loop has
/// signalled that the login URL is on this terminal (the interactive lane's
/// deferred read). Identical cap and validation to the pre-spawn read the
/// `--code`/`--code-env` lanes perform up front: bounded like
/// `resolve_secret`, an unbounded stdin read lets `yes | pinvou code login
/// claude --code-stdin` exhaust memory before the 4096-char validity check
/// ever runs. Runs inside the stdin writer thread, so its errors are
/// reported as a note the way the drains report theirs — there is no
/// outcome left to fail by then; the login either completes on the
/// already-known code or times out like any other stuck flow.
fn read_deferred_login_code() -> Option<String> {
    // The interactive hint: this lane's read returns at EOF, not at a
    // newline, so a terminal user who types the code and presses Enter
    // would otherwise sit in silence until the login deadline expires with
    // `code_login_timeout`. Piped callers are unaffected — their write end
    // closes and the read returns — and they skip the hint with the TTY
    // check.
    use std::io::IsTerminal as _;
    if std::io::stdin().is_terminal() {
        note!(
            "code login: paste the authorization code, then press Ctrl-D (end of input) — \
             this lane reads stdin to EOF"
        );
    }
    let mut raw = String::new();
    let mut bounded = std::io::stdin().take(64 * 1024 + 1);
    if let Err(error) = bounded.read_to_string(&mut raw) {
        note!("code login: cannot read code from stdin: {error}");
        return None;
    }
    if raw.len() > 64 * 1024 {
        note!("code login: stdin authorization code exceeds the 64 KiB read cap");
        return None;
    }
    if !valid_login_code(raw.trim()) {
        note!("code login: invalid claude authorization code");
        return None;
    }
    Some(raw)
}

fn login_executable(agent: &str) -> Result<PathBuf, CliError> {
    let (cli_path, _) = resolve_agent_cli(agent);
    cli_path.ok_or_else(|| {
        CliError::failed(format!(
            "code_login_cli_missing: {agent} CLI not found; install it first \
             (`pinvou code agents status {agent}` shows the probe result)"
        ))
    })
}

fn login_args(agent: &str) -> &'static [&'static str] {
    // codex and kimi run the same bare `login` subcommand (parse's
    // require_agent pins the input, so the default arm covers both).
    match agent {
        "claude" => &["auth", "login"],
        _ => &["login"],
    }
}

/// `code login <agent>`: spawns the same login command the GUI's
/// `login_acp_agent` runs, buffers its output, extracts the allow-listed
/// authorization URL / device code, and waits for the flow to finish
/// (bounded like the GUI: 600s, kimi 1800s).
///
/// The URL and the device code are announced on stderr the moment the vendor
/// CLI prints them, not when it exits: the child stays alive precisely until
/// the user opens the link (kimi's device-code flow cannot be completed
/// otherwise), so a link published only at exit is published too late. Only
/// those two artefacts stream live; the rest of the transcript is still
/// echoed once, redacted, at the end. A timeout still surfaces the login link
/// captured so far — the URL is the only actionable part of the transcript.
///
/// The claude authorization code is accepted via `--code-env VAR` /
/// `--code-stdin` (plaintext argv is deliberately not offered — argv leaks
/// through shell history and process listings; `--code C` remains for callers
/// that already hold it in argv) and is written to the child's stdin; the
/// child reads it when it prompts.
///
/// The two `--code`/`--code-env` lanes are for callers that already hold the
/// code, so their value is validated before anything is spawned. The
/// `--code-stdin` lane is the interactive one, and it waits: in a real claude
/// flow the user can only hold the code after this CLI has printed the
/// authorize URL (round-18 finding: the code used to be read before the child
/// even existed — before any URL could be visible — and stdin was closed
/// right after). The wait loop therefore signals the stdin writer thread the
/// moment it announces the URL on stderr; only then is the invoker's stdin
/// read (same 64 KiB cap, same shape validation) and forwarded to the child.
/// The child's stdin stays open for its whole lifetime after that one write —
/// the GUI keeps the login child's stdin open through the entire login
/// (`login_inputs` is only cleared when the login future finishes), instead
/// of delivering an EOF mid-flow.
///
/// The login child runs in its own process group (see
/// `support::set_process_group`), and its group is registered with
/// `support::supervise` for the child's whole lifetime so an interrupt that
/// kills this CLI takes the login child down with it instead of orphaning a
/// kimi login that can legitimately run to 1800 s; the group is forgotten
/// once this flow has waited for (or killed) the child, the same bracket
/// every supervised spawn site uses.
fn login(
    agent: &str,
    code: Option<LoginCodeSource>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // The claude-only gate first: which source the caller asked for is
    // decidable from argv alone, so the same misuse keeps one exit class
    // whether or not the named env var happens to be set (round-39 review:
    // resolving the env var first made `--code-env C` exit 1 when C was
    // unset but exit 2 when it was set, while `--code C` always exited 2).
    if code.is_some() && agent != "claude" {
        return Err(CliError::usage(format!(
            "code login {agent} does not accept an authorization code; only the claude \
             login flow consumes one"
        )));
    }
    // Resolve the code lane as far as it can be before the child exists.
    // `--code`/`--code-env` are for callers that already hold the code, so
    // their value resolves (and is validated) up front — a missing or empty
    // env var must fail before spawning anything. `--code-stdin` is the
    // interactive lane: the user cannot hold the code before the child has
    // printed the authorize URL (round-18 finding: the pre-spawn read
    // consumed the invoker's stdin before any URL existed), so its value
    // stays deferred — the wait loop below hands it to the stdin writer
    // thread only after the URL has been announced on stderr.
    let argv_code = matches!(code, Some(LoginCodeSource::Arg(_)));
    let (code, stdin_code_deferred): (Option<String>, bool) = match code {
        Some(LoginCodeSource::Arg(raw)) => (Some(raw), false),
        Some(LoginCodeSource::Env(var)) => {
            let value = std::env::var(&var).map_err(|_| {
                CliError::failed(format!(
                    "code_login_env_missing: authorization code environment variable \
                     {var} is not set"
                ))
            })?;
            if value.trim().is_empty() {
                return Err(CliError::failed(format!(
                    "code_login_env_empty: authorization code environment variable {var} is empty"
                )));
            }
            (Some(value), false)
        }
        Some(LoginCodeSource::Stdin) => {
            // Deferred: no byte of the invoker's stdin may be consumed before
            // the URL artifact has been announced on stderr. The read (same
            // 64 KiB cap, same validation) then runs inside the stdin writer
            // thread, so the deadline loop below is never parked by it — the
            // same unbounded-read hazard the pre-spawn version posed to the
            // `yes | …` case, just relocated.
            (None, true)
        }
        None => (None, false),
    };
    if let Some(code) = code.as_deref()
        && !valid_login_code(code.trim())
    {
        // Round-41 review: an argv `--code` value is usage-class — the
        // invoker controls it at the command line. An env-var value is
        // content read after parse, so the family's documented exit
        // rule (argv-decidable → 2, env/stdin content → 1) routes it
        // to `failed`, matching the missing/empty arms above and the
        // deferred stdin lane's in-thread validation.
        if argv_code {
            return Err(CliError::usage("invalid claude authorization code"));
        }
        return Err(CliError::failed(
            "code_login_code_invalid: the authorization code from the environment is empty, \
             over the 4096-byte limit, or carries control characters",
        ));
    }
    let executable = login_executable(agent)?;
    let mut command = crate::support::build_command(&executable, login_args(agent));
    crate::support::set_process_group(&mut command);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // The kill guard: `set_process_group` above put the child in its own
    // group, and that is exactly what orphans it if this CLI dies without
    // this flow's own exit paths running (kimi can legitimately run to
    // 1800 s; round-18 finding) — `supervise` forwards a terminal SIGINT to
    // the group while this login flow is alive. Every exit below pairs the
    // registration with a forget, so the pgid is never left registered for
    // the OS to recycle onto an unrelated process (the same bracket
    // `support/supervise.rs` documents for spawn sites). `spawn_supervised`
    // performs spawn + registration with the interrupt signals blocked, so
    // no interrupt can slip the gap between the two.
    let mut child = crate::support::supervise::spawn_supervised(&mut command).map_err(|error| {
        CliError::failed(format!("code login({agent}): cannot spawn CLI: {error}"))
    })?;
    // Drop covers every exit the explicit pairs below miss (including a
    // panic mid-lane); the wait-error arm kills BEFORE the drop's forget,
    // and the pre-grace release below stays explicitly ordered.
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // The drains report through a channel instead of join handles: a
    // grandchild (a browser or helper the vendor CLI spawned) can inherit
    // the pipes and outlive the reaped child, and an unbounded `join()`
    // here would hang the CLI after login finished — the same hazard the
    // auth probe bounds one room over. The threads stay unjoined for exactly
    // that reason; the channel is what bounds the wait.
    //
    // The channel carries artefacts as well as the two final transcripts, so
    // the deadline loop below can surface the authorize link and the device
    // code while the child is still waiting on the user (see
    // `spawn_login_drain`).
    let (events_tx, events_rx) = std::sync::mpsc::channel::<LoginDrainEvent>();
    // The live strip set shared by both drain scanners and the stdin
    // writer: the immediate lanes pre-load the code they already hold, and
    // the `--code-stdin` lane publishes the value it reads later — so a
    // vendor CLI that echoes the pasted code back cannot have it re-emitted
    // live as a "device code" either (the header invariant above).
    let login_code_slot: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(code.as_deref().map(str::to_owned)));
    spawn_login_drain(
        agent.to_owned(),
        LoginStream::Stdout,
        stdout,
        login_code_slot.clone(),
        events_tx.clone(),
    );
    spawn_login_drain(
        agent.to_owned(),
        LoginStream::Stderr,
        stderr,
        login_code_slot.clone(),
        events_tx,
    );
    // The stdin writer runs on its own thread so it can never park the
    // deadline loop below: the code is up to the GUI's 4096-char max, which
    // exceeds the 4 KiB Windows pipe buffer, so a child that never reads
    // stdin would block the write indefinitely. The thread is deliberately
    // not joined — if the write is still parked when the deadline (or the
    // child's own exit) closes the pipe, the write fails with EPIPE and the
    // thread exits on its own.
    //
    // With a `--code`/`--code-env` value the write happens immediately (the
    // caller already held the code when it invoked the CLI). The
    // `--code-stdin` lane instead parks on `code_gate` until the wait loop
    // has announced the URL on stderr (two-phase semantics, the same order
    // the GUI's `submit_agent_login_code` enforces): the user cannot hold
    // the code before seeing the URL, so the child's stdin sees bytes only
    // after the URL is on this terminal. The gate's channel — not the
    // invoker's stdin — is what the writer waits on, so an invoker that
    // never sends the code stalls in the deadline like every other stuck
    // flow instead of blocking a pipe read the deadline cannot bound.
    //
    // stdin EOF timing is agent-scoped like the GUI's, whose `run_agent_login`
    // drops the child's stdin immediately for every backend except claude
    // and holds claude's open through the whole login (round-18 finding's
    // "stdin is closed afterwards" half: a writer thread that returns after
    // the write delivers an EOF mid-flow). So claude's writer parks on
    // `stdin_park` after its write and the wait loop below releases it only
    // once the waiting is over — deadline, failure or completion — at the
    // same point the child's group is forgotten. Every other agent keeps the
    // old immediate-EOF behavior, vendor flows that fail fast on EOF
    // included.
    let (code_gate_tx, code_gate_rx) = std::sync::mpsc::channel::<()>();
    let (stdin_park_tx, stdin_park_rx) = std::sync::mpsc::channel::<()>();
    // The same slot doubles as the parking spot for the transcript
    // redaction below: the immediate lanes carry theirs in `code`, and
    // either value must be stripped from the echoed transcript for the same
    // reason — a short, non-secret-shaped code the vendor CLI echoed back
    // would survive `redact_secret` alone.
    let deferred_code_slot = login_code_slot;
    {
        use std::io::Write as _;
        let stdin = child.stdin.take();
        let code = code.as_deref().map(str::to_owned);
        let hold_stdin_open = agent == "claude";
        let deferred_code_slot = deferred_code_slot.clone();
        std::thread::spawn(move || {
            let Some(mut stdin) = stdin else {
                return;
            };
            if !stdin_code_deferred {
                if let Some(code) = code {
                    let _ = writeln!(stdin, "{}", code.trim());
                    let _ = stdin.flush();
                }
            } else {
                // --code-stdin: wait for the URL announcement before reading.
                // The child stays alive through the whole wait; a gate closed
                // without the URL (deadline, drains gone, CLI exit paths)
                // unwinds this thread without reading or writing anything.
                if code_gate_rx.recv().is_err() {
                    return;
                }
                if let Some(code) = read_deferred_login_code() {
                    *deferred_code_slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(code.clone());
                    let _ = writeln!(stdin, "{}", code.trim());
                    let _ = stdin.flush();
                }
            }
            if !hold_stdin_open {
                return;
            }
            // claude: hold the pipe open until the wait loop is done with the
            // child; `stdin_park` closes (drop or send) only at that point,
            // and the drop of `stdin` below is the EOF the vendor sees.
            let _ = stdin_park_rx.recv();
        });
    }
    let deadline = Duration::from_secs(if agent == "kimi" { 1800 } else { 600 });
    let started = Instant::now();
    let mut timed_out = false;
    // Artefacts already announced on stderr, so the exit paths below do not
    // print the same link twice.
    let mut streamed_url: Option<String> = None;
    let mut streamed_code: Option<String> = None;
    let mut out_text = String::new();
    let mut err_text = String::new();
    let mut finished_streams = 0usize;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                // The wait itself failed; the child may still be running, so
                // it goes down with the group like every other exit path.
                crate::support::kill_process_tree(&mut child);
                return Err(CliError::failed(format!("code login({agent}): {error}")));
            }
        }
        if started.elapsed() > deadline {
            // `kill_process_tree` signals the group and then reaps the child
            // itself, so no zombie survives this path.
            crate::support::kill_process_tree(&mut child);
            timed_out = true;
            break None;
        }
        // The 100 ms poll tick is spent waiting on the drains instead of
        // sleeping, so an artefact reaches the terminal within a tick of the
        // vendor CLI printing it. That is the whole point of this flow: the
        // child deliberately stays alive until the user opens the link, so
        // anything published only after it exits is published too late.
        match events_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => {
                let url_arrived = matches!(event, LoginDrainEvent::Artifact(LoginArtifact::Url(_)))
                    && streamed_url.is_none();
                apply_login_event(
                    event,
                    &mut streamed_url,
                    &mut streamed_code,
                    (&mut out_text, &mut err_text),
                    &mut finished_streams,
                );
                if url_arrived {
                    // First URL announcement: the user can go get the code
                    // now, so the deferred stdin read may start.
                    let _ = code_gate_tx.send(());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            // Both drains are gone (pipes closed early, or a reader died).
            // Keep the poll cadence so the deadline and `try_wait` above
            // still run; a `recv` on a dead channel returns instantly and
            // would otherwise spin this loop.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    // One short grace for the drains once the child is gone; in the timeout
    // case the killed child's pipes close so the readers finish promptly.
    // When a straggler still holds a pipe, proceed with whatever was
    // captured — the readers die with this process and cannot reach the
    // transcript. Both streams share the one budget (it used to be 5 s each,
    // sequentially) because they now report on one channel.
    // The waiting is over (status, timeout kill, or failure kill). Release
    // the held-open claude stdin BEFORE the drain grace below: the vendor's
    // own descendants can inherit the pipe's read end (a helper the CLI
    // spawned and left behind), and until this end closes they also hold the
    // write ends of the transcript pipes the drains are waiting on — the
    // grace would expire with empty transcripts otherwise. The park drop is
    // the end-of-login EOF, the same release the GUI's login future performs.
    drop(stdin_park_tx);
    // A deferred stdin read that never got its URL is likewise over: the
    // gate close unwinds the writer thread without touching the invoker's
    // stdin.
    drop(code_gate_tx);
    // The child is reaped (or killed-and-reaped) by the wait loop above, so
    // the registration is released BEFORE the drain grace, which can hold
    // for seconds — an interrupt in that window must not forward-signal a
    // pgid the OS may already have recycled.
    group.release();
    let grace = Instant::now() + Duration::from_secs(5);
    while finished_streams < 2 {
        let remaining = grace.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match events_rx.recv_timeout(remaining) {
            Ok(event) => apply_login_event(
                event,
                &mut streamed_url,
                &mut streamed_code,
                (&mut out_text, &mut err_text),
                &mut finished_streams,
            ),
            Err(_) => break,
        }
    }
    let combined = format!("{out_text}\n{err_text}");
    // Exact-value strip of the authorization code this process wrote to the
    // child's stdin before the heuristic pass: a short, non-secret-shaped
    // code the vendor CLI echoed back would survive `redact_secret` alone.
    // Whichever lane carried it — the immediate lanes in `code`, the
    // deferred lane's post-URL read in its slot — redacts the same way.
    let deferred_code = deferred_code_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let combined = strip_login_code(&combined, code.as_deref().or(deferred_code.as_deref()));
    // The transcript echo (redact → human gate → credential-marker withhold)
    // and the "; last login link:" suffix are shared verbatim by the timeout
    // path and the exit paths below — one closure each, so the two
    // hand-copied blocks cannot drift.
    //
    // The vendor login output is echoed once, redacted: login transcripts are
    // exactly what users paste into issues, so the bulk of the stream must
    // never reach the terminal unredacted. (The login URL and the device code
    // are the two exceptions, already streamed live by the drains above —
    // they are what the user must act on, and they are extracted through the
    // agent allow-list rather than passed through verbatim.) It goes to
    // stderr and only in human mode, so `--output json` stdout stays a single
    // serde_json line.
    let echo_login_transcript = |combined: &str| {
        // Unlike the unconditionally-printed single-line link above, the
        // multi-line transcript dump is human-gated: `--output json`
        // keeps stderr free of it.
        let echoed = pinvou3_lib::platform::credential_store::redact_secret(combined);
        if output == OutputMode::Human && !echoed.trim().is_empty() {
            if login_echo_withheld(combined) {
                note!(
                    "login transcript withheld: it carries credential markers the shape-based redaction cannot scrub"
                );
            } else {
                note!("{echoed}");
            }
        }
    };
    let login_link_hint = |login_url: &Option<String>| match login_url {
        Some(url) => format!("; last login link: {url}"),
        None => String::new(),
    };
    if timed_out {
        // The buffered transcript would die with this error otherwise, and
        // its login link is exactly what the user needs to finish the flow.
        // The full-transcript scan stays the source of truth for the error
        // hint below; the note only fires for a link the live drain never
        // published — one that arrived without a trailing newline, or after
        // the transcript tail evicted the line the drain would have scanned.
        let login_url = extract_login_url(agent, &combined);
        if let Some(url) = &login_url
            && streamed_url.as_deref() != Some(url.as_str())
        {
            note!("login link: {url}");
        }
        echo_login_transcript(&combined);
        let link_hint = login_link_hint(&login_url);
        return Err(CliError::failed(format!(
            "code_login_timeout: authorization wait timed out; rerun `pinvou code login`{link_hint}"
        )));
    }
    let status = status.expect("loop only breaks with a status or returns");
    echo_login_transcript(&combined);
    let login_url = extract_login_url(agent, &combined);
    let device_code = extract_device_code(&combined, login_url.as_deref());
    let state = if status.success() {
        "completed"
    } else {
        "failed"
    };
    let value = serde_json::json!({
        "agent": agent,
        "status": state,
        "exit_code": status.code(),
        "login_url": login_url,
        "device_code": device_code,
    });
    let human = format!(
        "login {agent}: {state}\nlogin_url: {}\ndevice_code: {}",
        login_url.as_deref().unwrap_or("-"),
        device_code.as_deref().unwrap_or("-"),
    );
    if status.success() {
        // Mirror the GUI's post-login re-check: a successful process exit does
        // not guarantee a usable credential (kimi can complete OAuth yet fail
        // to write the model config; codex/claude probes re-run here).
        if !agent_authenticated(agent, Some(&executable)) {
            return Err(CliError::failed(format!(
                "code_login_not_authenticated: {agent} login process completed but the \
                 authentication probe does not report a usable credential yet; check \
                 `pinvou code agents status {agent}`"
            )));
        }
        Ok(success(render(output, human, &value)))
    } else {
        // Same rationale as the timeout path above: the captured login link
        // is the only actionable part of a failed flow, so it survives into
        // the error.
        let link_hint = login_link_hint(&login_url);
        Err(CliError::failed(format!(
            "code_login_failed: {agent} login process exited with {}{link_hint}",
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".to_owned())
        )))
    }
}

/// `code logout <agent>`: runs the same non-interactive logout subcommand the
/// GUI's `logout_acp_agent` uses (`codex logout` / `claude auth logout` /
/// `kimi provider remove managed:kimi-code`). Erases the vendor CLI's stored
/// credentials, so it requires `--yes` like every other destructive action.
fn logout(agent: &str, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    // No unknown-agent arm: parse already ran `require_agent` with the pinned
    // codex|claude|kimi message, so this lane matches `login_args`' shape and
    // defaults the kimi subcommand.
    let args: &[&str] = match agent {
        "codex" => &["logout"],
        "claude" => &["auth", "logout"],
        _ => &["provider", "remove", "managed:kimi-code"],
    };
    // Logout resolves the same binary as login but reports its own error: a
    // missing CLI on a logout action is "nothing to log out", not a
    // login-flow failure.
    let (resolved, _) = resolve_agent_cli(agent);
    let executable = resolved.ok_or_else(|| {
        CliError::failed(format!(
            "code_logout_cli_missing: {agent} CLI not found; there is nothing to log \
                 out (`pinvou code agents status {agent}` shows the probe result)"
        ))
    })?;
    // Bounded like the login flow (logout is a fast subcommand; a hung
    // vendor CLI must not block the terminal forever).
    let mut command = crate::support::build_command(&executable, args);
    crate::support::set_process_group(&mut command);
    // The same kill guard the login flow brackets its child with
    // (see `code login` above): `set_process_group` put this child in its
    // own group, and `supervise` forwards a terminal SIGINT to that group
    // while this flow is alive so this CLI's death cannot orphan the vendor
    // child. Every exit below pairs the registration with a forget, so the
    // pgid is never left registered for the OS to recycle onto an unrelated
    // process (the same bracket `support/supervise.rs` documents for spawn
    // sites). `spawn_supervised` performs spawn + registration with the
    // interrupt signals blocked, so no interrupt can slip the gap between
    // the two.
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = crate::support::supervise::spawn_supervised(&mut command)
        .map_err(|error| CliError::failed(format!("code logout({agent}): {error}")))?;
    // Drop covers every exit below (the kill arms kill BEFORE the drop's
    // forget), so the pairing survives a panic mid-lane too.
    let group = crate::support::supervise::GroupGuard::arm(child.id());
    let status = match child.wait_timeout(Duration::from_secs(LOGOUT_TIMEOUT_SECS)) {
        Ok(status) => status,
        Err(error) => {
            // The wait itself failed; the child may still be running, so it
            // goes down with the group like every other exit path.
            crate::support::kill_process_tree(&mut child);
            return Err(CliError::failed(format!("code logout({agent}): {error}")));
        }
    };
    let Some(status) = status else {
        // `kill_process_tree` signals the group and then reaps the child
        // itself, so no zombie survives this path.
        crate::support::kill_process_tree(&mut child);
        return Err(CliError::failed(format!(
            "code_logout_failed: {agent} logout did not finish within \
             {LOGOUT_TIMEOUT_SECS}s (killed)"
        )));
    };
    // The child has exited and the wait has reaped it, so an interrupt from
    // here on must not signal a group the OS may have already recycled.
    group.release();
    if !status.success() {
        return Err(CliError::failed(format!(
            "code_logout_failed: {agent} logout command exited with {}",
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".to_owned())
        )));
    }
    let value = serde_json::json!({ "agent": agent, "action": "logged_out" });
    Ok(success(render(
        output,
        format!("logged out {agent}"),
        &value,
    )))
}

// ── providers ───────────────────────────────────────────────────────────────

fn providers_list(agent: Option<&str>, output: OutputMode) -> Result<CliOutcome, CliError> {
    let manager = open_providers()?;
    let agents: Vec<String> = match agent {
        // The list lane is the one provider command whose agent is not
        // validated at parse, so the same codex|claude|kimi admission the
        // parse-time `require_agent` applies elsewhere lives here.
        Some(agent) => vec![require_agent(Some(agent), &providers_usage())?],
        None => vec!["codex".to_owned(), "claude".to_owned(), "kimi".to_owned()],
    };
    let mut views = Vec::new();
    for agent in &agents {
        let view = manager
            .list(agent)
            .map_err(|error| crate::support::store_error("code", "providers list", agent, error))?;
        views.push((agent.clone(), view));
    }
    if views.len() == 1 {
        let (agent, view) = &views[0];
        let value = serde_json::json!({ "agent": agent, "providers": view });
        let human = render_provider_view(agent, view);
        Ok(success(render(output, human, &value)))
    } else {
        let value = serde_json::json!({
            "agents": views
                .iter()
                .map(|(agent, view)| serde_json::json!({ "agent": agent, "providers": view }))
                .collect::<Vec<_>>(),
        });
        let human =
            crate::support::join_rows(&views, |(agent, view)| render_provider_view(agent, view));
        Ok(success(render(output, human, &value)))
    }
}

fn render_provider_view(agent: &str, view: &AcpProvidersView) -> String {
    let mut lines = vec![format!(
        "agent: {}\tofficial: {}\tcurrent: {}\texternal: {}",
        agent,
        view.official_active,
        view.current_provider_id.as_deref().unwrap_or("-"),
        view.external_active,
    )];
    for provider in &view.providers {
        // Round-40 review: the id/name/base_url cells are user-controlled
        // store data and go through the row sanitizer like every other
        // vendor- or user-fed cell in this module — the row contract must
        // not depend on which cell happened to be machine-made.
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            crate::support::collapse_control_characters(&provider.id),
            crate::support::collapse_control_characters(&provider.name),
            crate::support::collapse_control_characters(&provider.base_url),
            serde_json::to_value(provider.wire_api)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            provider.model.as_deref().unwrap_or("-"),
            if provider.has_credential {
                "key-set"
            } else {
                "no-key"
            },
            provider
                .context_window
                .map(|window| window.to_string())
                .unwrap_or_else(|| "-".to_owned()),
        ));
    }
    lines.join("\n")
}

fn parse_wire_api_value(value: Option<&str>) -> Result<ProviderWireApi, CliError> {
    // `ProviderWireApi::parse` is the single source of truth for the accepted
    // set (None → anthropic; anthropic; openai|openai_compatible|chat; kimi),
    // so an error here always means an unlisted value; interpolate the raw
    // input rather than the parse error to keep the usage wording stable.
    ProviderWireApi::parse(value).map_err(|_| {
        CliError::usage(format!(
            "--wire-api must be anthropic|openai|kimi (aliases: openai_compatible|chat, mirroring \
             ProviderWireApi::parse) (got {})",
            value.unwrap_or_default()
        ))
    })
}

/// The add/update inputs `providers_save` acts on, built from either parse
/// variant — one struct instead of thirteen positional parameters the two
/// call sites had to keep aligned by hand.
struct ProviderSaveInput {
    agent: String,
    provider_id: Option<String>,
    name: Option<String>,
    base_url: Option<String>,
    wire_api: Option<String>,
    model: Option<String>,
    model_slots: Vec<(String, String)>,
    context_window: Option<i64>,
    api_key_env: Option<String>,
    api_key_stdin: bool,
    delete_key: bool,
    yes: bool,
}

fn providers_save(input: ProviderSaveInput, output: OutputMode) -> Result<CliOutcome, CliError> {
    let ProviderSaveInput {
        agent,
        provider_id,
        name,
        base_url,
        wire_api,
        model,
        model_slots,
        context_window,
        api_key_env,
        api_key_stdin,
        delete_key,
        yes,
    } = input;
    let agent = agent.as_str();
    let provider_id = provider_id.as_deref();
    let wire_api = wire_api.as_deref();
    let model_slots = model_slots.as_slice();
    // A key deletion is a destructive one-way credential action: mirror the
    // family's remove/require_yes convention so an unattended run cannot
    // drop stored keys (round-18 --yes gap).
    if delete_key {
        require_yes(yes)?;
    }
    // Mirror the lib store's statically reachable validation in English
    // before any secret resolution (--api-key-stdin blocks on stdin): the
    // store's own messages for these two rules are Chinese, the same
    // translation-boundary rule as the marketplace importer. These are
    // argv-decidable input shapes, so they carry the usage class like their
    // parse-time siblings (round-39 review: the mirrors used to exit 1 while
    // the same shape class exited 2 at parse).
    if wire_api == Some("kimi") && agent != "kimi" {
        return Err(CliError::usage(
            "the kimi wire protocol only applies to the kimi agent",
        ));
    }
    // Lane label for the English mirrors below and the store pre-checks.
    let lane = if provider_id.is_none() {
        "add"
    } else {
        "update"
    };
    // Shared scaffolding of the two claude required-slot gates below (add
    // lane, merged-update lane): the valid-slot list is the same constant
    // iteration in both messages.
    let valid_slots = CLAUDE_MODEL_SLOTS
        .iter()
        .map(|(slot, _)| *slot)
        .collect::<Vec<_>>()
        .join(", ");
    if provider_id.is_none() && agent == "claude" {
        // The store does not merely reject an EMPTY slot set: it requires a
        // non-empty model for every slot in the imported `CLAUDE_MODEL_SLOTS`
        // and fails the first missing one with a Chinese message. Checking
        // only `is_empty()` here let `--model-slot sonnet=x` through the
        // English gate and surfaced that Chinese text via `store_error`, so
        // the pre-check validates the full required set and names what is
        // missing. Empty models cannot reach here (`parse_model_slot_pairs`
        // rejects `SLOT=`), but the trim mirrors the store's own filter so a
        // future caller of `providers_save` cannot slip one past. The slot
        // ids come from the store's own pair list (slot id → env variable),
        // so a slot added app-side cannot drift out of this gate. Parse
        // already refuses duplicate slot ids and empty models, so the map
        // form is the same set the pairs spell — `claude_missing_slots` is
        // the exact computation the update lane below runs on the merged
        // map.
        let provided: HashMap<String, String> = model_slots.iter().cloned().collect();
        let missing = claude_missing_slots(Some(&provided));
        if !missing.is_empty() {
            return Err(CliError::usage(claude_slot_gap(
                lane,
                &missing,
                &valid_slots,
            )));
        }
    }
    // The store's other user-reachable validation rules fail with Chinese
    // text that `store_error` would surface, so they are mirrored in English
    // here as well (the lib re-checks authoritatively): refined model slots
    // are claude-only, a user-supplied blank --name would be trimmed into an
    // invalid empty store name, and the base URL must be a full http(s)
    // address. Only the user-supplied value is gated; a merged update keeps
    // the existing record's already-valid values.
    if agent != "claude" && !model_slots.is_empty() {
        return Err(CliError::usage(format!(
            "code providers {lane}: --model-slot is only supported for the claude agent \
             (refined model slots); these agents take --model only"
        )));
    }
    if let Some(name) = name.as_deref()
        && name.trim().is_empty()
    {
        return Err(CliError::usage(format!(
            "code providers {lane}: --name must not be blank"
        )));
    }
    if let Some(url) = base_url.as_deref() {
        let trimmed = url.trim();
        if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err(CliError::usage(format!(
                "code providers {lane}: --base-url must be a full http(s):// address"
            )));
        }
    }
    let manager = open_providers()?;
    // Update must refuse an unknown provider before any secret resolution:
    // `--api-key-stdin` blocks on stdin, and piping a key into a typo'd
    // provider id must not consume it (or echo a prompt) before failing.
    let existing = provider_id.and_then(|id| manager.store().get(agent, id));
    if let (Some(id), None) = (provider_id, existing.as_ref()) {
        return Err(provider_not_found(agent, id));
    }
    let secret = resolve_secret(&api_key_env, api_key_stdin)?;
    // Round-42 review: re-read the record AFTER the secret resolution — the
    // stdin lane can block for an unbounded time, and merging into the
    // boot-time snapshot used to silently revert a concurrent GUI field
    // edit to the same record (the store's reload-under-lock only refreshes
    // id/created_at/credential). The pre-check above already refused an
    // unknown id before prompting. Round-43 review: the re-read must be a
    // FRESH one — the plain `get` reads only the in-memory map loaded at
    // `open_providers`, so nothing between the two `get`s reloaded it and
    // this "second read" saw the same stale snapshot (the merge values
    // still came from boot time, and `upsert_locked` wholesale-replaces
    // this record). `record_after_reload` re-reads the disk state under
    // the section lock; the unbounded stdin block is out of the window,
    // but the window still runs from this read to the store's persist and
    // contains the keychain ops (which can park on a prompt) — a peer edit
    // landing there is still wholesale-replaced, and the store's under-lock
    // bail can still surface its untranslated refusal (the round-44
    // wording: this is a narrowing, not a closure).
    let existing = provider_id.and_then(|id| manager.store().record_after_reload(agent, id));
    if let (Some(id), None) = (provider_id, existing.as_ref()) {
        return Err(provider_not_found(agent, id));
    }
    let name = name.or_else(|| existing.as_ref().map(|record| record.name.clone()));
    let base_url = base_url.or_else(|| existing.as_ref().map(|record| record.base_url.clone()));
    let model = model.or_else(|| existing.as_ref().and_then(|record| record.model.clone()));
    let existing_slots = existing
        .as_ref()
        .and_then(|record| record.model_slots.clone())
        .map(|slots| slots.into_iter().collect::<HashMap<String, String>>());
    let mut slots_map = existing_slots.clone().unwrap_or_default();
    slots_map.extend(model_slots.iter().cloned());
    let model_slots = (!slots_map.is_empty() || existing_slots.is_some()).then_some(slots_map);
    if provider_id.is_some() && agent == "claude" {
        // The update lane's completeness depends on the MERGED set above: a
        // legacy record stored without slots (pre-slots build, or a
        // hand-edited store) updated with no `--model-slot` would otherwise
        // reach the store's own validation and surface its Chinese
        // required-slot message via `store_error` — the same translation
        // boundary the add-lane gate above closes for the CLI-passed pairs.
        // Records written by current builds always carry all five slots, so
        // only a legacy/incomplete record can fail here.
        let missing = claude_missing_slots(model_slots.as_ref());
        if !missing.is_empty() {
            return Err(CliError::failed(claude_slot_gap(
                lane,
                &missing,
                &valid_slots,
            )));
        }
    }
    let context_window =
        context_window.or_else(|| existing.as_ref().and_then(|record| record.context_window));
    let wire_api = parse_wire_api_value(wire_api.or_else(|| {
        existing.as_ref().map(|record| match record.wire_api {
            ProviderWireApi::Anthropic => "anthropic",
            ProviderWireApi::Openai => "openai",
            ProviderWireApi::Kimi => "kimi",
        })
    }))?;
    let api_key_action = if delete_key {
        CredentialEditAction::Delete
    } else if secret.is_some() {
        CredentialEditAction::Replace
    } else {
        CredentialEditAction::KeepExisting
    };
    // Unreachable in both lanes: `add` enforces --name/--base-url at parse
    // time and a merged update inherits the existing record's values — these
    // arms exist so a future caller of `providers_save` cannot silently
    // construct a record without them (the store's own rejection would
    // surface as Chinese text). Lane-honest wording, not the add-lane usage
    // the old copies promised (round-39 review).
    let name = name.ok_or_else(|| {
        CliError::failed("code providers: internal error — no name resolved for the record")
    })?;
    let base_url = base_url.ok_or_else(|| {
        CliError::failed("code providers: internal error — no base URL resolved for the record")
    })?;
    let record = manager
        .save(
            agent,
            provider_id,
            name,
            base_url,
            model,
            model_slots,
            context_window,
            wire_api,
            secret,
            api_key_action,
        )
        .map_err(|error| crate::support::store_error("code", "providers save", agent, error))?;
    let value = serde_json::json!({
        "agent": agent,
        "action": if provider_id.is_some() { "updated" } else { "added" },
        "provider": record,
    });
    let human = format!(
        "{} provider {}: {} ({})",
        if provider_id.is_some() {
            "updated"
        } else {
            "added"
        },
        record.id,
        record.name,
        record.base_url,
    );
    Ok(success(render(output, human, &value)))
}

fn providers_remove(
    agent: &str,
    provider_id: &str,
    yes: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let manager = open_providers()?;
    // Pre-check in English, mirroring the update and switch lanes. The
    // store's own delete treats an unknown id as an idempotent no-op
    // (`Ok(None)` — no Chinese bail exists on this lane), so without the
    // pre-check a typo'd id would exit 0 as a silent nothing-happened;
    // the pre-check turns it into an honest exit-1 `provider_not_found`.
    // Round-43 review: the pre-check reads FRESH (`record_after_reload`
    // re-reads disk under the section lock) — the boot-memory `get` would
    // refuse a provider a peer added since this process started and
    // green-light one a peer deleted in the meantime.
    if manager
        .store()
        .record_after_reload(agent, provider_id)
        .is_none()
    {
        return Err(provider_not_found(agent, provider_id));
    }
    let removed = manager.delete(agent, provider_id).map_err(|error| {
        crate::support::store_error("code", "providers remove", provider_id, error)
    })?;
    // The human line must not claim a removal that did not happen (a peer
    // delete landing before ours leaves nothing to remove; the JSON field
    // already reports `removed: false`).
    let human = if removed.is_some() {
        format!("removed {provider_id} from {agent}")
    } else {
        format!("{provider_id} was already absent from {agent}")
    };
    let value = serde_json::json!({
        "agent": agent,
        "action": "removed",
        "provider_id": provider_id,
        "removed": removed.is_some(),
    });
    Ok(success(render(output, human, &value)))
}

fn providers_switch(
    agent: &str,
    provider_id: &str,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let manager = open_providers()?;
    // Pre-check the id so the common typo path reports in English instead of
    // surfacing the lib's untranslated store message (the update lane does
    // the same before secret resolution); the lib re-checks authoritatively.
    // Round-43 review: the pre-check reads FRESH — the boot-memory `get`
    // false-refuses a peer-added id and green-lights one a peer deleted.
    // Round-44 wording: the fresh pre-check NARROWS the race window (the
    // stdin/typo cases are out), it does not close it — a peer delete
    // landing between this read and the store's under-lock bail (the window
    // contains the keychain wait) still surfaces the store's Chinese
    // "Provider 不存在" verbatim; that residual is disclosed, not fixed
    // here.
    if manager
        .store()
        .record_after_reload(agent, provider_id)
        .is_none()
    {
        return Err(provider_not_found(agent, provider_id));
    }
    // Round-41 review M4: pre-check credential presence the same way —
    // keyless providers are a first-class import product, so `import →
    // switch` is a normal flow, and without this gate the store's
    // untranslated "Provider 未配置 API key，无法切换" reached the terminal
    // verbatim (the sibling save rules are mirrored in English and pinned
    // `is_ascii` by tests). Same read the store's switch gate makes
    // (`api_key` folds a credential-read error into "absent"), so the two
    // cannot disagree; the store re-checks authoritatively under its lock.
    // Round-51 review: a folded keyring-read error must not read as "no
    // stored API key" — `os_keyring_unreachable` re-classifies that miss as
    // the honest `credential_unavailable` (the same doctrine the models
    // family's `resolve_saved_model_key_honest` applies), so a script cannot
    // conclude the key is gone and overwrite it.
    if manager
        .api_key(agent, provider_id)
        .unwrap_or(None)
        .is_none()
    {
        let reference =
            pinvou3_lib::platform::credential_store::CredentialReference::for_acp_provider(
                agent,
                provider_id,
            );
        if SystemCredentialStore::new().os_keyring_unreachable(&reference) {
            return Err(CliError::failed(format!(
                "credential_unavailable: the OS keyring holding the stored API key for \
                 provider '{provider_id}' (agent {agent}) is unreachable from this \
                 process; the stored key cannot be verified here"
            )));
        }
        return Err(CliError::failed(format!(
            "provider_api_key_missing: provider '{provider_id}' for agent {agent} has no \
             stored API key; save one first with `pinvou code providers update {provider_id} \
             --agent {agent} --api-key-env/--api-key-stdin` (round-47 review: the hint used \
             to name `providers add --id`, a flag `add` does not take)"
        )));
    }
    manager.switch(agent, provider_id).map_err(|error| {
        crate::support::store_error("code", "providers switch", provider_id, error)
    })?;
    let value = serde_json::json!({
        "agent": agent,
        "action": "switched",
        "provider_id": provider_id,
    });
    Ok(success(render(
        output,
        format!("switched {agent} to {provider_id}"),
        &value,
    )))
}

fn providers_switch_official(agent: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let manager = open_providers()?;
    manager.switch_official(agent).map_err(|error| {
        crate::support::store_error("code", "providers switch-official", agent, error)
    })?;
    let value = serde_json::json!({
        "agent": agent,
        "action": "switched_official",
    });
    Ok(success(render(
        output,
        format!("restored official login for {agent}"),
        &value,
    )))
}

fn providers_export(
    agent: &str,
    destination: Option<PathBuf>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let manager = open_providers()?;
    let content = manager
        .export(agent)
        .map_err(|error| crate::support::store_error("code", "providers export", agent, error))?;
    const PLAINTEXT_WARNING: &str =
        "warning: the export contains plaintext API keys; store the file in a safe place";
    match destination {
        Some(path) => {
            // An existing destination is refused, not overwritten: the export
            // carries plaintext API keys, and a silent truncate could destroy
            // an unrelated file the user pointed at (an earlier export, a
            // shell redirect) with exit 0 — the same policy as `sessions
            // export` / `plugins export`, which reserve the destination with
            // an exclusive create. `create_new` makes the check and the write
            // one atomic step, so a destination swapped onto the path after
            // a plain exists() probe can no longer be truncated, and it also
            // refuses a pre-planted symlink to a file this caller may not
            // own. `mode(0o600)` applies at create time, and `create_new`
            // guarantees this call is the create — a pre-existing destination
            // is refused below instead of being reused — so no follow-up
            // `set_permissions` is needed (the old tighten-existing-file
            // dance existed only to make the then-permitted overwrite of a
            // world-readable file safe; with the overwrite refused, a fresh
            // 0600 create is the only write that can happen).
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                // Plaintext keys land in a 0600 file (the GUI hands the same
                // content to a save dialog; a default-permission file would
                // be readable by every local user).
                options.mode(0o600);
            }
            // Non-unix: no POSIX mode bits — ACL tightening is a follow-up
            // (docs/pinvou-cli.md scopes the 0600 claim to unix). The
            // exclusive create and the overwrite refusal apply on every
            // platform; only the 0600 mode is unix-gated.
            let mut file = match options.open(&path) {
                Ok(file) => file,
                Err(error) => {
                    // `AlreadyExists` is the unix refusal; Windows `CREATE_NEW`
                    // against an existing DIRECTORY reports ERROR_ACCESS_DENIED
                    // (`PermissionDenied`), so "the path is already there"
                    // decides the refusal, with the raw error only in the
                    // cannot-create branch (same classification as `sessions
                    // export`).
                    let already_there =
                        error.kind() == std::io::ErrorKind::AlreadyExists || path.exists();
                    return Err(CliError::failed(if already_there {
                        format!(
                            "code providers export({agent}): refusing to overwrite {}; choose a \
                             destination that does not exist yet",
                            path.display()
                        )
                    } else {
                        format!(
                            "code providers export({agent}): cannot create {}: {error}",
                            path.display()
                        )
                    }));
                }
            };
            // The body write is kept a separate failure from the create:
            // only a create this call performed may be cleaned up below.
            if let Err(error) = std::io::Write::write_all(&mut file, content.as_bytes()) {
                // The exclusive create DID succeed, so this call owns the
                // destination: a partial file (ENOSPC, quota) must not be
                // left behind posing as an export.
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(CliError::failed(format!(
                    "code providers export({agent}): cannot write {}: {error}",
                    path.display()
                )));
            }
            note!("{PLAINTEXT_WARNING}");
            let value = serde_json::json!({
                "agent": agent,
                "output": path.display().to_string(),
                "bytes": content.len(),
                "containsPlaintextKeys": true,
            });
            Ok(success(render(
                output,
                format!(
                    "exported {} providers to {} (contains plaintext keys)",
                    agent,
                    path.display()
                ),
                &value,
            )))
        }
        None => {
            // Same warning the GUI shows on export; stdout stays pipeable.
            note!("{PLAINTEXT_WARNING}");
            let value = serde_json::json!({
                "agent": agent,
                "content": content,
                "containsPlaintextKeys": true,
            });
            Ok(success(render(output, content, &value)))
        }
    }
}

fn providers_import(agent: &str, path: &Path, output: OutputMode) -> Result<CliOutcome, CliError> {
    let manager = open_providers()?;
    let json = read_text_file_capped(
        path,
        4 * 1024 * 1024,
        &format!("code providers import({agent})"),
    )?;
    // Round-37 review: the store's own parse failure is a Chinese chain
    // ("导入文件不是有效的 Provider JSON"); every other store lane mirrors
    // its validation in English before calling it, so pre-validate the JSON
    // shape here and let the store only see parseable documents. Round-42
    // review: "parseable" for the store means an ARRAY of entry objects
    // (its deserializer is `Vec<ImportEntry>`) — a bare `{}`, `5` or a
    // scalar element used to pass this pre-check and fail the store's
    // Chinese parse chain anyway.
    let document: serde_json::Value = match serde_json::from_str(&json) {
        Ok(document) => document,
        Err(error) => {
            return Err(CliError::failed(format!(
                "code providers import({agent}): the file is not valid provider JSON: {error}"
            )));
        }
    };
    if !document.is_array() {
        return Err(CliError::failed(format!(
            "code providers import({agent}): the file must contain a JSON array of provider \
             entries, got {}",
            json_type_name(&document)
        )));
    }
    // The store deserializes `Vec<ImportEntry>`: a non-object ELEMENT fails
    // its per-entry parse with the same Chinese chain, so the element shape
    // is part of the English pre-check too.
    if document
        .as_array()
        .is_some_and(|entries| entries.iter().any(|entry| !entry.is_object()))
    {
        return Err(CliError::failed(format!(
            "code providers import({agent}): every entry in the provider JSON array must be \
             an object"
        )));
    }
    let result = manager
        .import(agent, &json)
        .map_err(|error| crate::support::store_error("code", "providers import", agent, error))?;

    /// The JSON type name for the import shape refusal (the store's own
    /// deserializer accepts only arrays of entry objects).
    fn json_type_name(value: &serde_json::Value) -> &'static str {
        if value.is_null() {
            "null"
        } else if value.is_boolean() {
            "a boolean"
        } else if value.is_number() {
            "a number"
        } else if value.is_string() {
            "a string"
        } else if value.is_object() {
            "an object"
        } else {
            "an array"
        }
    }
    let value = serde_json::json!({ "agent": agent, "result": result });
    let mut human = format!(
        "imported {}\nid conflicts: {}\nskipped: {}",
        result.imported, result.id_conflicts, result.skipped,
    );
    // Per-entry failures were collected by the store but silently dropped
    // from the human rendering (JSON carried them; the operator saw only
    // `skipped: N` with no reason).
    for entry_error in &result.errors {
        human.push_str("\nerror: ");
        let translated = translate_import_entry_error(entry_error);
        human.push_str(&crate::support::collapse_control_characters(&translated));
    }
    Ok(success(render(output, human, &value)))
}

/// Translates the two per-entry import failure wrappers the app-side import
/// loop builds, so this lane's human output stays English end to end.
///
/// Round-45: `features/codex_acp/providers/mod.rs::import` pushes its
/// per-entry failures as `format!("保存 {entry_name} 失败: {error:#}")` (the
/// record save) and `format!("写入 {entry_name} 密钥失败: {error:#}")` (the
/// keyring write), and the render loop above surfaced them verbatim — CJK in
/// an otherwise-English terminal surface the contract test pins `is_ascii`
/// ("no Chinese store chain may surface through the import lane"). Same
/// boundary rule as `files::translate_ingest_error`: the enumerated store
/// messages get English copy at the CLI boundary, and anything unrecognized
/// passes through unchanged — a failure the CLI cannot name is still worth
/// more to the user than a dropped one. Must be revisited if the app-side
/// wrappers ever gain a third shape.
fn translate_import_entry_error(error: &str) -> String {
    if let Some(rest) = error.strip_prefix("保存 ")
        && let Some((name, cause)) = rest.split_once(" 失败: ")
    {
        return format!("failed to save {name}: {cause}");
    }
    if let Some(rest) = error.strip_prefix("写入 ")
        && let Some((name, cause)) = rest.split_once(" 密钥失败: ")
    {
        return format!("failed to write the {name} key: {cause}");
    }
    error.to_owned()
}

// ── code sessions ───────────────────────────────────────────────────────────

/// The three ACP session model names come from the shared
/// `codex_acp::acp_session_model_name` (the string the GUI session creator
/// writes and `acp_session_backend` parses), paired with the agent identity
/// each stands for — the one table [`acp_session_model`] and
/// [`agent_label`]'s lost-sidecar fallback both derive from, so a model name
/// added app-side cannot be spelled one way in the gate and another way in
/// the label. The agent-id/label columns stay local.
fn acp_session_models() -> [(String, &'static str, &'static str); 3] {
    [
        (AgentBackend::CodexAcp, "codex", "Codex"),
        (AgentBackend::ClaudeAcp, "claude", "Claude Code"),
        (AgentBackend::KimiAcp, "kimi", "Kimi"),
    ]
    .map(|(backend, id, label)| (acp_session_model_name(backend), id, label))
}

/// Used to detect ACP sessions whose sidecar record was lost (same fallback
/// as `acp_session_backend`).
fn acp_session_model(model: &str) -> bool {
    acp_session_models()
        .iter()
        .any(|(name, _, _)| *name == model)
}

fn is_code_chat_session(agents: &SessionAgentStore, id: &str, model: &str) -> bool {
    // An aux session is never a code session: an aux of an ACP main inherits
    // the exact `* (ACP)` model string, so the model sniff below alone would
    // classify it ACP (the GUI's `is_acp_metadata` guards the same way). The
    // aux lifecycle and tool posture are aux-owned, so the id prefix wins
    // over every sidecar/model signal beneath it.
    if is_aux_session_id(id) {
        return false;
    }
    let record = agents.get(id);
    record.backend.is_acp() || record.mode.is_code() || acp_session_model(model)
}

/// The gate shared by `code sessions info` and `code sessions timeline`: both
/// are code-session views, so a plain chat session is refused with the same
/// stable error instead of rendering an empty view. The caller loads the
/// session itself (the loaded type is not nameable from this crate) and feeds
/// in the persisted model name, so the sidecar-lost fallback still applies.
/// Aux ids are refused through the same error: an aux is a conversation of
/// its main session, not a code session (`sessions` refuses it outright and
/// `code sessions list` never lists it, so info/timeline must not read it).
fn require_code_chat_session(
    agents: &SessionAgentStore,
    id: &str,
    model: &str,
) -> Result<(), CliError> {
    if is_code_chat_session(agents, id, model) {
        Ok(())
    } else {
        Err(CliError::failed(format!(
            "code_session_not_found: session {id} is not a code session"
        )))
    }
}

fn agent_label(agents: &SessionAgentStore, id: &str, model: &str) -> (&'static str, &'static str) {
    let record = agents.get(id);
    if record.mode.is_code() {
        return ("pinvou", "Pinvou");
    }
    match record.backend {
        AgentBackend::CodexAcp => ("codex", "Codex"),
        AgentBackend::ClaudeAcp => ("claude", "Claude Code"),
        AgentBackend::KimiAcp => ("kimi", "Kimi"),
        AgentBackend::Deepseek => acp_session_models()
            .iter()
            .find(|(name, _, _)| *name == model)
            .map(|(_, id, label)| (*id, *label))
            .unwrap_or(("pinvou", "Pinvou")),
    }
}

/// Mirrors `AcpPool::workspace_info` for persisted state: native code sessions
/// resolve their two roots through `SessionStore::session_roots`; ACP sessions
/// use the bound project directory or the temporary execution root. `model` is
/// the session's persisted model name: an ACP model name with a lost
/// session-agents sidecar record still counts as a code session (same fallback
/// as `is_code_chat_session`) and degrades to an unavailable temporary
/// workspace exactly like `code_sessions_list` renders it.
fn code_workspace_info(
    store: &SessionStore,
    agents: &SessionAgentStore,
    id: &str,
    model: &str,
) -> Result<(CodexWorkspaceKind, PathBuf, bool), CliError> {
    let record = agents.get(id);
    if record.mode.is_code() {
        let roots = store
            .session_roots(id)
            .map_err(|error| crate::support::store_error("code", "workspace", id, error))?;
        let available = roots.execution.is_dir();
        return Ok((record.workspace_kind, roots.execution, available));
    }
    if !record.backend.is_acp() {
        if acp_session_model(model) {
            // Sidecar record lost: keep the session usable (list/info) with
            // the same degraded workspace shape the list uses.
            return Ok((CodexWorkspaceKind::Temporary, PathBuf::new(), false));
        }
        return Err(CliError::failed(format!(
            "code_session_not_found: session {id} is not a code session"
        )));
    }
    let (kind, path) = match record.workspace_kind {
        CodexWorkspaceKind::Project => (
            CodexWorkspaceKind::Project,
            record.workspace_path.clone().ok_or_else(|| {
                CliError::failed(format!(
                    "code_workspace_missing: project session {id} has no workspace record"
                ))
            })?,
        ),
        CodexWorkspaceKind::Temporary => {
            let roots = store
                .session_roots(id)
                .map_err(|error| crate::support::store_error("code", "workspace", id, error))?;
            (CodexWorkspaceKind::Temporary, roots.execution)
        }
    };
    let available = match kind {
        CodexWorkspaceKind::Project => path.is_dir(),
        CodexWorkspaceKind::Temporary => true,
    };
    Ok((kind, path, available))
}

fn code_sessions_list(output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    let mut rows = store
        .list()
        .map_err(|error| crate::support::store_error("code", "sessions list", "-", error))?;
    rows.retain(|metadata| {
        matches!(store.session_kind(&metadata.id), Ok(SessionKind::Chat))
            && !store.is_hidden(&metadata.id)
            && is_code_chat_session(&agents, &metadata.id, &metadata.model)
    });
    rows.sort_by_key(|metadata| std::cmp::Reverse(metadata.updated_at));
    let mut items = Vec::new();
    for metadata in &rows {
        let info = match code_workspace_info(&store, &agents, &metadata.id, &metadata.model) {
            Ok(info) => info,
            // Sessions whose workspace cannot be resolved are still listed;
            // the workspace fields degrade to unavailable, matching the GUI's
            // per-item error isolation only loosely (the GUI aborts instead).
            Err(_) => (CodexWorkspaceKind::Temporary, PathBuf::new(), false),
        };
        let (agent_id, agent_name) = agent_label(&agents, &metadata.id, &metadata.model);
        let mut value = serde_json::to_value(metadata)
            .map_err(|error| CliError::failed(format!("code sessions list: {error}")))?;
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "pinned".into(),
                serde_json::json!(store.is_pinned(&metadata.id)),
            );
            object.insert(
                "workspace_kind".into(),
                serde_json::json!(match info.0 {
                    CodexWorkspaceKind::Project => "project",
                    CodexWorkspaceKind::Temporary => "temporary",
                }),
            );
            object.insert(
                "workspace_path".into(),
                serde_json::json!(info.1.display().to_string()),
            );
            object.insert("workspace_available".into(), serde_json::json!(info.2));
            object.insert("agent_id".into(), serde_json::json!(agent_id));
            object.insert("agent_name".into(), serde_json::json!(agent_name));
        }
        items.push(value);
    }
    let human = rows
        .iter()
        .zip(items.iter())
        .map(|(metadata, item)| {
            // Round-50 review: the workspace_path cell comes from the bound
            // workspace the store record names (project) or a session id
            // (temporary) — user-controlled store data rendered into the
            // tab-separated human table, so it goes through the row
            // sanitizer like the title cell beside it (the id column is
            // argv-validated and cannot carry a control byte). JSON above
            // keeps the verbatim path.
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                metadata.id,
                item["agent_id"].as_str().unwrap_or("-"),
                item["workspace_kind"].as_str().unwrap_or("-"),
                metadata.updated_at.to_rfc3339(),
                crate::support::collapse_control_characters(&metadata.title),
                item["workspace_path"]
                    .as_str()
                    .map(crate::support::collapse_control_characters)
                    .unwrap_or_else(|| "-".to_owned()),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let value = serde_json::json!({ "sessions": items });
    Ok(success(render(output, human, &value)))
}

fn code_sessions_info(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    // Fetch the session (and its model name) first: the gate below must
    // accept exactly the sessions `code sessions list` accepts, including
    // ACP sessions whose session-agents sidecar record was lost (detected
    // through the persisted model name).
    let metadata = store
        .load(id)
        .map_err(|error| crate::support::store_error("code", "sessions info", id, error))?
        .metadata;
    require_code_chat_session(&agents, id, &metadata.model)?;
    let record = agents.get(id);
    let info = code_workspace_info(&store, &agents, id, &metadata.model)?;
    let (agent_id, agent_name) = agent_label(&agents, id, &metadata.model);
    let value = serde_json::json!({
        "id": id,
        "title": metadata.title,
        "updated_at": metadata.updated_at.to_rfc3339(),
        "pinned": store.is_pinned(id),
        "agent_id": agent_id,
        "agent_name": agent_name,
        "backend": serde_json::to_value(record.backend).unwrap_or(serde_json::json!(null)),
        "acp_session_id": record.acp_session_id,
        "acp_model_id": record.acp_model_id,
        "acp_mode_id": record.acp_mode_id,
        "workspace_kind": match info.0 {
            CodexWorkspaceKind::Project => "project",
            CodexWorkspaceKind::Temporary => "temporary",
        },
        "workspace_path": info.1.display().to_string(),
        "workspace_available": info.2,
    });
    // Round-50 review: `workspace_path` is user-controlled store data (the
    // bound project directory or the session's execution root), so the human
    // block collapses it like every other store-fed cell in this module; the
    // JSON object above stays verbatim by design.
    let human = format!(
        "id: {}\nagent: {}\nworkspace: {}\navailable: {}\nacp_session: {}\nmodel: {}",
        id,
        agent_id,
        crate::support::collapse_control_characters(&info.1.display().to_string()),
        info.2,
        record.acp_session_id.as_deref().unwrap_or("-"),
        record.acp_model_id.as_deref().unwrap_or("-"),
    );
    Ok(success(render(output, human, &value)))
}

/// Per-event ACP timeline from `sessions_root/<id>/acp-timeline.jsonl`, the
/// same append-only file `AcpPool::timeline` reads. Malformed lines are
/// skipped (the GUI logs and skips identically). Like `info`, the command is
/// a code-session view: plain chat sessions are refused with the same stable
/// error instead of reporting an empty journal.
fn code_sessions_timeline(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    // Same gate (and same error) as `code sessions info`, including the
    // model-name fallback for sessions whose sidecar record was lost.
    let metadata = store
        .load(id)
        .map_err(|error| crate::support::store_error("code", "sessions timeline", id, error))?
        .metadata;
    require_code_chat_session(&agents, id, &metadata.model)?;
    let path = paths::sessions_root().join(id).join("acp-timeline.jsonl");
    // Same 32 MiB cap as the sessions timeline reader: a runaway journal
    // must not be slurped whole into memory (the GUI streams this file).
    // The read itself is bounded (`File::take`), so a journal growing between
    // a size check and the read cannot bypass the cap.
    const MAX_TIMELINE_BYTES: u64 = 32 * 1024 * 1024;
    let mut events = Vec::new();
    match std::fs::File::open(&path) {
        Ok(file) => {
            let mut capped = file.take(MAX_TIMELINE_BYTES + 1);
            let mut bytes = Vec::new();
            capped.read_to_end(&mut bytes).map_err(|error| {
                CliError::failed(format!(
                    "code sessions timeline({id}): cannot read {}: {error}",
                    path.display()
                ))
            })?;
            if bytes.len() as u64 > MAX_TIMELINE_BYTES {
                return Err(CliError::failed(format!(
                    "code sessions timeline({id}): journal is at least {} bytes, over the \
                     {MAX_TIMELINE_BYTES}-byte limit",
                    bytes.len()
                )));
            }
            let content = String::from_utf8_lossy(&bytes);
            for line in content.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
                    && value.is_object()
                {
                    events.push(value);
                }
            }
            events.sort_by_key(|event| {
                event
                    .get("seq")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0)
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CliError::failed(format!(
                "code sessions timeline({id}): cannot read {}: {error}",
                path.display()
            )));
        }
    }
    let human = crate::support::join_rows(&events, |event| {
        // AcpEventEnvelope serializes camelCase with `AcpEvent::event_type`
        // renamed to "type" (features/codex_acp/events.rs); the older
        // snake_case spellings are accepted so journals written by
        // intermediate builds still render. Round-51 review: the text
        // cells go through the row sanitizer like every other store-fed
        // render in this module — the journal is a user-home file any
        // tool can write, and the row contract must not depend on which
        // cell happened to be machine-made (JSON keeps verbatim bytes
        // by design).
        format!(
            "{}\t{}\t{}\t{}",
            event
                .get("seq")
                .and_then(|value| value.as_u64())
                .unwrap_or(0),
            crate::support::collapse_control_characters(
                event
                    .get("timestamp")
                    .and_then(|value| value.as_str())
                    .unwrap_or(""),
            ),
            crate::support::collapse_control_characters(
                event
                    .pointer("/event/type")
                    .or_else(|| event.pointer("/event/event_type"))
                    .and_then(|value| value.as_str())
                    .unwrap_or(""),
            ),
            crate::support::collapse_control_characters(
                event
                    .get("turnId")
                    .or_else(|| event.get("turn_id"))
                    .and_then(|value| value.as_str())
                    .unwrap_or("-"),
            ),
        )
    });
    let value = serde_json::json!({ "id": id, "events": events });
    Ok(success(render(output, human, &value)))
}

// ── workspace ───────────────────────────────────────────────────────────────
//
// Read-only ops (list/search/preview/changes/branches) call
// `features::codex_acp::workspace` directly and serialize its types, so the
// CLI JSON matches the GUI's exactly. Two pieces stay local on purpose: the
// diff lane (the app's per-file diff uses Chinese section copy and has no
// whole-workspace composition — its untracked-file reads have been bounded
// at `DIFF_LIMIT+1` since the round-48 fix; the mirror
// is differentially pinned against the app module by a contract test) and
// `workspace checkout` (cross-process locks, the `--yes` gate, and
// commit-identity hardening are CLI-specific value). Path validation stays a
// CLI pre-check so escapes remain usage errors (exit 2). `git_command` below
// owns the shared environment contract for both.

// Direct references to the app's workspace limits (not local copies): the
// CLI's diff/preview paths share the GUI's caps, so a change on either side
// breaks this build instead of silently diverging. (`SEARCH_LIMIT` is
// referenced through the module path where it is compared.)
use pinvou3_lib::features::codex_acp::workspace::{DIFF_LIMIT, PREVIEW_LIMIT};
/// Upper bound on per-file diffs composed into one whole-workspace diff. Each
/// file costs exactly two `git diff` spawns (unstaged + staged); the
/// canonicalization and the `git rev-parse --show-toplevel` root resolution
/// are hoisted out of the loop and paid once per command, not per file. So
/// this bounds the subprocess fan-out at 2N + 1 git spawns.
const WORKSPACE_DIFF_FILE_CAP: usize = 500;

/// `String::truncate` panics on a non-char-boundary index; a multi-byte diff
/// cut near the 1 MiB boundary is the common case, so cut back to the nearest
/// boundary instead.
fn truncate_utf8(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut boundary = limit;
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    text.truncate(boundary);
}

/// Same process-local serialization as `workspace::CHECKOUT_LOCK`: concurrent
/// checkouts must not interleave stash push/checkout/pop sequences.
static CHECKOUT_LOCK: Mutex<()> = Mutex::new(());

/// Cross-process advisory lock (fd-lock, the same OS primitive the app's
/// remote-control owner lock uses) serializing mutations of one code session
/// — `checkpoints rewind` / `undo` and `workspace checkout`. The GUI's
/// guards (`is_turn_active`, `begin_execution_root_rewind`,
/// `busy_peer_on_same_execution_root`) are process-local and therefore
/// invisible to the CLI; this lock closes the CLI×CLI race, while a
/// concurrent GUI turn on the same session remains undetectable here
/// (documented in the command docs and `docs/pinvou-cli.md`).
/// Callers must keep the returned lock alive alongside its write guard.
/// The two `{action}_lock: cannot create/open ...` closures both code
/// mutation locks pass to `support::family_lock` (FnOnce there, so the pair
/// is built per call). One family, one stable message pair — the seam's
/// per-family contract, kept in one place instead of pasted twice.
fn code_mutation_lock_closures(
    action: String,
) -> (
    impl FnOnce(std::path::PathBuf, std::io::Error) -> CliError,
    impl FnOnce(std::path::PathBuf, std::io::Error) -> CliError,
) {
    {
        let action = action + "_lock";
        let action_create = action.clone();
        (
            move |dir, error| {
                CliError::failed(format!(
                    "{action_create}: cannot create {}: {error}",
                    dir.display()
                ))
            },
            move |path, error| {
                CliError::failed(format!("{action}: cannot open {}: {error}", path.display()))
            },
        )
    }
}

fn session_mutation_lock(
    session: &str,
    action: &str,
) -> Result<fd_lock::RwLock<std::fs::File>, CliError> {
    if !crate::support::valid_session_id(session) {
        return Err(CliError::usage("invalid session id"));
    }
    // Same absolute-path contract as `open_store`: the lock file is created
    // before `open_store` runs on some paths, and a relative PINVOU3_HOME
    // would put it in a cwd-relative directory.
    crate::support::sandbox_home()?;
    // Round-37 review: the construction failures ARE the docs' "lock file
    // itself cannot be taken" case (`locks/` replaced by a file, EACCES on
    // the lock path), so they carry the same stable `{action}_lock` code the
    // try_write arm emits — a prose-only shape let a whole failure class
    // dodge the documented contract. Round-49: the directory-create, open
    // and 0600 tightening are the shared `support::family_lock` seam; the
    // two closures keep this family's stable messages byte-identical.
    let (on_create_dir, on_open) = code_mutation_lock_closures(action.to_string());
    crate::support::family_lock(
        &format!("code-session-{session}.lock"),
        on_create_dir,
        on_open,
    )
}

/// Opens the execution-root lock: the GUI's rewind exclusion unit is the
/// execution root (`begin_execution_root_rewind`), because two native code
/// sessions bound to the same project directory share one working tree — the
/// per-session lock above cannot serialize those. This second lock (keyed by
/// a hash of the canonical execution root) closes the preventable CLI×CLI
/// half. The GUI-vs-CLI residual (a GUI turn or rewind in the desktop process
/// takes no CLI lock) remains undetectable and stays documented.
fn execution_root_lock(
    root: &Path,
    action: &str,
) -> Result<fd_lock::RwLock<std::fs::File>, CliError> {
    fn stable(root: &Path) -> String {
        // FNV-1a over the canonical path: deterministic across processes is
        // the only requirement (this is a lock key, not a security digest).
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in root.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }
    // Same absolute-path contract as `open_store`: this lock is acquired
    // before `open_store` runs on some paths.
    crate::support::sandbox_home()?;
    // Same `{action}_lock` rule as the session lock above (round-37 review);
    // same shared seam.
    let (on_create_dir, on_open) = code_mutation_lock_closures(action.to_string());
    crate::support::family_lock(
        &format!("code-root-{}.lock", stable(root)),
        on_create_dir,
        on_open,
    )
}

/// Acquires a mutation lock or fails fast with a stable busy error. The
/// two lanes keep their own place phrases: the session lane names
/// `session {id}` twice, while the execution-root lane's busy message
/// carries the root path (the thing another process actually holds) and
/// its lock message does not (the lock that could not be taken is keyed
/// by that root, but the session is what the script is mutating).
fn lock_for_mutation<'a>(
    lock: &'a mut fd_lock::RwLock<std::fs::File>,
    action: &str,
    busy_place: &str,
    lock_place: &str,
) -> Result<fd_lock::RwLockWriteGuard<'a, std::fs::File>, CliError> {
    lock.try_write().map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            CliError::failed(format!(
                "{action}_busy: another pinvou process is mutating {busy_place}; retry \
                 after it finishes"
            ))
        } else {
            CliError::failed(format!("{action}_lock: cannot lock {lock_place}: {error}"))
        }
    })
}

/// Acquires the execution-root lock or fails fast with a stable busy error.
fn lock_root_for_mutation<'a>(
    lock: &'a mut fd_lock::RwLock<std::fs::File>,
    root: &Path,
    action: &str,
    session: &str,
) -> Result<fd_lock::RwLockWriteGuard<'a, std::fs::File>, CliError> {
    lock_for_mutation(
        lock,
        action,
        &format!(
            "the project directory of session {session} ({})",
            root.display()
        ),
        &format!("the project directory of session {session}"),
    )
}

/// Canonicalized execution root for lock keying; falls back to the unresolved
/// path when the directory vanished (the mutation itself will fail anyway).
fn canonical_execution_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Acquires the session mutation lock or fails fast with a stable busy error
/// (a CLI that silently queued behind another process would race the user's
/// intent just the same).
fn lock_session_for_mutation<'a>(
    lock: &'a mut fd_lock::RwLock<std::fs::File>,
    session: &str,
    action: &str,
) -> Result<fd_lock::RwLockWriteGuard<'a, std::fs::File>, CliError> {
    lock_for_mutation(
        lock,
        action,
        &format!("session {session}"),
        &format!("session {session}"),
    )
}

fn canonical_workspace(root: &Path) -> Result<PathBuf, CliError> {
    let canonical = std::fs::canonicalize(root).map_err(|error| {
        CliError::failed(format!(
            "code workspace: workspace unavailable {}: {error}",
            root.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(CliError::failed(format!(
            "code workspace: workspace unavailable {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn normalize_relative_path(raw: &str) -> Result<String, CliError> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(CliError::usage("workspace path must be relative"));
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CliError::usage("workspace path cannot escape the root"));
            }
        }
    }
    Ok(parts.join("/"))
}

fn workspace_list(
    root: &Path,
    relative_path: Option<&str>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let root = canonical_workspace(root)?;
    // CLI pre-check so an escape attempt stays a usage error (exit 2); the
    // app module re-validates and resolves the directory itself.
    let relative = normalize_relative_path(relative_path.unwrap_or_default())?;
    let listing = workspace::list_workspace(&root, Some(&relative))
        .map_err(|error| CliError::failed(format!("code workspace list: {error:#}")))?;
    let value = serde_json::to_value(&listing)
        .map_err(|error| CliError::failed(format!("code workspace list: {error}")))?;
    let human = crate::support::join_rows(&listing.entries, |entry| {
        // Collapsed like every other agent-writable cell in this family
        // (the preview and session-title lanes already do): the
        // workspace is agent-writable by this module's own admission, so
        // a name carrying a newline or an ESC/CSI sequence is hostile
        // input rather than mirror data. JSON keeps the verbatim name.
        format!(
            "{}\t{}\t{}\t{}",
            entry.kind,
            crate::support::collapse_control_characters(&entry.name),
            entry.size,
            entry.modified
        )
    });
    Ok(success(render(output, human, &value)))
}

fn workspace_search(root: &Path, query: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    // The callee normalizes (trim/lowercase/empty -> no results), which
    // renders as the same empty envelope below; the raw query is passed
    // through so the app owns the normalization rule.
    let root = canonical_workspace(root)?;
    let results = workspace::search_workspace(&root, query)
        .map_err(|error| CliError::failed(format!("code workspace search: {error:#}")))?;
    // The app walk stops silently at SEARCH_LIMIT, so from the outside the
    // cap being reached is all we can observe; `truncated` is therefore the
    // honest "at least SEARCH_LIMIT matches exist" signal (a CLI-specific
    // envelope computed on top of the app result, mirroring `workspace list`).
    let truncated = results.len() >= workspace::SEARCH_LIMIT;
    let value = serde_json::json!({ "results": results, "truncated": truncated });
    // Same hostile-cell collapse as `workspace list`: an agent-writable
    // relative path is terminal input, and JSON keeps the verbatim bytes.
    let human = crate::support::join_rows(&results, |entry| {
        crate::support::collapse_control_characters(&entry.relative_path)
    });
    Ok(success(render(output, human, &value)))
}

fn file_kind(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Derived from the app's canonical MIME table so an app-side addition
    // moves the CLI's classification with it (was a hand-copied extension
    // list; see platform::filesystem::IMAGE_MIME_TABLE).
    if pinvou3_lib::platform::IMAGE_MIME_TABLE
        .iter()
        .any(|(image_ext, _)| *image_ext == extension)
    {
        return "image";
    }
    if matches!(
        extension.as_str(),
        "md" | "markdown"
            | "txt"
            | "log"
            | "csv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "html"
            | "htm"
            | "rs"
            | "py"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "go"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "bat"
            | "cmd"
            | "ps1"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "vue"
            | "svelte"
            | "sql"
            | "ini"
            | "conf"
            | "cfg"
            | "env"
            | "properties"
            | "diff"
            | "patch"
            | "lock"
            | "proto"
            | "graphql"
            | "gql"
            | "prisma"
            | "java"
            | "kt"
            | "swift"
            | "rb"
            | "php"
            | "cs"
            | "lua"
            | "scala"
            | "gradle"
            | "tf"
            | "tex"
            | "rst"
            | "pl"
            | "pm"
            | "r"
            | "m"
            | "mm"
    ) {
        return "text";
    }
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        file_name.as_str(),
        "dockerfile"
            | "makefile"
            | "gnumakefile"
            | "jenkinsfile"
            | "vagrantfile"
            | "gemfile"
            | "rakefile"
            | "brewfile"
            | "cmakelists.txt"
            | "license"
            | "licence"
            | "copying"
            | "notice"
            | "authors"
            | "contributors"
            | "changelog"
            | "readme"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".editorconfig"
            | ".npmrc"
            | ".yarnrc"
            | ".env"
            | ".envrc"
    ) {
        return "text";
    }
    if looks_like_text(path) {
        return "text";
    }
    "binary"
}

fn looks_like_text(path: &Path) -> bool {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut buffer = [0u8; 8192];
    let read = file.read(&mut buffer).unwrap_or(0);
    let sample = &buffer[..read];
    if sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        Err(error) => error.valid_up_to() > 0 && sample.len() - error.valid_up_to() <= 4,
    }
}

fn workspace_preview(
    root: &Path,
    relative_path: &str,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let root = canonical_workspace(root)?;
    let relative = normalize_relative_path(relative_path)?;
    if relative.is_empty() {
        return Err(CliError::usage("workspace preview requires a file path"));
    }
    let preview = workspace::preview_workspace_file(&root, &relative)
        .map_err(|error| CliError::failed(format!("code workspace preview: {error:#}")))?;
    let value = serde_json::to_value(&preview)
        .map_err(|error| CliError::failed(format!("code workspace preview: {error}")))?;
    let human = match (&preview.text, &preview.data_url) {
        // The workspace is agent-writable: the text arm gets the same block
        // sanitizer `sessions`/`artifacts` apply at the terminal boundary
        // (JSON keeps the verbatim bytes). The data-url arm is base64 by
        // construction and needs no sanitizing.
        (Some(text), _) => crate::support::collapse_block_control_characters(text),
        (None, Some(url)) => url.clone(),
        _ => format!(
            "{} ({}, {} bytes)",
            preview.relative_path, preview.kind, preview.size
        ),
    };
    Ok(success(render(output, human, &value)))
}

/// `git commit` arguments for the user-visible `workspace checkout --mode
/// commit`. The commit lane strips the ambient `GIT_AUTHOR_*`/`GIT_COMMITTER_*`
/// variables (see [`git_commit_output`]) so the identity cannot be decided by
/// whatever the invoking shell happened to export; the identity the user's own
/// git would use is read back by [`ambient_git_identity`] and passed explicitly
/// with `-c`. With none configured anywhere, `user.useConfigOnly=true` makes the
/// commit fail honestly instead of recording a fabricated `user@hostname`.
///
/// `commit.gpgsign=false` is a disclosed deviation from the user's git
/// config: this lane runs git with stdin at `/dev/null`, and the git lanes
/// deliberately run without a deadline, so a `gpg.ssh`/GPG pinentry prompt
/// would hang the command until interrupted. The GUI's commit lane applies
/// the same suppression through its mirrored `checkout_commit_args` builder
/// (argument-for-argument twin, kept drift-safe by tests — not a shared
/// body), so neither surface honors signing. The price
/// is honest and documented in `docs/pinvou-cli.md`: commits made through
/// either lane are unsigned even for a `commit.gpgsign=true` user, so a
/// signature-based audit must not treat them as verified.
fn commit_command_args(root: &Path, message: &str) -> Vec<String> {
    let mut args = vec!["-c".to_owned(), "commit.gpgsign=false".to_owned()];
    match ambient_git_identity(root) {
        Some((name, email)) => {
            args.push("-c".to_owned());
            args.push(format!("user.name={name}"));
            args.push("-c".to_owned());
            args.push(format!("user.email={email}"));
        }
        None => {
            args.push("-c".to_owned());
            args.push("user.useConfigOnly=true".to_owned());
        }
    }
    args.push("commit".to_owned());
    args.push("-m".to_owned());
    args.push(message.to_owned());
    args
}

/// The ambient `user.name`/`user.email` the GUI's workspace lane would commit
/// with (repo-local first, then global/system). A read-only `git config`
/// probe: it runs no hooks, so it needs no isolation beyond the redirection
/// strip every lane shares.
fn ambient_git_identity(root: &Path) -> Option<(String, String)> {
    // Uses the same redirection strip as the commit it feeds (`git_command`
    // owns it), so both see the same effective repository and the same
    // configuration files: an ambient GIT_DIR/GIT_WORK_TREE/GIT_CONFIG_*
    // would otherwise read a different repo's (or no) identity and fail an
    // otherwise-valid commit with user.useConfigOnly. The user's global
    // config is deliberately visible here — reading the identity they
    // actually commit with is the point. The house contract for git children
    // in this module holds here too: stdin is /dev/null so nothing here can
    // turn interactive, and the capture is supervised and bounded like every
    // other one — a hostile config cannot buffer unbounded, and an interrupt
    // that targets the CLI takes the probe down with it.
    let capture = run_git_at(
        root,
        &["config", "--null", "--get-regexp", r"^user\.(name|email)$"],
    )
    .ok()?;
    if !capture.success {
        return None;
    }
    let text = capture.stdout;
    let mut name = None;
    let mut email = None;
    for record in text.split('\0') {
        let Some((key, value)) = record.split_once('\n') else {
            continue;
        };
        match key.trim() {
            "user.name" => name = Some(value.trim().to_owned()),
            "user.email" => email = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    Some((name?, email?))
}

// The ambient `GIT_*` redirection list is imported, not mirrored: the
// module-level `use` pulls `features::codex_acp::GIT_OVERRIDE_KEYS` (the
// facade re-export of `platform::process::GIT_OVERRIDE_KEYS`, the exact list
// the GUI workspace lane's `strip_git_override_env` removes). A former local
// copy of the list in this file had already drifted three keys behind the
// app's (`GIT_NOGLOB_PATHSPECS`, `GIT_ICASE_PATHSPECS`,
// `GIT_EXTERNAL_DIFF`); importing it makes an app-side key addition break
// this build instead of silently diverging — the same discipline as
// `CLAUDE_MODEL_SLOTS` and `workspace::{SEARCH_LIMIT, PREVIEW_LIMIT, DIFF_LIMIT}`.

/// Removes the ambient `GIT_*` variables that *redirect* git at another
/// repository or at another set of configuration files — the CLI-side call
/// of the app's `strip_git_override_env`, down to the same key list.
///
/// Removing `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM`/`GIT_CONFIG_NOSYSTEM` is
/// what makes the *user's own* `~/.gitconfig` and `/etc/gitconfig` apply, and
/// removing `GIT_CONFIG_COUNT` disables the whole `GIT_CONFIG_KEY_n`/
/// `GIT_CONFIG_VALUE_n` group, so the numbered pairs need no enumeration (key
/// and value 0 are still removed to guard against injections that bypass
/// `COUNT`).
///
/// Beyond the config group, the imported list also drops the pathspec-magic
/// trio — `GIT_LITERAL_PATHSPECS` (an ambient `1` makes the `--` pathspecs
/// match literally, so a path containing git's `:(...)` prefix would
/// silently select nothing), `GIT_NOGLOB_PATHSPECS` (a `1` makes the default
/// no-glob), and `GIT_ICASE_PATHSPECS` (only broadens matching, the safe
/// direction, but goes with its siblings so matching rules come from the
/// command line rather than whatever the host exported) — plus
/// `GIT_EXTERNAL_DIFF`, which replaces the diff driver with an arbitrary
/// command.
///
/// A fixed list — deliberately not a `GIT_` prefix scan over `env::vars_os()`:
/// iterating `environ` while another thread runs `setenv`/`remove_var` can
/// silently miss entries (glibc environ mutation is not thread-safe), which is
/// exactly how the app lost test isolation before it moved to a fixed list.
fn strip_git_redirection_env(command: &mut std::process::Command) {
    for key in GIT_OVERRIDE_KEYS {
        command.env_remove(key);
    }
}

// Identity/date variables are the facade re-export of
// `platform::process::GIT_IDENTITY_KEYS` (imported above): they outrank
// `-c user.name=` / `-c user.email=` on the command line, so only the commit
// lane removes them — see [`git_commit_output`]. Consuming the facade list
// (instead of the hand copy this file carried) closes the drift window the
// same way `GIT_OVERRIDE_KEYS` does.

/// Every git call of the workspace read and mutate lanes (`rev-parse`,
/// `status`, `diff`, `branch`, `checkout`, `stash`, `add`).
///
/// These commands operate on the user's *real* working tree, so they must
/// behave exactly like the git the user would run there — which is why this
/// uses the same imported `GIT_OVERRIDE_KEYS` list the GUI workspace lane
/// removes (`codex_acp::workspace::git_output` →
/// `platform::process::strip_git_override_env`) rather than the checkpoint
/// lane's shadow-repository hardening. Only the ambient redirection variables
/// are removed; `~/.gitconfig` and `/etc/gitconfig` are left to apply.
///
/// Pinning the global config away here (an earlier attempt at "stronger than
/// the GUI" isolation) is not a safe strengthening of a working-tree lane, it
/// is a different repository state: `core.excludesFile` stops being honoured,
/// so globally ignored files show up as `??` and enter the stash/commit path
/// (`--mode commit` would then `git add -A` them into a commit), and
/// `filter.<driver>.clean`/`.smudge` drivers named by `.gitattributes` (what
/// `git lfs install` writes) stop resolving, so `diff` reports unmodified
/// files as changed and `checkout` writes the unsmudged clean-side content
/// back into the user's tree.
///
/// Hooks, aliases, and credential helpers are consequently the user's own.
/// That is the intended contract for a lane that mutates their checkout;
/// commands are always spelled out in full (never through an alias) and
/// stdin is `/dev/null` so nothing here can turn interactive.
fn git_command(root: &Path, arguments: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .current_dir(root)
        .args(arguments)
        .stdin(std::process::Stdio::null());
    strip_git_redirection_env(&mut command);
    command
}

fn git_output(root: &Path, arguments: &[&str]) -> Result<String, CliError> {
    run_git_output(git_command(root, arguments), arguments)
}

/// [`git_command`] + [`run_git_captured`] in one step: every capture lane
/// used to pass the same argv twice (once to build the command, once for the
/// failure messages).
fn run_git_at(root: &Path, arguments: &[&str]) -> Result<GitCapture, CliError> {
    run_git_captured(git_command(root, arguments), arguments)
}

/// The capped variant of [`run_git_at`] for lanes that keep the raw capture
/// parts (the diff reader and the tracked-ness oracle).
fn run_git_at_capped(
    root: &Path,
    arguments: &[&str],
    cap: u64,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>, u64), CliError> {
    run_git_captured_capped(git_command(root, arguments), arguments, cap)
}

/// `workspace checkout --mode commit`'s own `git commit`: identical to
/// [`git_command`] except that the ambient identity variables are dropped, so
/// the `-c user.name=` / `-c user.email=` pair [`commit_command_args`] derives
/// from the user's configuration actually decides the commit instead of being
/// overridden by whatever the invoking shell exported.
fn git_commit_output(root: &Path, arguments: &[&str]) -> Result<String, CliError> {
    let mut command = git_command(root, arguments);
    for key in GIT_IDENTITY_KEYS {
        command.env_remove(key);
    }
    run_git_output(command, arguments)
}

fn run_git_output(command: std::process::Command, arguments: &[&str]) -> Result<String, CliError> {
    let capture = run_git_captured(command, arguments)?;
    if !capture.success {
        // The capture is byte-capped at 16 MiB; an error message must not
        // echo all of it. Keep the tail (where git puts its own diagnostic)
        // with a stated truncation marker.
        const GIT_ERROR_TAIL_CHARS: usize = 4096;
        let trimmed = capture.stderr.trim();
        let stderr: std::borrow::Cow<'_, str> = if trimmed.chars().count() <= GIT_ERROR_TAIL_CHARS {
            std::borrow::Cow::Borrowed(trimmed)
        } else {
            let skipped = trimmed.chars().count() - GIT_ERROR_TAIL_CHARS;
            let tail = trimmed
                .char_indices()
                .rev()
                .take(GIT_ERROR_TAIL_CHARS)
                .last()
                .map(|(index, _)| &trimmed[index..])
                .unwrap_or_default();
            std::borrow::Cow::Owned(format!("…[{skipped} chars truncated] {tail}"))
        };
        return Err(CliError::failed(format!(
            "code workspace: git {} failed: {}",
            arguments.join(" "),
            pinvou3_lib::platform::credential_store::redact_secret(&stderr),
        )));
    }
    Ok(capture.stdout)
}

/// Upper bound for the small-output git lanes (identity probe, rev-parse,
/// branch and stash lists, status): far above any real repository's payload,
/// while the drain-past-cap discipline in
/// [`drain_capped_to_eof`](crate::support::drain_capped_to_eof) keeps a
/// pathological repo from buffering unbounded into memory.
const GIT_CAPTURE_CAP: u64 = 16 * 1024 * 1024;

/// Read cap shared by the diff lanes (the tracked `git diff` readers and
/// the untracked file reader): `DIFF_LIMIT` + 1 KiB, so a caller
/// truncating at `DIFF_LIMIT` keeps its marker exact — the reads
/// themselves stay bounded (a multi-gigabyte payload must not buffer
/// whole just to be cut right after). One constant so the two lanes
/// cannot drift apart on where the cut fires.
const DIFF_READ_CAP: u64 = DIFF_LIMIT as u64 + 1024;

/// One supervised, bounded git capture: the exit status plus both streams
/// (lossy-decoded, matching `Command::output`'s `from_utf8_lossy` contract)
/// and whether the stdout cut fired.
struct GitCapture {
    success: bool,
    stdout: String,
    stderr: String,
    truncated: bool,
}

/// Supervised bounded capture for the non-diff git lanes — the same
/// process-group supervision every vendor child in this CLI runs under:
/// `set_process_group` + `spawn_supervised` (which closes the spawn→register
/// window) with a `GroupGuard` pairing the forget on every exit — including
/// unwind — so an interrupt
/// that targets the CLI alone (CI timeout, process manager, `kill $pid`)
/// takes in-flight git — and any user hook it is running on the real working
/// tree — down with it instead of orphaning it. A wait error kills too: the
/// child's fate is unknown and the group must not leave the registry live
/// (the same convention as `run_cli_bounded`/`wait_or_kill` in connectors).
/// Unlike the diff lane there is no deadline: these commands are expected to
/// finish, and the user's own hooks may legitimately be slow. Output past
/// the cap is drained and discarded, so a writer that outproduces the cap
/// still finishes instead of blocking on a full pipe.
fn run_git_captured(
    command: std::process::Command,
    arguments: &[&str],
) -> Result<GitCapture, CliError> {
    let (status, stdout_bytes, stderr_bytes, stdout_total) =
        run_git_captured_capped(command, arguments, GIT_CAPTURE_CAP)?;
    let truncated = stdout_total > GIT_CAPTURE_CAP;
    Ok(GitCapture {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        truncated,
    })
}

/// Shared capture core for both git lanes: spawn supervised, drain both
/// pipes under `cap` (stderr on a thread so the two pipes cannot deadlock),
/// wait with the fate-unknown group kill, and release the registration.
/// Returns the raw parts so the callers keep their distinct conventions
/// (`run_git_at_capped` reports failure as `success: false`;
/// `git_output_capped` turns it into a redacted error).
fn run_git_captured_capped(
    mut command: std::process::Command,
    arguments: &[&str],
    cap: u64,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>, u64), CliError> {
    crate::support::set_process_group(&mut command);
    let mut child = crate::support::supervise::spawn_supervised(
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .map_err(|error| {
        CliError::failed(format!(
            "code workspace: git {}: {error}",
            arguments.join(" ")
        ))
    })?;
    // Drop pairs the forget on every exit (the kill arm kills BEFORE the
    // drop's forget), so the registration cannot outlive the call even on a
    // panic between the pipes.
    let _group = crate::support::supervise::GroupGuard::arm(child.id());
    let stdout_pipe = child.stdout.take().expect("git stdout is piped");
    let stderr_pipe = child.stderr.take().expect("git stderr is piped");
    let stderr_thread =
        std::thread::spawn(move || crate::support::drain_capped_to_eof(Some(stderr_pipe), cap));
    let (stdout_bytes, stdout_total) = crate::support::drain_capped_to_eof(Some(stdout_pipe), cap);
    let (stderr_bytes, _) = stderr_thread.join().unwrap_or_default();
    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => {
            // Fate unknown: down with the group, like every wait-error path
            // (the child was never reaped by us, so the kill is safe).
            crate::support::kill_process_tree(&mut child);
            return Err(CliError::failed(format!(
                "code workspace: git {}: {error}",
                arguments.join(" ")
            )));
        }
    };
    Ok((status, stdout_bytes, stderr_bytes, stdout_total))
}

/// Bounded capture for the tracked-diff lane: `Command::output()` would
/// buffer a modified multi-gigabyte file whole just so the caller can
/// truncate it right after. Both streams keep the first `cap + 1` bytes and
/// then keep draining to EOF — stderr too, because a hostile repo hook could
/// write arbitrarily much while the stdout side drains — and the second
/// reader runs on a thread so the two pipes cannot deadlock. Draining past
/// the cap is load-bearing: a reader that stopped at the cap would leave git
/// blocked on a full pipe forever whenever the payload exceeds the cap by
/// more than one pipe buffer, parking the `join()`/`wait()` below (this lane
/// has no deadline). The boolean reports that the cut actually happened, so
/// the caller's truncation marker stays exact even when the lossy decode
/// lands just under the caller's own length check.
fn git_output_capped(
    root: &Path,
    arguments: &[&str],
    cap: u64,
) -> Result<(String, bool), CliError> {
    // Supervised like every other vendor child (see `run_git_captured_capped`):
    // the spawn→register window is closed, so an interrupt aimed at the CLI
    // takes the diff — and any filter process or hook git is running on the
    // user's real working tree — down with it.
    let (status, stdout_bytes, stderr_bytes, stdout_total) =
        run_git_at_capped(root, arguments, cap)?;
    if !status.success() {
        return Err(CliError::failed(format!(
            "code workspace: git {} failed: {}",
            arguments.join(" "),
            pinvou3_lib::platform::credential_store::redact_secret(
                String::from_utf8_lossy(&stderr_bytes).trim(),
            )
        )));
    }
    let truncated = stdout_total > cap;
    let mut stdout_bytes = stdout_bytes;
    if truncated {
        stdout_bytes.truncate(cap as usize);
    }
    Ok((
        String::from_utf8_lossy(&stdout_bytes).into_owned(),
        truncated,
    ))
}

// The former local `read_capped_to_eof` was hoisted (round-50 review) into
// `crate::support::drain_capped_to_eof` — the shared keep-cap-but-drain-to-EOF
// helper voice.rs's ASR lanes also call — byte-for-byte.

fn git_root(root: &Path) -> Option<PathBuf> {
    // Supervised like every git lane (see `run_git_captured`): the probe is
    // normally instant, but an interrupt aimed at the CLI must not leave it
    // orphaned, and a pathological `rev-parse` cannot buffer unbounded.
    let capture = run_git_at(root, &["rev-parse", "--show-toplevel"]).ok()?;
    if !capture.success {
        return None;
    }
    std::fs::canonicalize(capture.stdout.trim()).ok()
}

/// Whether `git status` reports anything in the working tree: the checkout
/// gate only needs "is there a record to carry/stash/commit", so the parse
/// this probe used to perform (an XY/label/path breakdown whose sole
/// consumer was `.is_empty()`) is gone. A clean tree prints an empty
/// porcelain stream and every porcelain record is at least four bytes
/// ("XY " + a path), so `!stdout.is_empty()` and the old record-list
/// emptiness agree exactly. If a future lane ever consumes the records
/// again, carry over the round-37 Windows note from that parse: a literal
/// backslash is a legal Unix filename, so the `\` → `/` separator rewrite
/// is a Windows `status` quirk only and mangled paths elsewhere.
fn git_status_dirty(root: &Path) -> Result<bool, CliError> {
    let arguments = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--",
        ".",
    ];
    let capture = run_git_at(root, &arguments)?;
    if !capture.success {
        return Err(CliError::failed(format!(
            "code workspace: git status failed: {}",
            pinvou3_lib::platform::credential_store::redact_secret(capture.stderr.trim())
        )));
    }
    if capture.truncated {
        // A cut mid-record would parse as garbage (the `-z` stream is
        // NUL-terminated, so only a whole-record boundary is safe), and a
        // silently shortened listing would misstate which paths are dirty.
        // The cap is 16 MiB of porcelain — millions of paths — so hitting it
        // means a pathological tree, and the honest error names it.
        return Err(CliError::failed(format!(
            "code workspace: git status output exceeded the {GIT_CAPTURE_CAP}-byte capture cap"
        )));
    }
    Ok(!capture.stdout.is_empty())
}

fn workspace_changes(
    session_id: &str,
    root: &Path,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let root = canonical_workspace(root)?;
    // The app module owns git status parsing, baseline loading, and origin
    // classification (with the GUI's sha256 fingerprint comparison); the CLI
    // serializes the same `WorkspaceChanges` type the GUI command returns.
    let changes = workspace::workspace_changes(session_id, &root)
        .map_err(|error| CliError::failed(format!("code workspace changes: {error:#}")))?;
    let value = serde_json::to_value(&changes)
        .map_err(|error| CliError::failed(format!("code workspace changes: {error}")))?;
    // Round-48 review: `relative_path` is agent-controlled (git
    // `--porcelain=v1 -z` bytes or a filesystem walk) and is the one
    // human-table cell in this family still rendered raw — a filename
    // carrying a tab/newline/ESC would forge table columns or inject a
    // terminal escape. The siblings (workspace list's `entry.name`, search's
    // `relative_path`, checkpoints' `label`) all collapse for exactly this
    // threat; JSON stays verbatim by design.
    let human = crate::support::join_rows(&changes.changes, |change| {
        format!(
            "{}\t{}\t{}\t{}",
            crate::support::collapse_control_characters(&change.status),
            if change.staged { "staged" } else { "-" },
            crate::support::collapse_control_characters(&change.origin),
            crate::support::collapse_control_characters(&change.relative_path),
        )
    });
    Ok(success(render(output, human, &value)))
}

fn workspace_branches(root: &Path, output: OutputMode) -> Result<CliOutcome, CliError> {
    let root = canonical_workspace(root)?;
    let value = workspace_branches_value(&root)?;
    let human = format!(
        "git: {}\ncurrent: {}\nbranches: {}\ndirty: {}",
        value["git"],
        value["current"].as_str().unwrap_or("-"),
        value["branches"]
            .as_array()
            .map(|branches| branches
                .iter()
                .filter_map(|value| value.as_str())
                .collect::<Vec<_>>()
                .join(", "))
            .unwrap_or_default(),
        value["dirtyCount"].as_u64().unwrap_or(0),
    );
    Ok(success(render(output, human, &value)))
}

/// `features::codex_acp::workspace::workspace_branches` serialized for the
/// JSON envelope; shared by `workspace branches` and the checkout result.
fn workspace_branches_value(root: &Path) -> Result<serde_json::Value, CliError> {
    let branches = workspace::workspace_branches(root)
        .map_err(|error| CliError::failed(format!("code workspace branches: {error:#}")))?;
    serde_json::to_value(&branches)
        .map_err(|error| CliError::failed(format!("code workspace branches: {error}")))
}

fn stash_head(root: &Path) -> Result<Option<String>, CliError> {
    Ok(
        git_output(root, &["rev-parse", "-q", "--verify", "refs/stash"])
            .ok()
            .map(|head| head.trim().to_string()),
    )
}

/// `code workspace checkout <session> <branch> --mode carry|stash|commit --yes`:
/// the headless mirror of the GUI's branch switcher. Destructive in all three
/// modes — it moves the user's working tree — so `execute` runs `require_yes`
/// before it is ever reached, mirroring the GUI's confirmation dialog.
///
/// The gate is deliberately flat rather than dirty-tree-conditional. The GUI
/// can afford a conditional prompt because it already renders `dirty_count`
/// next to the branch list and the user is looking at it; a CLI caller sees
/// nothing before the tree moves, and the clean-tree path still rewrites every
/// file that differs between the two branches. Making the gate depend on
/// dirtiness would also make the same command line succeed or fail depending on
/// state a script cannot see, which is worse for automation than one constant
/// rule. The dirty count remains observable beforehand via
/// `code workspace branches` and afterwards in this command's own result.
///
/// Guard the CLI cannot reproduce: the GUI additionally refuses to switch while
/// a code session is running in that workspace (`code_sessions_in_workspace`
/// lives in the desktop process's `AcpPool` and is unreachable headlessly). The
/// cross-process locks below close the CLI×CLI race only — the same disclosure
/// the module header makes for `checkpoints rewind`/`undo`.
fn workspace_checkout(
    session: &str,
    root: &Path,
    branch: &str,
    mode: workspace::BranchSwitchMode,
    commit_message: Option<&str>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let _checkout_guard = CHECKOUT_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let root = canonical_workspace(root)?;
    // Cross-process root lock (same key as rewind/undo): two CLI processes
    // checking out different sessions bound to one project directory must not
    // interleave stash/checkout/pop on one working tree.
    let canonical_root = canonical_execution_root(&root);
    let mut root_lock = execution_root_lock(&canonical_root, "checkout")?;
    let _root_guard = lock_root_for_mutation(&mut root_lock, &canonical_root, "checkout", session)?;
    let is_git = git_root(&root).is_some_and(|git_root| git_root == root);
    if !is_git {
        return Err(CliError::failed(
            "code workspace checkout: the workspace is not a git repository",
        ));
    }
    let branch = branch.trim();
    // Same guards as `workspace::checkout_workspace_branch`: never let a name
    // starting with '-' be parsed as a git option, and only allow existing
    // local branches (a file path would be restored as a pathspec, dropping
    // uncommitted changes).
    if branch.is_empty() || branch.starts_with('-') {
        return Err(CliError::failed(format!(
            "code workspace checkout: invalid branch name {branch}"
        )));
    }
    let known = git_output(&root, &["branch", "--format=%(refname:short)"])?;
    if !known.lines().map(str::trim).any(|name| name == branch) {
        return Err(CliError::failed(format!(
            "code workspace checkout: branch not found {branch}"
        )));
    }
    if !git_status_dirty(&root)? {
        git_output(&root, &["checkout", branch])?;
        return finish_checkout(&root, branch, output);
    }
    match mode {
        workspace::BranchSwitchMode::Carry => {
            git_output(&root, &["checkout", branch])?;
        }
        workspace::BranchSwitchMode::Stash => {
            // Stash (with untracked files) → checkout → pop. Pop only when the
            // push actually created an entry; on checkout failure restore the
            // stash first, and report honestly when the restore also fails.
            let prior_stash = stash_head(&root)?;
            git_output(
                &root,
                &[
                    "stash",
                    "push",
                    "--include-untracked",
                    "-m",
                    "pinvou: branch switch",
                ],
            )?;
            let stash_created = stash_head(&root)? != prior_stash;
            if let Err(error) = git_output(&root, &["checkout", branch]) {
                if stash_created && let Err(pop_error) = git_output(&root, &["stash", "pop"]) {
                    return Err(CliError::failed(format!(
                        "code workspace checkout: switching to {branch} failed and restoring the \
                             stashed changes failed too; your changes are safe in the stash (git \
                             stash list). checkout error: {error}; pop error: {pop_error}"
                    )));
                }
                return Err(error);
            }
            if stash_created && let Err(error) = git_output(&root, &["stash", "pop"]) {
                return Err(CliError::failed(format!(
                    "code workspace checkout: switched to {branch}, but restoring the stashed \
                         changes failed; the conflicting content was applied and the stash entry \
                         was kept. Inspect it with `git stash show -u stash@{{0}}` before dropping: \
                         {error}"
                )));
            }
        }
        workspace::BranchSwitchMode::Commit => {
            // `code::parse` — the sole constructor of this command — already
            // refuses `--mode commit` without a non-empty `--message`, so the
            // trimmed message here cannot be empty; only the trim remains.
            let message = commit_message.map(str::trim).unwrap_or_default();
            git_output(&root, &["add", "-A"])?;
            let commit_args = commit_command_args(&root, message);
            let commit_refs: Vec<&str> = commit_args.iter().map(String::as_str).collect();
            if let Err(error) = git_commit_output(&root, &commit_refs) {
                // Round-40 review: the stash arm restores its own state on
                // failure; commit mode's `git add -A` has already rewritten
                // the user's index when the commit fails (no identity, a
                // rejecting hook), so the error must disclose the mutated
                // tree instead of leaving it silent.
                return Err(CliError::failed(format!(
                    "{error}; the `git add -A` this lane ran has staged the \
                     working tree — inspect with `git status` before continuing"
                )));
            }
            git_output(&root, &["checkout", branch])?;
        }
    }
    finish_checkout(&root, branch, output)
}

fn finish_checkout(root: &Path, branch: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let branches = workspace_branches_value(root)?;
    let value = serde_json::json!({
        "checkedOut": branch,
        "branches": branches,
    });
    Ok(success(render(
        output,
        format!("checked out {branch}"),
        &value,
    )))
}

fn workspace_diff(
    session_id: &str,
    root: &Path,
    file: Option<&str>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let root = canonical_workspace(root)?;
    // Resolved once per command rather than per file: `git rev-parse
    // --show-toplevel` is a process spawn, and the whole-workspace lane below
    // calls the per-file diff up to WORKSPACE_DIFF_FILE_CAP times. The root is
    // already canonical here, so the per-file helper no longer re-canonicalizes
    // it either.
    let at_git_root = git_root(&root).is_some_and(|git_root| git_root == root);
    match file {
        Some(file) => {
            let diff = workspace_diff_one(&root, at_git_root, file)?;
            let value = serde_json::json!({
                "relativePath": diff.0,
                "text": diff.1,
                "truncated": diff.2,
            });
            // Diff text is agent-authored workspace content rendered on a
            // terminal: same block sanitizer as the preview lane above.
            Ok(success(render(
                output,
                crate::support::collapse_block_control_characters(&diff.1),
                &value,
            )))
        }
        None => {
            // Whole-workspace diff: concatenate per-file diffs of every change
            // (the GUI shows the per-file list in the changes panel instead).
            // Capped so a 2,000-file refactor does not turn into thousands of
            // git spawns; the changes list itself stays uncapped.
            // The changes list the `workspace changes` command serializes,
            // fetched directly instead of round-tripping through that
            // command's rendered JSON stdout; the error text stays the
            // command lane's.
            let changes = workspace::workspace_changes(session_id, &root)
                .map_err(|error| CliError::failed(format!("code workspace changes: {error:#}")))?;
            let mut combined = String::new();
            let mut hit_diff_limit = false;
            let mut hit_file_cap = false;
            let mut failures: Vec<serde_json::Value> = Vec::new();
            for (diffed_files, row) in changes.changes.iter().enumerate() {
                if diffed_files >= WORKSPACE_DIFF_FILE_CAP {
                    hit_file_cap = true;
                    break;
                }
                // Stop diffing once the payload is over the cap instead of
                // accumulating every per-file diff (500 × 1 MiB) before the
                // final truncation runs.
                if combined.len() >= DIFF_LIMIT {
                    hit_diff_limit = true;
                    break;
                }
                // A file listed by `changes` that cannot be diffed is reported,
                // never dropped: silently omitting it would render exactly like
                // "this file has no changes", and the cases that get here are
                // the ones a caller most needs to know about — a file removed
                // between the status scan and its diff, an unreadable file, a
                // git invocation that failed, or a change row without a usable
                // `relativePath` (which reaches git as an empty pathspec and
                // fails there). The command still exits 0: this lane is a
                // best-effort aggregate over up to 500 files, and failing the
                // whole diff because one of them vanished mid-scan would lose
                // the other 499 diffs the caller asked for. The failure is
                // visible in three places instead — a marker inside `text`
                // (the only thing a human-mode caller sees), a `failures` array
                // in the JSON envelope (machine-readable, keyed by path), and a
                // stderr note.
                let relative = row.relative_path.as_str();
                match workspace_diff_one(&root, at_git_root, relative) {
                    Ok((_, text, _)) => {
                        if !combined.is_empty() {
                            combined.push('\n');
                        }
                        combined.push_str(&text);
                    }
                    Err(error) => {
                        let message = error.to_string();
                        note!("code workspace diff: {relative}: {message}");
                        if !combined.is_empty() {
                            combined.push('\n');
                        }
                        combined.push_str(&format!("# diff failed: {relative}: {message}\n"));
                        failures.push(serde_json::json!({
                            "relativePath": relative,
                            "error": message,
                        }));
                    }
                }
            }
            // Both caps are truncations like any other: files beyond the
            // 500-file cap are exactly the "listed by `changes` but not
            // diffed" case the doctrine above refuses to drop silently, and
            // small diffs can accumulate past 1 MiB without any single file
            // hitting the per-file cap. Each surfaces in the same three
            // places (text marker, `truncated` flag, stderr note) instead of
            // rendering like a complete diff that silently omitted its tail.
            for (hit, cap) in [
                (
                    hit_file_cap,
                    format!("stopped at the {WORKSPACE_DIFF_FILE_CAP}-file cap"),
                ),
                (
                    hit_diff_limit,
                    "stopped at the 1 MiB payload cap".to_owned(),
                ),
            ] {
                if !hit {
                    continue;
                }
                note!(
                    "code workspace diff: {cap}; the remaining changed files are not included — \
                     diff them with `pinvou code workspace diff <session> <path>`"
                );
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(&format!(
                    "# diff truncated: {cap}; the remaining changed files are not included\n"
                ));
            }
            // Actually cut the payload when reporting truncation — the
            // per-file path below does the same.
            let truncated = hit_diff_limit || hit_file_cap || combined.len() > DIFF_LIMIT;
            if truncated {
                truncate_utf8(&mut combined, DIFF_LIMIT);
            }
            let value = serde_json::json!({
                "relativePath": null,
                "text": combined,
                "truncated": truncated,
                "changes": changes.changes,
                // Always present (empty on the happy path) so a consumer can
                // test `failures.length` without distinguishing "no failures"
                // from "an older build that never reported them".
                "failures": failures,
            });
            Ok(success(render(
                output,
                crate::support::collapse_block_control_characters(&combined),
                &value,
            )))
        }
    }
}

/// One-file diff with the same composition rules as
/// `workspace::workspace_diff`: staged + unstaged sections, synthetic diff for
/// untracked text files, preview fallback outside git.
///
/// `root` must already be canonical and `at_git_root` must already say whether
/// it is the top level of a git work tree: both are resolved once by
/// `workspace_diff` (the latter costs a `git rev-parse` spawn) because the
/// whole-workspace lane calls this up to `WORKSPACE_DIFF_FILE_CAP` times, and
/// repeating them per file tripled the subprocess fan-out of the command.
fn workspace_diff_one(
    root: &Path,
    at_git_root: bool,
    relative_path: &str,
) -> Result<(String, String, bool), CliError> {
    let relative = normalize_relative_path(relative_path)?;
    let path = root.join(&relative);
    // No lexical containment re-check here: `normalize_relative_path` has
    // already rejected absolute paths and `..`/root/prefix components, so
    // `root.join(&relative)` cannot escape `root` (the former
    // `path.starts_with(root)` refusal was provably unreachable). The
    // symlink re-checks below are the load-bearing containment checks.
    let mut captured_over_cap = false;
    let mut text = if at_git_root {
        // Capped like the untracked lane below: a modified multi-gigabyte
        // file must not buffer whole just to be truncated at DIFF_LIMIT.
        // Round-51 review: `:(literal)` — `--` stops option parsing but not
        // pathspec globbing, so a requested `a*x.txt` used to render the
        // tracked `abx.txt`'s diff instead of its own. Mirrors the tracked-
        // ness oracle's literal pathspec in this file.
        let literal = format!(":(literal){relative}");
        let (unstaged, unstaged_cut) = git_output_capped(
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-color",
                "--",
                literal.as_str(),
            ],
            DIFF_READ_CAP,
        )?;
        let (staged, staged_cut) = git_output_capped(
            root,
            &[
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-color",
                "--",
                literal.as_str(),
            ],
            DIFF_READ_CAP,
        )?;
        captured_over_cap = unstaged_cut || staged_cut;
        let mut combined = String::new();
        if !staged.trim().is_empty() {
            combined.push_str("# staged\n");
            combined.push_str(&staged);
        }
        if !unstaged.trim().is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str("# unstaged\n");
            combined.push_str(&unstaged);
        }
        if combined.is_empty() && path.is_file() {
            // Round-40 review: the synthetic new-file diff is only correct
            // for an UNTRACKED file — a tracked, unmodified file reached
            // this arm too and `untracked_diff` reported the whole content
            // as added from /dev/null. The app's `workspace_diff` carries
            // the same arm and the same `ls-files --error-unmatch` fix
            // (root-fixed there, mirrored here — the differential pin test
            // now covers the tracked-unmodified case). Round-48: the
            // tracked-ness oracle is exit-code aware — `--error-unmatch`
            // exits 1 exactly for the untracked case, and any other git
            // failure answers "tracked" (silence) instead of fabricating a
            // whole-file addition.
            if git_ls_files_tracked(root, &relative) {
                String::new()
            } else {
                untracked_diff(root, &path, &relative)?
            }
        } else {
            combined
        }
    } else if path.is_file() {
        // Round-40 review M5: the checks above are lexical (`..` rejection +
        // `starts_with`), which a symlink defeats — `notes.md ->
        // ~/.ssh/id_ed25519` resolves through the workspace path. The GUI
        // preview lane this arm mirrors canonicalizes and re-checks
        // containment (`resolve_existing_path` →
        // `ensure_path_within_workspace`); do the same before opening. The
        // git-lane `untracked_diff` used to share this hole byte-for-byte
        // with the app's own `untracked_diff`; round-48 root-fixed the app
        // side and mirrors the same canonicalize → containment →
        // read-canonical discipline here.
        let canonical = canonicalize_within_workspace(root, &path, &relative)?;
        // Round-46 review: file_kind and the open both used the ORIGINAL
        // spelling, so a workspace-local process could swap `path` to a
        // symlink after the containment check and route e.g. ~/.ssh/id_rsa
        // into the diff output. The PR's own discipline elsewhere
        // (artifacts/memory/voice) is "the CANONICAL path is what was
        // policy-checked, so it is also what gets read" — apply it here.
        match file_kind(&canonical) {
            // Mirror the GUI preview lane: read at most PREVIEW_LIMIT+1 bytes
            // and convert lossily instead of loading arbitrary multi-gigabyte
            // files or failing whole-file on non-UTF-8 content.
            "text" => {
                let mut bytes = Vec::new();
                std::fs::File::open(&canonical)
                    .and_then(|mut file| {
                        file.by_ref()
                            .take(PREVIEW_LIMIT as u64 + 1)
                            .read_to_end(&mut bytes)
                    })
                    .map_err(|error| CliError::failed(format!("code workspace diff: {error}")))?;
                String::from_utf8_lossy(&bytes).into_owned()
            }
            "image" => "image file: use `pinvou code workspace preview` for a data URL".to_owned(),
            _ => "binary file: text diff preview is not supported".to_owned(),
        }
    } else {
        "file was deleted; a non-git workspace cannot recover the pre-delete content".to_owned()
    };
    // A captured_over_cap cut means the take() hit the read cap even if the
    // lossy decode shrank the payload under DIFF_LIMIT — the marker must
    // still fire, so the flag joins the length check.
    let truncated = captured_over_cap || text.len() > DIFF_LIMIT;
    if truncated {
        truncate_utf8(&mut text, DIFF_LIMIT);
        text.push_str("\n\n...diff truncated");
    }
    Ok((relative, text, truncated))
}

/// The canonicalize → containment → read-canonical discipline shared by the
/// non-git lane of `workspace_diff_one` and `untracked_diff`: resolve both
/// ends through symlinks, refuse a path that escapes the workspace, and hand
/// the canonical path back so the caller reads what was policy-checked. The
/// two error strings are the byte-identical contract both lanes pin.
fn canonicalize_within_workspace(
    root: &Path,
    path: &Path,
    relative: &str,
) -> Result<PathBuf, CliError> {
    let canonical_root = std::fs::canonicalize(root).map_err(|error| {
        CliError::failed(format!(
            "code workspace diff: cannot resolve the workspace: {error}"
        ))
    })?;
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        CliError::failed(format!(
            "code workspace diff: cannot resolve {relative}: {error}"
        ))
    })?;
    if !canonical.starts_with(&canonical_root) {
        return Err(CliError::failed(
            "code workspace diff: path escapes the workspace through a symlink",
        ));
    }
    Ok(canonical)
}

fn untracked_diff(root: &Path, path: &Path, relative: &str) -> Result<String, CliError> {
    // Round-48 review MAJOR: resolve through symlinks and re-check
    // containment BEFORE opening, then read the CANONICAL path — the
    // lexical `root.join(relative)` let an untracked symlink planted in
    // the agent-writable workspace (`notes.md -> ~/.ssh/id_ed25519`) dump
    // the target's bytes as a synthetic "new file" diff. Root-fixed in the
    // app's `untracked_diff` the same way (round-48), so the two surfaces
    // keep their differential guarantee.
    let canonical = canonicalize_within_workspace(root, path, relative)?;
    if file_kind(&canonical) != "text" {
        return Ok("untracked binary files do not support diff preview".to_owned());
    }
    // The output is truncated at DIFF_LIMIT, but the read itself must also be
    // bounded: a multi-GB text file would be loaded whole just to be cut.
    // The read takes DIFF_READ_CAP — DIFF_LIMIT + 1 KiB, overshooting the cut
    // so the loop sees past-limit content and fires its break without a
    // second read — while the exactness of the truncation marker comes from
    // the final cut at DIFF_LIMIT below, which holds no matter how many bytes
    // were read. A torn multi-byte tail is lossy-decoded away.
    let file = std::fs::File::open(&canonical)
        .map_err(|error| CliError::failed(format!("code workspace diff: {error}")))?;
    let mut capped = file.take(DIFF_READ_CAP);
    let mut raw = Vec::new();
    capped
        .read_to_end(&mut raw)
        .map_err(|error| CliError::failed(format!("code workspace diff: {error}")))?;
    let content = String::from_utf8_lossy(&raw);
    let mut output_text = format!(
        "diff --git a/{0} b/{0}\nnew file mode 100644\n--- /dev/null\n+++ b/{0}\n",
        relative
    );
    for line in content.lines() {
        output_text.push('+');
        output_text.push_str(line);
        output_text.push('\n');
        if output_text.len() > DIFF_LIMIT {
            break;
        }
    }
    Ok(output_text)
}

/// Capture cap for the tracked-ness oracle below: `ls-files --error-unmatch
/// -- <path>` prints at most the matched path(s), far below any plausible
/// answer's size, while keeping the supervised drain bounded (the drain
/// discards past the cap and can never deadlock either way — see
/// [`drain_capped_to_eof`](crate::support::drain_capped_to_eof)).
const GIT_LS_FILES_CAPTURE_CAP: u64 = 64 * 1024;

/// Tracked-ness oracle for the git lane: `ls-files --error-unmatch` exits 0
/// with the path for a TRACKED file and exits 1 for an untracked one, but
/// any other git failure (index.lock contention, broken repo, git missing)
/// lands in `git_output`'s `Err` too — the previous `unwrap_or(false)`
/// flattened that into "untracked" and degraded a tracked unmodified file
/// back into a fabricated whole-file addition. Unknown answers "tracked"
/// (silence, never a fabricated diff); mirrors the app-side
/// `ls_files_tracked` (round-48).
fn git_ls_files_tracked(root: &Path, relative: &str) -> bool {
    // Round-49: this was the crate's last bare vendor child (`Command::
    // output()` — no process group, no supervision registration, no output
    // cap) while every sibling git lane documents supervision as an
    // invariant. Same capture core the diff lanes use, so an interrupt
    // targeting the CLI alone takes this git child down with it instead of
    // orphaning it; this call needs only the exit code, so the cap is the
    // small [`GIT_LS_FILES_CAPTURE_CAP`]. `git_command` still owns the
    // environment contract (stdin null, ambient git redirection variables
    // stripped) and the exit-code oracle below is unchanged.
    // Round-51 review: the `:(literal)` pathspec prefix disables globbing —
    // `--` stops option parsing but not wildcards, so an untracked `a*x.txt`
    // used to match the tracked `abx.txt`, exit 0, and get misanswered
    // "tracked" (its diff silently disappeared). Mirrors the app-side
    // `ls_files_tracked` (round-51).
    let arguments = [
        "ls-files",
        "--error-unmatch",
        "--",
        &format!(":(literal){relative}"),
    ];
    let (status, stdout_bytes) = match run_git_at_capped(root, &arguments, GIT_LS_FILES_CAPTURE_CAP)
    {
        Ok((status, stdout_bytes, _, _)) => (status, stdout_bytes),
        // A spawn/wait failure (git missing, a hard supervision refusal) is
        // no answer either: keep the "tracked" (stay silent) verdict, as the
        // bare `.output()` error arm did.
        Err(_) => return true,
    };
    if status.success() {
        !String::from_utf8_lossy(&stdout_bytes).trim().is_empty()
    } else {
        // `--error-unmatch` exits 1 exactly for the not-listed (untracked)
        // case; anything else is a git failure, not an answer, and keeps
        // the "tracked" (stay silent) answer.
        status.code() != Some(1)
    }
}

/// Session → workspace root with the same gate as the GUI's
/// `codex_workspace_root`: the session must be an ACP or native code session
/// and the resolved workspace must exist. The stores this gate opens stay
/// private to it; every caller only needs the root.
fn with_workspace_session(
    session: &str,
    handler: impl FnOnce(String, &Path) -> Result<CliOutcome, CliError>,
) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    require_existing(&store, session, "workspace")?;
    // Workspace *operations* stay record-gated (empty model): a sidecar-lost
    // ACP session has no reliable workspace record, so resolving one would
    // guess at a directory.
    let (_, root, available) = code_workspace_info(&store, &agents, session, "")?;
    if !available {
        return Err(CliError::failed(format!(
            "code_workspace_unavailable: workspace {} is not available",
            root.display()
        )));
    }
    handler(session.to_owned(), &root)
}

// ── checkpoints ─────────────────────────────────────────────────────────────

/// Native-code-session gate mirroring `resolve_code_session_roots` (the GUI's
/// `SessionStore::is_code_session` is pub(crate); the persisted
/// `session-agents.json` record carries the same mode flag).
fn require_native_code_session(
    store: &SessionStore,
    agents: &SessionAgentStore,
    session: &str,
) -> Result<(PathBuf, PathBuf), CliError> {
    // Round-52 review: existence BEFORE the code-session check. The
    // persisted record lookup answers false for a missing id
    // (`unwrap_or_default` on the store read), so a typo'd session id used
    // to be misdiagnosed as "only native code sessions support
    // checkpoints" instead of the not-found answer every sibling lane
    // gives (`require_existing`).
    require_existing(store, session, "checkpoints")?;
    if !agents.is_code_session(session) {
        return Err(CliError::failed(format!(
            "code_checkpoints_requires_native_code_session: only native code sessions support \
             checkpoints (session {session})"
        )));
    }
    // Round-41 review: pre-gate scheduled-run sessions here, BEFORE the
    // checkpoint machinery touches the working tree. A code-mode record on a
    // SCHED- session (no current writer produces one — this is
    // defense-in-depth) used to pass this gate, restore the tree in step 1,
    // and then fail deterministically in `truncate_to_user_turn`'s own
    // refusal — with retry advice that can never succeed and a fresh
    // PreRestore checkpoint minted per attempt.
    if matches!(store.session_kind(session), Ok(SessionKind::ScheduledRun)) {
        return Err(CliError::failed(format!(
            "code_checkpoints_requires_native_code_session: scheduled-run sessions do not \
             support checkpoints (session {session})"
        )));
    }
    let roots = store
        .session_roots(session)
        .map_err(|error| crate::support::store_error("code", "checkpoints", session, error))?;
    Ok((roots.ledger, roots.execution))
}

fn checkpoints_list(session: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    let (ledger, _) = require_native_code_session(&store, &agents, session)?;
    let entries = checkpoints::list_checkpoints(&ledger)
        .map_err(|error| crate::support::store_error("code", "checkpoints list", session, error))?;
    let value = serde_json::to_value(&entries)
        .map(|checkpoints| serde_json::json!({ "session": session, "checkpoints": checkpoints }))
        .map_err(|error| {
            CliError::failed(format!(
                "checkpoints list({session}): checkpoint entries failed to serialize: {error}"
            ))
        })?;
    let human = crate::support::join_rows(&entries, |entry| {
        format!(
            "{}\t{}\t{}\t{}",
            entry.id,
            match entry.kind {
                checkpoints::CheckpointKind::Turn => "turn",
                checkpoints::CheckpointKind::PreRestore => "pre-restore",
            },
            entry
                .turn
                .map(|turn| turn.to_string())
                .unwrap_or_else(|| "-".to_owned()),
            // Labels are agent/GUI-authored display text: same row
            // sanitizer as every other vendor-fed cell (the app side
            // only trims and clamps the length, it does not strip
            // control or bidi characters).
            crate::support::collapse_control_characters(&entry.label),
        )
    });
    Ok(success(render(output, human, &value)))
}

fn checkpoints_diff(
    session: &str,
    checkpoint_id: &str,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    if !valid_checkpoint_id(checkpoint_id) {
        return Err(CliError::usage("invalid checkpoint id"));
    }
    // `diff_checkpoint` writes the shadow index (`git add -A`), so it takes
    // the same session mutation lock as rewind/undo, plus the execution-root
    // lock: a concurrent CLI rewind of a *different* session bound to the
    // same project directory would otherwise be diffed against a
    // half-restored tree (the GUI gates diff on busy same-root peers the
    // same way).
    let mut mutation_lock = session_mutation_lock(session, "diff")?;
    let _mutation_guard = lock_session_for_mutation(&mut mutation_lock, session, "diff")?;
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    let (ledger, execution) = require_native_code_session(&store, &agents, session)?;
    let root = canonical_execution_root(&execution);
    let mut root_lock = execution_root_lock(&root, "diff")?;
    let _root_guard = lock_root_for_mutation(&mut root_lock, &root, "diff", session)?;
    let diff = checkpoints::diff_checkpoint(&ledger, &execution, checkpoint_id, true).map_err(
        |error| crate::support::store_error("code", "checkpoints diff", checkpoint_id, error),
    )?;
    let value = serde_json::to_value(&diff)
        .map(|value| serde_json::json!({ "session": session, "diff": value }))
        .map_err(|error| {
            CliError::failed(format!(
                "checkpoints diff({session}): checkpoint diff failed to serialize: {error}"
            ))
        })?;
    // The patch is `git diff` over the execution root — raw working-tree
    // file content, i.e. agent-authored text rendered on a terminal: same
    // block sanitizer as the workspace diff lane above.
    let human = format!(
        "checkpoint: {}\nchanges: {}\npatch:\n{}",
        diff.checkpoint.id,
        diff.changes.len(),
        crate::support::collapse_block_control_characters(&diff.patch),
    );
    Ok(success(render(output, human, &value)))
}

/// Mirrors `validate_checkpoint_id`.
fn valid_checkpoint_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

/// Exact user-turn count over transcript JSON, via the app-side entry point
/// that runs the engine's own era-form counting (`user_turn_prompt_indices`).
/// This replaces a JSON approximation that counted image-only turns the engine
/// treats as non-prompt and could wedge `checkpoints rewind` in a
/// code-restored state (the CLI pre-check passed, the store's authoritative
/// recount refused, and nothing changed on retry). The values were just
/// serialized from typed messages, so a deserialization failure is a
/// transcript-integrity error, not a parse hiccup.
fn count_user_turns_exact(messages: &serde_json::Value) -> Result<u32, CliError> {
    // The transcript is serialized from a typed `Vec<Turn>`, so a non-array
    // payload is the transcript-integrity failure the header names — not an
    // empty history that would surface as a misleading "0 turns" rewind
    // refusal (round-39 review).
    let Some(array) = messages.as_array() else {
        return Err(CliError::failed(
            "code session transcript is malformed: expected a turn array",
        ));
    };
    checkpoints::count_user_turns_in_json(array)
        .map_err(|error| CliError::failed(format!("code session transcript is malformed: {error}")))
}

/// Mirrors `resolve_rewind_plan`: "rewind to turn N" restores the Turn
/// snapshot of turn N+1, selected through the SHARED
/// `resolve_rewind_turn_snapshot` so the CLI cannot drift from the GUI.
/// Degraded (conversation-only) rewinds are a GUI confirmation variant; the
/// CLI always attempts the restore and errors when the snapshot is missing.
/// Round-34 P1-2: multiple same-number Turn snapshots (an interrupted
/// historical invalidation whose reconciliation could not establish
/// ownership) refuse with `checkpoint_ambiguous` instead of first-wins
/// selecting the first-created — potentially abandoned-branch — snapshot
/// while the transcript kept the redone branch.
fn resolve_rewind_plan(
    entries: &[checkpoints::CheckpointMeta],
    keep_turns: u32,
) -> Result<checkpoints::CheckpointMeta, CliError> {
    let target_turn = keep_turns + 1;
    match checkpoints::resolve_rewind_turn_snapshot(entries, keep_turns) {
        checkpoints::RewindTurnSnapshot::Exact(checkpoint) => Ok(checkpoint),
        checkpoints::RewindTurnSnapshot::Ambiguous => Err(CliError::failed(format!(
            "checkpoint_ambiguous: turn {target_turn} has multiple candidate snapshots (an \
             interrupted invalidation whose ownership cannot be established); refusing to \
             restore an abandoned branch's workspace — retry the rewind once (it reconciles \
             resolvable duplicates) or rewind the conversation only"
        ))),
        checkpoints::RewindTurnSnapshot::Missing => Err(CliError::failed(format!(
            "checkpoint_missing: no checkpoint for turn {target_turn} (evicted or capture \
             failed at the time); use a turn that still has a snapshot"
        ))),
    }
}

/// Newest matching prior rewind record's bound PreRestore id (if any) now
/// lives in the shared feature layer as
/// `pinvou3_lib::features::code_checkpoints::matching_prior_retry_bound_id`
/// (PR #1025 review 6585027595 P2): the file-local copy could not skip
/// records binding the already-restored tree, so a repeated post-restore
/// failure's record answered the precheck and refused the carried original
/// binding.
///
/// Round-34 P2-5: persist the retry binding evidence after a post-restore
/// failure. A rewind that restored the workspace and then failed before the
/// truncation's own record write (the post-restore index reread, or the
/// retry-binding resolution) used to leave no sidecar record: the restore's
/// PreRestore (a snapshot of the ORIGINAL tree) stayed live but unbound, and
/// the retry bound its own fresh PreRestore (a snapshot of the
/// ALREADY-RESTORED tree), so Undo returned to the rewound tree and the
/// original workspace was unreachable. The pending record carries the
/// captured PreRestore id plus the untruncated revision and requested
/// keep_turns — exactly the keys the retry's binding resolvers match on.
/// No revision evidence or no restore → nothing to bind.
fn persist_retry_binding_evidence(
    store: &SessionStore,
    session: &str,
    keep_turns: u32,
    restored: Option<&checkpoints::CheckpointMeta>,
    current_revision: Option<&str>,
) {
    let (Some(checkpoint), Some(revision)) = (restored, current_revision) else {
        return;
    };
    if let Err(error) =
        store.record_pending_rewind_binding(session, keep_turns, &checkpoint.id, revision)
    {
        note!(
            "[pinvou-cli] recording the retry rollback-point binding failed (rollback point {}): \
             {error:#}",
            checkpoint.id
        );
    }
}

/// `code checkpoints rewind <session> <turn> --yes`: the headless mirror of
/// the GUI `rewind_to_turn` orchestration — stale-snapshot reconciliation,
/// checkpoint restore (auto PreRestore), transcript truncation with the
/// sidecar backup, and invalidation of the abandoned branch snapshots.
/// The GUI's busy gates (EnginePool turn reservation, execution-root mutex)
/// only exist inside the running app; the cross-process advisory lock
/// serializes CLI×CLI mutations, but a GUI turn running on the same session
/// cannot be detected here — do not rewind a session whose GUI Code session
/// may be mid-turn.
fn checkpoints_rewind(
    session: &str,
    keep_turns: u32,
    yes: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let mut mutation_lock = session_mutation_lock(session, "rewind")?;
    let _mutation_guard = lock_session_for_mutation(&mut mutation_lock, session, "rewind")?;
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    let (ledger, execution) = require_native_code_session(&store, &agents, session)?;

    // Operation-level rewind admission: acquire BEFORE the per-root lock,
    // stale reconciliation/precheck, and hold through restore, truncate, and
    // the abandoned-branch index RMW. Lock order is consistently admission →
    // root lock: a waiter parked on the 180s admission budget
    // (`REWIND_ADMISSION_LOCK_WAIT`) holds no per-root lock that would block
    // rewinds on that root. Slow external git ref/gc cleanup runs after the
    // guard is
    // dropped (the index RMW itself is serialized by the per-ledger lock);
    // workspace restore itself runs under admission.
    let admission = pinvou3_lib::features::sessions::lock_rewind_admission().map_err(|error| {
        CliError::failed(format!(
            "code checkpoints rewind: admission lock failed, aborting before any change: {error:#}"
        ))
    })?;
    // Second lock keyed by the (canonical) execution root: two CLI processes
    // rewinding *different* sessions bound to the same project directory must
    // not interleave file restores on one working tree.
    let root = canonical_execution_root(&execution);
    let mut root_lock = execution_root_lock(&root, "rewind")?;
    let _root_guard = lock_root_for_mutation(&mut root_lock, &root, "rewind", session)?;

    // Load once up front: stale reconciliation is keyed on the current
    // messages against each record's kept-prefix evidence (sidecar records
    // persist before transcript commit).
    let loaded = store.load(session).map_err(|error| {
        crate::support::store_error("code", "checkpoints rewind", session, error)
    })?;
    let current_turns = {
        let messages = serde_json::to_value(&loaded.messages)
            .map_err(|error| CliError::failed(format!("code checkpoints rewind: {error}")))?;
        count_user_turns_exact(&messages)?
    };
    let current_revision = match pinvou3_lib::features::sessions::transcript_revision(
        &loaded.messages,
    ) {
        Ok(revision) => Some(revision),
        Err(error) => {
            // 与 GUI 同语义（app/commands/checkpoints.rs 的「跳过重试回退绑定」）：
            // current_revision = None 除了跳过陈旧快照对账，也让失败重试的
            // PreRestore 重绑定（checkpoint_trees_match 同树证明）一并跳过。
            note!(
                "[pinvou-cli] transcript revision failed (stale reconciliation skipped; retry PreRestore rebinding also skipped): {error:#}"
            );
            None
        }
    };
    // Admission is already held: use the caller-holds-lock reader so a
    // corrupt/oversized sidecar is surfaced (and quarantined under the held
    // lock) instead of self-conflicting in TryLockAndRecheck.
    // Fail-closed on a read error (PR #1025 review P2): an unreadable backup
    // history must not read as "empty history" — a retry after an interrupted
    // rewind (code restored, truncation not committed) binds its Undo target
    // through these records, and proceeding without them would bind the fresh
    // PreRestore (the already-restored tree) and lose the original workspace
    // target. Nothing has been mutated at this point, so refusing is free.
    let prev_records = store
        .rewound_turns_records_under_admission(session)
        .map_err(|error| {
            CliError::failed(format!(
                "code checkpoints rewind: reading rewind backups failed, aborting before any \
                 change: {error:#}"
            ))
        })?;
    // Stale Turn snapshot reconciliation (same shared helper as the GUI),
    // keyed on current messages against each record's kept-prefix evidence.
    // Index RMW is per-ledger-locked; collect the slow git ref cleanups to
    // finish after the broad admission guard is released (on both success and
    // error paths).
    let mut deferred_cleanups = checkpoints::reconcile_stale_turn_checkpoints_deferred(
        &ledger,
        &prev_records,
        &loaded.messages,
        current_turns,
    );

    let execution_result = (|| -> Result<_, CliError> {
        let entries = checkpoints::list_checkpoints(&ledger).map_err(|error| {
            crate::support::store_error("code", "checkpoints rewind", session, error)
        })?;
        if keep_turns >= current_turns {
            return Err(CliError::failed(format!(
                "cannot_rewind: the session currently has {current_turns} turns; cannot rewind past \
                 turn {keep_turns}"
            )));
        }
        let checkpoint = resolve_rewind_plan(&entries, keep_turns)?;
        // The restore target's commit: the evidence key for the retry
        // binding's carry filter (records binding this tree are the
        // already-restored state a repeated post-restore failure appended —
        // PR #1025 review 6585027595 P2).
        let target_commit = Some(checkpoint.commit.as_str());

        // Backup admission precheck (review P2, orchestration order): run the
        // transcript backup's full admission (per-record cap + global budget
        // headroom) BEFORE the workspace restore, mirroring the desktop
        // orchestrator. Previously an oversized rewind restored the files
        // first, then failed deterministically in the truncation backup —
        // workspace and conversation out of sync, no Undo entry, retry
        // reproducing the same refusal. Under the held flock no writer can
        // change the sidecar between this precheck and the truncate landing.
        store
            .precheck_rewind_truncate_locked(session, keep_turns, &admission)
            .map_err(|error| {
                CliError::failed(format!("code checkpoints rewind: backup precheck failed, aborting before any change: {error:#}"))
            })?;

        // Retry PreRestore binding precheck: if a prior uncommitted rewind for
        // the same keep_turns bound P1 and P1 is no longer live in the
        // pre-restore index, fail BEFORE restoring the workspace (code
        // untouched). A still-live P1 is pinned through the restore's
        // automatic PreRestore eviction via `preserve_p1`. Both lookups
        // receive the ledger and the rewind target commit so records binding
        // the already-restored tree (repeated post-restore failures) are
        // skipped and the original binding is carried
        // (PR #1025 review 6585027595 P2).
        let preserve_p1 = checkpoints::matching_retry_pre_restore_id(
            &prev_records,
            keep_turns,
            current_revision.as_deref(),
            &entries,
            &ledger,
            target_commit,
        );
        if let Some(bound_id) = checkpoints::matching_prior_retry_bound_id(
            &prev_records,
            keep_turns,
            current_revision.as_deref(),
            &entries,
            &ledger,
            target_commit,
        ) {
            if preserve_p1.as_deref() != Some(bound_id) {
                return Err(CliError::failed(format!(
                    "code checkpoints rewind: prior uncommitted retry's pre-restore checkpoint \
                     {bound_id} is no longer in the index; refusing to restore code (code not \
                     restored, prior rollback point unavailable), target checkpoint {}",
                    checkpoint.id
                )));
            }
        }

        // 1) Restore the code snapshot (restore_checkpoint_preserving_deferred
        //    forces a PreRestore rollback point, preserves P1 via
        //    extra_preserve, and returns slow eviction ref/sweep/gc cleanup as
        //    deferred work for after the admission guard drops).
        let preserve: Vec<String> = preserve_p1.iter().cloned().collect();
        let (undo, restore_cleanup) = checkpoints::restore_checkpoint_preserving_deferred(
            &ledger,
            &execution,
            &checkpoint.id,
            &preserve.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .map_err(|error| {
            crate::support::store_error("code", "checkpoints rewind", &checkpoint.id, error)
        })?;
        deferred_cleanups.extend(restore_cleanup);
        // 2) Truncate the transcript to the end of turn N (backs up the removed
        //    messages into the rewind sidecar, bound to the PreRestore id — or
        //    rebound to the prior attempt's P1 on a crash-retry before commit).
        //    Admission is already held (acquired before the precheck), so the
        //    truncate goes through the locked variant with the guard — the
        //    public variant would re-acquire the same flock and self-timeout.
        // Retry binding after restore: compare the fresh PreRestore tree against
        // the restored target tree; P1 is rebound only when the trees match
        // (positive evidence no workspace edits happened between the failed
        // attempt and this retry), otherwise bind the fresh PreRestore.
        let workspace_matches_target =
            checkpoints::checkpoint_trees_match(&ledger, &undo.commit, &checkpoint.commit);
        // Partial-success disclosure (PR #1025 review P2): this index read
        // runs AFTER the restore has already rewritten the workspace. The
        // error must keep the original recovery reference — the PreRestore id
        // the restore just committed (it stays a live ledger entry) — and
        // state plainly that files changed while the conversation did not,
        // instead of a bare read error that reads as "nothing happened".
        let live_entries = match checkpoints::list_checkpoints(&ledger) {
            Ok(entries) => entries,
            Err(error) => {
                // Round-34 P2-5: the restore already rewrote the workspace, so
                // this failure must leave the retry binding evidence — without
                // it the retry binds its own fresh PreRestore (the
                // already-restored tree) and Undo can no longer reach the
                // original tree.
                persist_retry_binding_evidence(
                    &store,
                    session,
                    keep_turns,
                    Some(&undo),
                    current_revision.as_deref(),
                );
                return Err(CliError::failed(format!(
                    "code checkpoints rewind: code was restored (original code kept in rollback \
                     point {}), but reading the checkpoint index failed: {error:#}; the \
                     conversation was not truncated. Retry the rewind to complete the truncation",
                    undo.id
                )));
            }
        };
        let pre_restore_id = match checkpoints::resolve_retry_pre_restore_id(
            &prev_records,
            keep_turns,
            current_revision.as_deref(),
            &live_entries,
            Some(undo.id.clone()),
            workspace_matches_target,
            &ledger,
            target_commit,
        ) {
            Ok(id) => id,
            Err(error) => {
                // Round-34 P2-5: same binding-evidence duty as the reread
                // failure above — the workspace is already restored, so the
                // retry must be able to rebind the original rollback target.
                persist_retry_binding_evidence(
                    &store,
                    session,
                    keep_turns,
                    Some(&undo),
                    current_revision.as_deref(),
                );
                // Code was already restored: disclose that and the fresh
                // PreRestore id (mirroring the truncate-failure wording).
                return Err(CliError::failed(format!(
                    "code checkpoints rewind: code was restored (original code kept in rollback \
                     point {}), but retry rollback-point binding failed: {error:#}. Retry the \
                     rewind to complete the truncation",
                    undo.id
                )));
            }
        };
        let outcome = store
            .truncate_to_user_turn_locked(session, keep_turns, pre_restore_id, &admission)
            .map_err(|error| {
                CliError::failed(format!(
                    "code checkpoints rewind: code was restored (original code kept in rollback point \
                     {}), but truncating the transcript failed: {error:#}. Retry the rewind to \
                     complete the truncation",
                    undo.id
                ))
            })?;
        // 3) Invalidate the abandoned branch snapshots (best-effort, same as
        //    GUI): the index RMW runs under the per-ledger lock while the
        //    admission guard is still held; its slow git ref/gc cleanup is
        //    queued to finish after the guard drops.
        match checkpoints::invalidate_turn_checkpoints_after_deferred(&ledger, keep_turns) {
            Ok((_, cleanup)) => deferred_cleanups.push(cleanup),
            Err(error) => {
                note!(
                    "[pinvou-cli] invalidating abandoned checkpoints failed (rewind already applied): {error:#}"
                );
            }
        }
        Ok((undo, outcome))
    })();
    // Release the broad admission flock BEFORE the slow external git ref
    // cleanup (per-ledger index RMW is already committed above). The list
    // includes stale reconciliation, restore eviction, and abandoned-branch
    // cleanups, and is finished on error too.
    drop(admission);
    for cleanup in deferred_cleanups {
        cleanup.finish();
    }
    let (undo, outcome) = execution_result?;
    let value = serde_json::json!({
        "session": session,
        "restoredCheckpoint": undo,
        "rewoundTurns": outcome.rewound_turns,
        "degraded": false,
        "hadCompaction": outcome.had_compaction,
    });
    let human = format!(
        "rewound {} to turn {keep_turns}\nrestored checkpoint: {}\nremoved turns: {}\ncompaction residue: {}",
        session,
        undo.id,
        outcome.rewound_turns,
        if outcome.had_compaction { "yes" } else { "no" },
    );
    Ok(success(render(output, human, &value)))
}

/// The undoability probe's result as a typed value, so the caller reads
/// `checkpoint_id` directly instead of re-parsing a `serde_json::Value`.
/// Field types mirror the rewind sidecar record (`RewoundTurnsRecord`) the
/// probe validates.
struct UndoState {
    checkpoint_id: Option<String>,
    kept_turns: u32,
    rewound_turns: u32,
    rewound_at: String,
}

impl UndoState {
    /// The `"info"` envelope object, in the exact shape the probe used to
    /// hand-build (same camelCase keys, same field order). A
    /// `#[derive(serde::Serialize)]` with `rename_all` would need a direct
    /// `serde` dependency this crate does not carry.
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "checkpointId": self.checkpoint_id,
            "keptTurns": self.kept_turns,
            "rewoundTurns": self.rewound_turns,
            "rewoundAt": self.rewound_at,
        })
    }
}

/// Undoability probe mirroring `resolve_rewind_undo_state`: latest sidecar
/// record, current turn count equals the kept count, transcript revision
/// matches, and the bound PreRestore checkpoint still exists.
fn resolve_undo_state(
    store: &SessionStore,
    ledger: &Path,
    session: &str,
) -> Result<Option<UndoState>, CliError> {
    let Some(record) = store
        .latest_rewound_turns_record_under_admission(session)
        .map_err(|error| crate::support::store_error("code", "checkpoints undo", session, error))?
    else {
        return Ok(None);
    };
    let loaded = store
        .load(session)
        .map_err(|error| crate::support::store_error("code", "checkpoints undo", session, error))?;
    let messages = serde_json::to_value(&loaded.messages)
        .map_err(|error| CliError::failed(format!("code checkpoints undo: {error}")))?;
    if count_user_turns_exact(&messages)? != record.kept_turns {
        return Ok(None);
    }
    if !record.truncated_revision.is_empty() {
        let revision = pinvou3_lib::features::sessions::transcript_revision(&loaded.messages)
            .map_err(|error| {
                crate::support::store_error("code", "checkpoints undo", session, error)
            })?;
        if revision != record.truncated_revision {
            return Ok(None);
        }
    }
    let checkpoint_id = match &record.pre_restore_checkpoint_id {
        Some(bound) => {
            let entries = checkpoints::list_checkpoints(ledger).map_err(|error| {
                crate::support::store_error("code", "checkpoints undo", session, error)
            })?;
            let still_there = entries.iter().any(|entry| {
                entry.kind == checkpoints::CheckpointKind::PreRestore && entry.id == *bound
            });
            if !still_there {
                return Ok(None);
            }
            Some(bound.clone())
        }
        None => None,
    };
    let removed = serde_json::to_value(&record.removed_messages)
        .map_err(|error| CliError::failed(format!("code checkpoints undo: {error}")))?;
    Ok(Some(UndoState {
        checkpoint_id,
        kept_turns: record.kept_turns,
        rewound_turns: count_user_turns_exact(&removed)?,
        rewound_at: record.rewound_at,
    }))
}

/// Failure report for the transcript-restore step of `checkpoints undo`, when
/// the working tree has already been restored. `tree_restored` says whether a
/// tree restore actually ran: a rewind record with no bound PreRestore
/// checkpoint only ever restores the transcript, so claiming a restored
/// working tree there would misdescribe the state the retry starts from.
/// `condition_broken` says whether the undo precondition no longer holds (new
/// turns, edits, or the bound checkpoint vanished): that failure is not
/// retryable, every other one is.
/// Selected by the re-derived undo state, never by the store's message text.
fn undo_restore_failure(
    condition_broken: bool,
    session: &str,
    checkpoint_id: Option<&str>,
    detail: &str,
) -> CliError {
    let rollback_point = checkpoint_id.unwrap_or("-");
    let tree_half = if checkpoint_id.is_some() {
        "the working tree was already restored to rollback point, but"
    } else {
        // No PreRestore bound: this undo never touches the working tree.
        "the transcript restore alone (this rewind bound no tree checkpoint), but"
    };
    if condition_broken {
        CliError::failed(format!(
            "code_checkpoints_undo_condition_changed({session}): {tree_half} restoring the \
             transcript failed at rollback point {rollback_point}: \
             {detail}. This is not retryable; the rewind record was not consumed but the \
             truncated messages remain in the rewind backup — handle manually (new turns or \
             edits landed after the rewind)"
        ))
    } else {
        CliError::failed(format!(
            "code checkpoints undo({session}): {tree_half} restoring the transcript failed at \
             rollback point {rollback_point}: {detail}. \
             The rewind record was not consumed, so `checkpoints undo` can be retried"
        ))
    }
}

/// `code checkpoints undo <session>`: headless mirror of `undo_last_rewind`.
/// Restores the working tree and rewrites the transcript, so it requires
/// `--yes` like `rewind`.
fn checkpoints_undo(session: &str, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let mut mutation_lock = session_mutation_lock(session, "undo")?;
    let _mutation_guard = lock_session_for_mutation(&mut mutation_lock, session, "undo")?;
    let store = open_store()?;
    let agents = SessionAgentStore::load_or_empty();
    let (ledger, execution) = require_native_code_session(&store, &agents, session)?;
    // Operation-level rewind admission (limits-audit review P2): the same
    // cross-process flock, taken BEFORE the per-root lock, the undoability
    // precheck, and the working-tree restore, held across both restores.
    // Lock order is consistently admission → root lock (a waiter on the 180s
    // admission budget holds no per-root lock). The old order restored the
    // tree first and only then entered `restore_rewound_turns`, which
    // acquires the in-process locks and the flock inside: a peer rewind on a
    // DIFFERENT execution root (the sidecar flock is global while the root
    // lock is per-root) could park this undo for the bounded wait AFTER the
    // tree had already been restored, then fail there — tree restored,
    // transcript not. Admission first fails clean (bounded 180s admission
    // timeout covering workspace restore holds) with the tree untouched, and
    // the order matches the forward rewind (flock before any workspace
    // mutation) in both directions.
    let admission = pinvou3_lib::features::sessions::lock_rewind_admission().map_err(|error| {
        CliError::failed(format!(
            "code checkpoints undo: admission lock failed, aborting before any change: {error:#}"
        ))
    })?;
    let root = canonical_execution_root(&execution);
    let mut root_lock = execution_root_lock(&root, "undo")?;
    let _root_guard = lock_root_for_mutation(&mut root_lock, &root, "undo", session)?;
    let info = resolve_undo_state(&store, &ledger, session)?.ok_or_else(|| {
        CliError::failed(
            "no_undoable_rewind: nothing to undo (no rewind happened, or new turns were created \
             after it)",
        )
    })?;
    let checkpoint_id = info.checkpoint_id.clone();
    let mut deferred_cleanups = Vec::new();
    let restore_result: Result<usize, CliError> = (|| {
        if let Some(checkpoint_id) = checkpoint_id.as_deref() {
            // Slow eviction ref/sweep/gc cleanup is returned deferred and
            // finished after the admission guard drops (also on later errors).
            let (_, cleanup) = checkpoints::restore_checkpoint_preserving_deferred(
                &ledger,
                &execution,
                checkpoint_id,
                &[],
            )
            .map_err(|error| {
                crate::support::store_error("code", "checkpoints undo", checkpoint_id, error)
            })?;
            deferred_cleanups.extend(cleanup);
        }
        // Transcript restore goes through the locked variant with the guard
        // acquired above — the public variant would re-acquire the same flock
        // and self-timeout. The classification below re-derives the undo state
        // while the guard is still alive: no writer can change the sidecar
        // mid-classification, so the retryable/condition-broken verdict reads a
        // stable record.
        store
            .restore_rewound_turns_locked(session, &admission)
            .map_err(|error| {
                let detail = format!("{error:#}");
                // The store fails *non-retryably* when the transcript changed
                // after the rewind (new turns produced, turn content edited,
                // or the bound checkpoint vanished). Retrying cannot succeed
                // and would steer the user wrong, so mirror the GUI's
                // condition_broken classification (app/commands/checkpoints.rs
                // undo_last_rewind): report that the record was NOT left
                // consumable-by-retry and the truncated messages remain in the
                // rewind backup for manual handling.
                //
                // The discriminator is the re-derived undo state, never the
                // store's message text (the GUI's `detail.contains("不可反悔")`
                // breaks the moment the store's copy changes; an arbitrary
                // rewording must not reclassify an IO failure as non-retryable
                // or vice versa). `resolve_undo_state` re-validates exactly
                // the preconditions the store guards — kept turn count,
                // truncated revision, and the bound PreRestore checkpoint — so
                // `Ok(None)` on the retry means the precondition genuinely no
                // longer holds; `Ok(Some(_))` means the state is still
                // undoable and the failure is something else (IO etc.), which
                // leaves the record unconsumed and retryable. Every other
                // failure falls to the retryable branch, matching the GUI.
                let condition_broken =
                    matches!(resolve_undo_state(&store, &ledger, session), Ok(None));
                undo_restore_failure(condition_broken, session, checkpoint_id.as_deref(), &detail)
            })
    })();
    // Release the broad admission flock BEFORE the slow external git ref
    // cleanup; finish the deferred list on both success and error.
    drop(admission);
    for cleanup in deferred_cleanups {
        cleanup.finish();
    }
    let restored_messages = restore_result?;
    let value = serde_json::json!({
        "session": session,
        "restoredMessages": restored_messages,
        "restoredCheckpoint": checkpoint_id,
        "info": info.to_json(),
    });
    let human = format!(
        "undid rewind of {session}: restored {restored_messages} messages{}",
        checkpoint_id
            .as_deref()
            .map(|id| format!(" and code to rollback point {id}"))
            .unwrap_or_default(),
    );
    Ok(success(render(output, human, &value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExitCode;

    /// Round-52 review: an unknown `--model-slot` slot used to parse fine
    /// and then be silently dropped — the add gate only checks that the
    /// REQUIRED slots are present, so `--model-slot bogus=X` exited 0 and
    /// the binding vanished. The refusal fires at parse and names the valid
    /// set (same source of truth as the gates' `missing` list).
    #[test]
    fn parse_model_slot_pairs_refuses_an_unknown_slot_and_names_the_valid_set() {
        let error =
            parse_model_slot_pairs(&[("--model-slot", "bogus=claude-opus-4")], "providers add")
                .expect_err("an unknown slot must be refused at parse");
        assert_eq!(error.exit_code(), ExitCode::Usage);
        let message = error.to_string();
        assert!(
            message.contains("unknown --model-slot slot 'bogus'"),
            "the refusal must name the offending slot: {message}"
        );
        assert!(
            message.contains("valid slots: opus, sonnet, haiku, fable, subagent"),
            "the refusal must make the slot set discoverable: {message}"
        );

        // The known slots still parse, in argv order.
        let pairs = parse_model_slot_pairs(
            &[("--model-slot", "fable=f3"), ("--model-slot", "opus=o1")],
            "providers update",
        )
        .expect("known slots parse");
        assert_eq!(
            pairs,
            vec![
                ("fable".to_owned(), "f3".to_owned()),
                ("opus".to_owned(), "o1".to_owned()),
            ]
        );
    }

    /// Round-37 review: the constant's doc promises lockstep with the
    /// library clamp the wired consumers use; without a pin the "must stay
    /// in lockstep" claim is unenforced (the sibling constant in
    /// `agent_task.rs` enforces exactly this).
    #[cfg(feature = "product-backend")]
    #[test]
    fn code_run_timeout_cap_matches_library_clamp() {
        assert_eq!(
            CODE_RUN_TIMEOUT_SECS_MAX,
            pinvou_product_backend::MAX_TIMEOUT_SECS
        );
    }

    /// Round-34 P1-2: "rewind to turn N" must refuse when the ledger holds
    /// MULTIPLE same-number Turn snapshots (an interrupted historical
    /// invalidation). The pre-fix first-wins `find` silently selected the
    /// first-created — abandoned-branch — snapshot while the transcript kept
    /// the redone branch, restoring a workspace unrelated to the current
    /// conversation. Missing stays the honest `checkpoint_missing` error.
    #[test]
    fn rewind_plan_refuses_an_ambiguous_duplicate_turn_snapshot() {
        fn turn_meta(id: &str, turn: u32, created_at: i64) -> checkpoints::CheckpointMeta {
            checkpoints::CheckpointMeta {
                id: id.to_string(),
                turn: Some(turn),
                kind: checkpoints::CheckpointKind::Turn,
                label: String::new(),
                commit: format!("commit-{id}"),
                created_at,
            }
        }
        // Single entry: resolves to it (unchanged behavior).
        let plan = resolve_rewind_plan(
            &[
                turn_meta("t1", 1, 10),
                turn_meta("t2", 2, 20),
                turn_meta("t3", 3, 30),
            ],
            2,
        )
        .expect("a single target-turn snapshot resolves");
        assert_eq!(
            plan.id, "t3",
            "rewind to turn 2 restores the turn-3 snapshot"
        );

        // Missing: the stable honest error code.
        let error = resolve_rewind_plan(&[turn_meta("t1", 1, 10)], 1)
            .expect_err("a turn without a snapshot must be refused");
        assert!(error.to_string().contains("checkpoint_missing"), "{error}");

        // Two same-number Turn entries for the target turn: refuse.
        let error = resolve_rewind_plan(
            &[
                turn_meta("t1", 1, 10),
                turn_meta("t2-old", 2, 20),
                turn_meta("t2-new", 2, 30),
            ],
            1,
        )
        .expect_err(
            "duplicate same-number snapshots must refuse (first-wins would restore the \
             abandoned branch)",
        );
        let message = error.to_string();
        assert!(
            message.contains("checkpoint_ambiguous"),
            "the refusal must carry the stable error code: {message}"
        );
        assert_eq!(error.exit_code(), ExitCode::Failed);
    }

    /// PR #1025 review 6585027595 P2 (repeat post-restore failures), CLI
    /// entry point: each failed retry appends another pending binding record
    /// whose fresh PreRestore snapshots the ALREADY-RESTORED tree. The CLI
    /// rewind orchestrator must feed the ledger and the rewind TARGET commit
    /// into every binding resolver so records binding that tree are skipped
    /// and the ORIGINAL binding is carried; the file-local newest-match copy
    /// of the early-refusal lookup must be gone (it would answer P2 and
    /// refuse the carried chain).
    #[test]
    fn rewind_binding_resolvers_receive_the_target_tree_evidence() {
        let source = include_str!("code.rs").replace("\r\n", "\n");
        let start = source
            .find("fn checkpoints_rewind(")
            .expect("checkpoints_rewind must exist");
        let end = source[start..]
            .find("struct UndoState {")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let window_after = |needle: &str| -> String {
            let at = region
                .find(needle)
                .unwrap_or_else(|| panic!("{needle} must stay wired"));
            region[at..at + 420].to_string()
        };
        for needle in [
            "checkpoints::matching_retry_pre_restore_id(",
            "checkpoints::matching_prior_retry_bound_id(",
            "checkpoints::resolve_retry_pre_restore_id(",
        ] {
            let arguments = window_after(needle);
            assert!(
                arguments.contains("&ledger") && arguments.contains("target_commit"),
                "{needle} must receive the ledger root and the rewind target \
                 commit: without them a repeated failure's record binding the \
                 already-restored tree shadows the original binding (P2)"
            );
        }
        // The needle is split so this assertion's own source text does not
        // contain the literal it searches for (include_str! reads the whole
        // file, tests included).
        let local_fn_needle = concat!("fn matching_prior_retry_bound_id", "(");
        assert!(
            !source.contains(local_fn_needle),
            "the file-local newest-match lookup must be gone: it cannot skip \
             records binding the already-restored tree, so the early-refusal \
             check would answer the repeated failure's id and refuse the \
             carried original (P2)"
        );
    }

    #[test]
    fn undo_failure_classification_is_independent_of_the_store_message_text() {
        // The condition_broken branch is selected by the re-derived undo
        // state, never by the store's message. Prove the classification
        // cannot change when the copy does: the two messages below carry
        // identical failure semantics under arbitrarily different text —
        // one phrased as the store's current precondition violation, one
        // reworded beyond recognition (and, in the negative case, phrased
        // exactly like a precondition violation while the state says
        // retryable). Only the branch flag may decide, so the reports must
        // come out the same within each row no matter the wording.
        let condition_changed = "回退后已产生新轮次，不可反悔";
        let reworded = "the operator declined: cannot proceed (totally different copy)";
        for detail in [condition_changed, reworded] {
            let broken = undo_restore_failure(true, "s-1", Some("cp-9"), detail);
            let message = broken.to_string();
            assert!(
                message.contains("code_checkpoints_undo_condition_changed"),
                "condition broken must say so regardless of wording: {message}"
            );
            assert!(
                message.contains("This is not retryable"),
                "condition broken must not invite a retry regardless of wording: {message}"
            );

            let retryable = undo_restore_failure(false, "s-1", Some("cp-9"), detail);
            let message = retryable.to_string();
            assert!(
                !message.contains("condition_changed"),
                "a retryable failure must not be labelled condition_changed: {message}"
            );
            assert!(
                message.contains("can be retried"),
                "a retryable failure must say so regardless of wording: {message}"
            );
        }
    }

    #[test]
    fn strip_login_code_removes_the_exact_value_before_the_heuristic() {
        // A short, non-secret-shaped code survives `redact_secret`'s
        // heuristic; the exact-value strip must take it out of the echoed
        // transcript everywhere it appears, including punctuation-wrapped.
        let transcript = "auth code 'SRCRT-123' received\nok SRCRT-123\n";
        assert_eq!(
            strip_login_code(transcript, Some(" SRCRT-123 ")),
            "auth code '[REDACTED]' received\nok [REDACTED]\n",
            "the value is trimmed like the stdin write before matching"
        );
        // No code flow: the transcript is untouched.
        assert_eq!(
            strip_login_code(transcript, None),
            transcript,
            "a flow without --code must not rewrite the transcript"
        );
        // Degenerate empty code: the strip must not shred the transcript
        // (replace on "" would interleave [REDACTED] between every char).
        assert_eq!(strip_login_code(transcript, Some("   ")), transcript);
    }

    #[test]
    fn codex_version_gate_extracts_the_digit_token_like_the_gui() {
        // Mirror of `runtime::parse_codex_version_output` + `parse_version`:
        // package-prefixed output ("codex-cli 0.146.0", the format the app
        // documents) is accepted; only the digit-headed token counts.
        assert!(version_at_least(
            codex_version_token("codex-cli 0.146.0"),
            "0.144.6"
        ));
        assert!(!version_at_least(
            codex_version_token("codex-cli 0.140.0"),
            "0.144.6"
        ));
        assert!(version_at_least(codex_version_token("0.200.0"), "0.144.6"));
        assert!(version_at_least(codex_version_token("1.0"), "0.144.6"));
        assert!(!version_at_least(codex_version_token("0.14.9"), "0.144.6"));
    }

    #[test]
    fn codex_banner_output_classifies_as_a_failed_probe() {
        // Round-36 review minor: banner-only `--version` output has no
        // digit-headed token, so the token fallback would masquerade it as
        // an installed version and read the row as "version-too-old"; the
        // GUI drops such a candidate as a failed probe instead.
        assert!(matches!(
            classify_codex_probe(VersionProbe::Version("OpenAI Codex".to_owned())),
            VersionProbe::Failed
        ));
        assert!(matches!(
            classify_codex_probe(VersionProbe::Version("codex-cli 0.146.0".to_owned())),
            VersionProbe::Version(_)
        ));
        assert!(matches!(
            classify_codex_probe(VersionProbe::Failed),
            VersionProbe::Failed
        ));
        assert!(matches!(
            classify_codex_probe(VersionProbe::TimedOut),
            VersionProbe::TimedOut
        ));
    }

    #[test]
    fn claude_version_gate_takes_first_bare_semver_token() {
        assert!(claude_version_supported("2.1.163 (Claude Code)", "2.0.0"));
        assert!(!claude_version_supported("1.9.0 (Claude Code)", "2.0.0"));
        assert!(!claude_version_supported(
            "2.1.163-rc (Claude Code)",
            "2.0.0"
        ));
        assert!(!claude_version_supported("", "2.0.0"));
    }

    #[test]
    fn kimi_version_gate_requires_bare_semver_output() {
        assert!(kimi_version_supported("0.31.1", "0.9.0"));
        assert!(!kimi_version_supported("kimi 0.31.1", "0.9.0"));
        assert!(!kimi_version_supported("0.31", "0.9.0"));
    }

    #[test]
    fn kimi_credentials_gate_requires_both_tokens_and_positive_expiry() {
        let valid = r#"{"access_token":"a","refresh_token":"r","expires_at":123}"#;
        assert!(kimi_credentials_valid(valid));
        // Either token missing, corrupted JSON, or a negative timestamp.
        assert!(!kimi_credentials_valid(r#"{"access_token":"a"}"#));
        assert!(!kimi_credentials_valid(
            r#"{"access_token":"a","refresh_token":"r","expires_at":-1}"#
        ));
        assert!(!kimi_credentials_valid("access_token refresh_token"));
    }

    #[test]
    fn kimi_config_gate_mirrors_the_gui_resolution_chain() {
        let config = "\
default_model = \"m2\"

[providers.kimi]
type = \"kimi\"
api_key = \"sk\"

[models.m2]
provider = \"kimi\"
model = \"kimi-k2\"
max_context_size = 1000
";
        // Direct api_key / env api_key / valid OAuth each satisfy the gate.
        assert!(kimi_runtime_config_ready(config, false));
        let with_env = config.replace(
            "type = \"kimi\"",
            "type = \"kimi\"\nenv = { KIMI_API_KEY = \"sk\" }",
        );
        assert!(kimi_runtime_config_ready(&with_env, false));
        let oauth = config.replace(
            "type = \"kimi\"",
            "type = \"kimi\"\n[providers.kimi.oauth]\naccount = \"a\"",
        );
        assert!(kimi_runtime_config_ready(&oauth, true));
        assert!(!kimi_runtime_config_ready(&oauth, false));
        // No provider credential at all: not ready even with valid credentials.
        let no_key = config.replace("api_key = \"sk\"", "api_key = \"\"");
        assert!(!kimi_runtime_config_ready(&no_key, true));
        // Broken chains: unknown default model, unknown provider, bad context.
        assert!(!kimi_runtime_config_ready(
            &config.replace("default_model = \"m2\"", "default_model = \"missing\""),
            false
        ));
        assert!(!kimi_runtime_config_ready(
            &config.replace("provider = \"kimi\"", "provider = \"ghost\""),
            false
        ));
        assert!(!kimi_runtime_config_ready(
            &config.replace("max_context_size = 1000", "max_context_size = 0"),
            false
        ));
    }

    #[test]
    fn translate_import_entry_error_maps_the_two_app_wrappers_and_passes_the_rest_through() {
        // The exact format! shapes the app-side import loop builds
        // (`features/codex_acp/providers/mod.rs::import`) — the entry name
        // and cause are arbitrary (the name is user data, the cause a
        // store/OS chain), so both are variable here.
        let name = "Relay A";
        let cause = "store closed: io error";
        assert_eq!(
            translate_import_entry_error(&format!("保存 {name} 失败: {cause}")),
            format!("failed to save {name}: {cause}")
        );
        assert_eq!(
            translate_import_entry_error(&format!("写入 {name} 密钥失败: {cause}")),
            format!("failed to write the {name} key: {cause}")
        );

        // Anything else passes through unchanged — including an English
        // message, a near-miss wrapper (right prefix, wrong separator), and
        // a failure whose name part is empty.
        let passthrough_cases = [
            "provider_api_key_missing: no stored API key",
            "保存 Relay A 失败(no separator)",
            "写入 密钥失败: nothing",
            "写入 ABC 密钥失败",
            "",
        ];
        for case in passthrough_cases {
            assert_eq!(
                translate_import_entry_error(case),
                case,
                "an unrecognized message must pass through unchanged: {case:?}"
            );
        }
    }
    /// r17 review: the backup admission precheck had no pin on either
    /// orchestrator — deleting the precheck call left the entire suite
    /// green while re-arming the restored-then-refused deadlock it exists
    /// to close (the PR's own r12-M2 gap class). Scoped to the
    /// `checkpoints_rewind` production region so a test-site call cannot
    /// satisfy the pin, and holds the orchestration order: admission must
    /// run before the workspace restore.
    #[test]
    fn rewind_precheck_stays_wired_before_the_restore() {
        let source = include_str!("code.rs");
        let start = source
            .find("fn checkpoints_rewind")
            .expect("checkpoints_rewind must exist");
        let end = source[start..]
            .find("struct UndoState")
            .expect("checkpoints_rewind body end marker");
        let region = &source[start..start + end];
        let precheck = region
            .find("precheck_rewind_truncate_locked(")
            .expect("the backup admission precheck must stay wired in checkpoints_rewind");
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the restore step must stay present");
        assert!(
            precheck < restore,
            "the precheck must run before any workspace restore (orchestration order is the fix)"
        );
    }
    /// limits-audit review P2: the precheck-then-refused race is closed in
    /// the CLI exactly as on the desktop — the cross-process rewind flock is
    /// acquired BEFORE the per-root lock, stale reconciliation, precheck and
    /// held across precheck → deferred tree restore → truncate via the locked
    /// truncate variant. Without the held flock, a competing writer (the
    /// sidecar flock is global; the root lock is per-root) could consume the
    /// budget between the precheck and the authoritative landing inside
    /// truncate, rejecting the rewind AFTER the workspace had already been
    /// restored and before any bound Undo record existed; taking the flock
    /// after the root lock makes an admission waiter hold a root lock. Same
    /// source-scan shape as the pin above; the region is the
    /// `checkpoints_rewind` production body, so test code cannot satisfy it.
    #[test]
    fn rewind_admission_lock_spans_precheck_through_truncate() {
        let source = include_str!("code.rs");
        let start = source
            .find("fn checkpoints_rewind")
            .expect("checkpoints_rewind must exist");
        let end = source[start..]
            .find("struct UndoState")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let flock = region
            .find("pinvou3_lib::features::sessions::lock_rewind_admission(")
            .expect("checkpoints_rewind must take the operation-level admission flock itself");
        let root_lock = region
            .find("execution_root_lock(")
            .expect("the per-root lock must stay wired");
        let root_mutation = region
            .find("lock_root_for_mutation(")
            .expect("the per-root mutation guard must stay wired");
        let reconcile = region
            .find(".rewound_turns_records_under_admission(session)")
            .expect("stale turn snapshot reconciliation must use the locked reader (round-34: the needle matches the call across its rustfmt line break — the receiver sits on its own line, so the previous `store.`-prefixed literal never appears contiguously)");
        let reconcile_call = region
            .find("reconcile_stale_turn_checkpoints_deferred(")
            .expect("the shared stale-turn reconciler must stay wired");
        let precheck = region
            .find("precheck_rewind_truncate_locked(")
            .expect("the backup admission precheck must stay wired");
        let preserve = region
            .find("matching_retry_pre_restore_id(")
            .expect("the pre-restore retry binding decision must stay wired");
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the restore step must stay present");
        let workspace_match = region
            .find("checkpoint_trees_match(")
            .expect("the post-restore workspace tree match evidence must stay wired");
        let resolver = region
            .find("resolve_retry_pre_restore_id(")
            .expect("the retry pre-restore resolver must stay wired");
        let truncate = region
            .find("truncate_to_user_turn_locked(")
            .expect("the truncate must go through the locked variant that receives the held guard");
        let guard_arg = {
            let tail = &region[truncate..];
            truncate
                + tail
                    .find("&admission)")
                    .expect("the locked truncate must receive the held admission guard")
        };
        let invalidate = region
            .find("invalidate_turn_checkpoints_after_deferred(")
            .expect("abandoned-branch invalidation must stay wired");
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        let finish = region
            .find("cleanup.finish()")
            .expect("slow checkpoint ref cleanup must finish outside the admission guard");
        assert!(
            flock < root_lock
                && root_lock < root_mutation
                && root_mutation < reconcile
                && reconcile < reconcile_call
                && reconcile_call < precheck
                && precheck < preserve
                && preserve < restore
                && restore < workspace_match
                && workspace_match < resolver
                && resolver < truncate,
            "admission must precede the root lock, stale reconciliation, precheck, retry binding, restore, and truncate (no workspace mutation may precede admission; an admission waiter must not hold the root lock)"
        );
        assert!(
            guard_arg < drop_guard && truncate < invalidate && invalidate < drop_guard,
            "the admission guard must cover the locked truncate AND the abandoned-branch index invalidation, released only after both"
        );
        assert!(
            drop_guard < finish,
            "slow git ref/gc cleanup must run AFTER the broad admission guard is released (holding it across 120s git subprocesses parks admission waiters)"
        );
        assert!(
            region.contains("deferred_cleanups.extend(restore_cleanup)"),
            "restore's deferred eviction cleanup must be queued for after the admission guard drops"
        );
        assert!(
            region.contains("&loaded.messages"),
            "stale reconciliation must receive the current messages (kept-prefix evidence)"
        );
        assert!(
            region.contains("workspace_matches_target"),
            "the retry resolver must receive the post-restore workspace tree-match evidence"
        );
        assert!(
            region.contains("but retry rollback-point binding failed"),
            "a post-restore retry-binding failure must disclose that the code was already restored (mirroring the truncate-failure wording)"
        );
        // Round-34 P2-5: BOTH post-restore failure arms (the index reread and
        // the retry-binding resolution) must persist the retry binding
        // evidence. Without it, an attempt that restored the workspace and
        // then failed there left no sidecar record — the restore's PreRestore
        // (a snapshot of the ORIGINAL tree) stayed live but unbound, and the
        // retry bound its own fresh PreRestore (the ALREADY-RESTORED tree),
        // making Undo restore the rewound tree instead of the original.
        assert_eq!(
            region.matches("persist_retry_binding_evidence(").count(),
            2,
            "both post-restore failure arms must persist the retry binding evidence (P2-5)"
        );
        let evidence_first = region
            .find("persist_retry_binding_evidence(")
            .expect("the evidence persistence must be present");
        assert!(
            restore < evidence_first,
            "the evidence persistence must sit in the post-restore failure path"
        );
        // The helper itself must route through the store's pending-binding
        // writer (checked at file scope: the helper lives outside the
        // checkpoints_rewind region).
        let helper_start = source
            .find("fn persist_retry_binding_evidence(")
            .expect("the shared evidence helper must exist");
        let helper_region = &source[helper_start..helper_start + 1400];
        assert!(
            helper_region.contains("record_pending_rewind_binding("),
            "the evidence must go through the store's pending-binding writer"
        );
        assert!(
            !region.contains("checkpoints::restore_checkpoint("),
            "the CLI rewind must use the deferred restore variant (eviction cleanup must not run inside admission)"
        );
        assert_eq!(
            region.matches("lock_rewind_admission(").count(),
            1,
            "checkpoints_rewind must acquire the admission flock exactly once"
        );
        assert!(
            !region.contains("lock_rewound_turns_file("),
            "CLI rewind must use the 180s operation admission lock, not the 10s sidecar RMW lock"
        );
        assert!(
            !region.contains("truncate_to_user_turn("),
            "the CLI rewind must not call the self-locking public truncate (it would re-acquire the held flock = self-timeout)"
        );
    }
    /// limits-audit review P2 (undo direction, CLI mirror of the desktop
    /// `undo_admission_lock_spans_the_precheck_through_both_restores` pin):
    /// `checkpoints undo` used to restore the working tree first and only
    /// then enter `restore_rewound_turns`, which acquires the backup locks
    /// and the cross-process flock inside — a peer rewind on a different
    /// execution root could park the undo for the bounded wait after the
    /// tree was already restored, then fail there (tree restored, transcript
    /// not). The pin holds the fixed order in the `checkpoints_undo`
    /// production region: admission flock → root lock → undoability precheck
    /// → deferred tree restore → locked transcript restore, guard released
    /// after that restore, deferred cleanup finished after release, and the
    /// self-locking public restore variant must stay gone.
    #[test]
    fn undo_admission_lock_spans_the_precheck_through_both_restores() {
        let source = include_str!("code.rs");
        let start = source
            .find("fn checkpoints_undo")
            .expect("checkpoints_undo must exist");
        let end = source[start..]
            .find("#[cfg(test)]")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let flock = region
            .find("pinvou3_lib::features::sessions::lock_rewind_admission(")
            .expect("checkpoints_undo must take the operation-level admission flock itself");
        let root_lock = region
            .find("execution_root_lock(")
            .expect("the per-root lock must stay wired");
        let root_mutation = region
            .find("lock_root_for_mutation(")
            .expect("the per-root mutation guard must stay wired");
        let precheck = region
            .find("resolve_undo_state(&store, &ledger, session)")
            .expect("the undoability precheck must stay wired");
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the working-tree restore step must stay present");
        let transcript_restore = region
            .find("restore_rewound_turns_locked(")
            .expect("the transcript restore must go through the locked variant that receives the held guard");
        let guard_arg = {
            let tail = &region[transcript_restore..];
            transcript_restore
                + tail
                    .find("&admission)")
                    .expect("the locked restore must receive the held admission guard")
        };
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        let finish = region
            .find("cleanup.finish()")
            .expect("slow checkpoint ref cleanup must finish outside the admission guard");
        assert!(
            flock < root_lock
                && root_lock < root_mutation
                && root_mutation < precheck
                && precheck < restore
                && restore < transcript_restore,
            "admission must precede the root lock, precheck, and both restores (no workspace mutation may precede admission; an admission waiter must not hold the root lock)"
        );
        assert!(
            guard_arg < drop_guard && transcript_restore < drop_guard && drop_guard < finish,
            "the admission guard must be released only AFTER the transcript restore returns, and deferred cleanup must finish after release"
        );
        assert!(
            !region.contains("checkpoints::restore_checkpoint("),
            "the CLI undo must use the deferred restore variant (eviction cleanup must not run inside admission)"
        );
        assert_eq!(
            region.matches("lock_rewind_admission(").count(),
            1,
            "checkpoints_undo must acquire the admission flock exactly once"
        );
        assert!(
            !region.contains("lock_rewound_turns_file("),
            "CLI undo must use the 180s operation admission lock, not the 10s sidecar RMW lock"
        );
        assert!(
            !region.contains("restore_rewound_turns("),
            "the CLI undo must not call the self-locking public restore (it would re-acquire the held flock = self-timeout)"
        );
    }

    /// The CLI undoability probe runs while admission is held, so it must use
    /// the caller-holds-lock reader (a corrupt/oversized sidecar would
    /// otherwise self-conflict in TryLockAndRecheck and read as absent).
    #[test]
    fn undo_probe_uses_the_locked_reader_under_admission() {
        let source = include_str!("code.rs");
        let start = source
            .find("fn resolve_undo_state(")
            .expect("resolve_undo_state must exist");
        let end = source[start..]
            .find("fn undo_restore_failure(")
            .expect("resolve_undo_state body end marker");
        let region = &source[start..start + end];
        assert!(
            region.contains("latest_rewound_turns_record_under_admission(session)"),
            "undo probe must use the caller-holds-lock reader"
        );
        assert!(
            !region.contains("latest_rewound_turns_record(session)"),
            "undo probe must not use the unlocked reader (self-conflicts while admission is held)"
        );
    }
}
