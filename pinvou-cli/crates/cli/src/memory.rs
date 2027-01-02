//! `memory` family: GUI-parity surface over `pinvou3_lib::features::memory`,
//! mapped one-to-one onto the GUI commands in
//! `pinvou3-app/src-tauri/src/app/commands/memory.rs`.
//!
//! Every subcommand except `memory organize` is pure storage and calls the
//! feature io layer directly (no host boot). `memory organize` boots the
//! windowless product host via `pinvou3_lib::headless_bridge::
//! run_windowless_host` (the same bootstrap `run_with_product_backend` wraps)
//! and calls `organize_memory_with_llm` exactly like the GUI command and the
//! scheduled memory-organize executor: it needs a display (xvfb on headless
//! Linux) and a configured, active model.
//!
//! Known deviation from the GUI bridge resolution: the GUI prefers
//! `pool.fresh_bridge_for(active_session)` (session-bound model plus runtime
//! credential preparation), but that method is `pub(crate)` to `pinvou3_lib`,
//! so the CLI always organizes with the shared pool bridge refreshed from the
//! current global prefs — the GUI's own no-active-session fallback.
//!
//! Cross-process caveat: `memory add`/`update`/`delete`/`pending`/`organize`
//! rewrite stores a live GUI may be writing at the same time. The feature
//! layer serializes its writes behind a process-local mutex
//! (`features/memory/io.rs` `write_lock`) that a separate CLI process cannot
//! see, so the last writer wins and the desktop app's newest changes can be
//! lost — avoid memory mutations while the desktop app is actively writing
//! memory (same caveat as the `sessions` family header).
//!
//! Snapshot rewrite caveat: `memory overview` and `memory organize` refresh
//! `snapshot.md` through the feature layer with `runtime: None` (a one-shot
//! CLI never owns the desktop app's active session — see the overview
//! command), so the rewritten document carries no `runtime` section. Running
//! either command concurrently while the desktop app has an active session
//! temporarily drops that section from `snapshot.md` until the app next
//! refreshes it; avoid `overview`/`organize` while the app is displaying
//! memory for a live session. Because `overview` otherwise reads like a
//! read-only command, it discloses the rewrite at the point of action — on
//! stderr and on its own output (`snapshot_rewritten_without_runtime` in
//! JSON) — so a caller polling it in a loop cannot degrade the app's snapshot
//! silently.
//!
//! Replace-per-topic note: `memory add preference` and `memory add
//! work-context` do not append. Both stores are organized into topic buckets
//! and the write deletes the bucket's previous item, and the CLI adds without
//! a topic, so every add replaces the previous CLI add's item.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pinvou3_lib::features::memory as feature;
use pinvou3_lib::features::memory::{
    MemorySuggestion, MemoryTextPatch, ORGANIZE_LOCK_BUSY, PendingIgnoreOutcome, PreferenceFile,
    RecentWorkItem, TimedMemoryItem, WorkContextFile,
};

use crate::support::{self, render, require_yes, success};
use crate::{CliError, CliOutcome, OutputMode};

const MEMORY_USAGE: &str = "usage: pinvou memory <overview|profile|list|add|update|delete|\
archive|pending|organize|organize-history>\n\
note: adding to preferences/work-context replaces the previous item in that topic bucket";

/// Disclosure for the snapshot rewrites `memory overview` and `memory
/// organize` perform. Both commands read like storage operations but rewrite
/// the shared `snapshot.md`, and with `runtime: None` they drop the runtime
/// section the desktop app wrote for its active session (see the module
/// header). A caller polling either command in a loop must not degrade the
/// app's snapshot silently, so the rewrite is reported on the command's own
/// output as well as on stderr.
///
/// Single-sourced so the two disclosures cannot drift apart; `lane` is the
/// command's self-description ("overview", "organize pass"). The organize
/// site converged onto this template (it previously read "the runtime
/// section"/"restores it"); no contract test pins that variant, while the
/// pinned `rewrote snapshot.md without` substring survives in both.
fn snapshot_rewrite_note(lane: &str) -> String {
    format!(
        "Note: this {lane} rewrote snapshot.md without its runtime section (a one-shot \
         CLI owns no active session); the desktop app restores that section on its \
         next refresh"
    )
}

/// Stores addressable by `memory list|update|delete`. Hyphenated values are
/// canonical, the GUI's underscore spellings are accepted as aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryStore {
    Preferences,
    WorkContext,
    CurrentFocus,
    RecentActivity,
    RecentWork,
    Pending,
    Never,
}

impl MemoryStore {
    fn parse_value(value: &str) -> Result<Self, CliError> {
        match value {
            "preferences" => Ok(Self::Preferences),
            "work-context" | "work_context" => Ok(Self::WorkContext),
            "current-focus" | "current_focus" => Ok(Self::CurrentFocus),
            "recent-activity" | "recent_activity" => Ok(Self::RecentActivity),
            "recent-work" | "recent_work" => Ok(Self::RecentWork),
            "pending" => Ok(Self::Pending),
            "never" => Ok(Self::Never),
            other => Err(CliError::usage(format!(
                "unknown memory store '{other}' (valid: preferences, work-context, \
current-focus, recent-activity, recent-work, pending, never)"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Preferences => "preferences",
            Self::WorkContext => "work_context",
            Self::CurrentFocus => "current_focus",
            Self::RecentActivity => "recent_activity",
            Self::RecentWork => "recent_work",
            Self::Pending => "pending",
            Self::Never => "never",
        }
    }

    /// The canonical hyphenated spelling for HUMAN-facing lines (the
    /// `memory list` header, the `Updated …`/`Deleted …` echoes): `as_str`
    /// is the storage/JSON form, and echoing it back read like an internal
    /// field name the user never typed. JSON keys stay on `as_str`
    /// (canonical for consumers).
    fn canonical_str(self) -> &'static str {
        match self {
            Self::WorkContext => "work-context",
            Self::CurrentFocus => "current-focus",
            Self::RecentActivity => "recent-activity",
            Self::RecentWork => "recent-work",
            other => other.as_str(),
        }
    }

    /// Stores whose items support text update/delete; recent-work only
    /// archives and pending items are resolved through `memory pending`.
    fn supports_content_edit(self) -> bool {
        matches!(
            self,
            Self::Preferences | Self::WorkContext | Self::CurrentFocus | Self::RecentActivity
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddKind {
    Preference,
    WorkContext,
}

impl AddKind {
    fn parse_value(value: &str) -> Result<Self, CliError> {
        match value {
            "preference" => Ok(Self::Preference),
            "work-context" | "work_context" => Ok(Self::WorkContext),
            other => Err(CliError::usage(format!(
                "unknown memory add kind '{other}' (valid: preference, work-context)"
            ))),
        }
    }

    /// The `features::memory` suggestion kind the GUI pipeline uses.
    fn feature_kind(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::WorkContext => "work_context",
        }
    }
}

/// Content comes inline (`--content` or trailing arguments joined) or from a
/// file (`--file`); file reading happens at execute time so `parse` stays pure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddSource {
    Inline(String),
    File(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingAction {
    Confirm,
    Ignore,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryCommand {
    Overview,
    ProfileGet,
    ProfileSet {
        call_name: Option<String>,
        assistant_alias: Option<String>,
    },
    List {
        store: Option<MemoryStore>,
    },
    Add {
        kind: AddKind,
        source: AddSource,
    },
    Update {
        store: MemoryStore,
        id: String,
        content: String,
    },
    Delete {
        store: MemoryStore,
        id: String,
        confirmed: bool,
    },
    Archive {
        id: String,
    },
    Pending {
        action: PendingAction,
        id: String,
        reason: Option<String>,
    },
    Organize {
        confirmed: bool,
    },
    OrganizeHistory,
}

pub fn parse(values: &[String]) -> Result<MemoryCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(MEMORY_USAGE))?;
    match subcommand.as_str() {
        "overview" => {
            support::expect_no_arguments(&values[2..], "memory overview")?;
            Ok(MemoryCommand::Overview)
        }
        "profile" => parse_profile(&values[2..]),
        "list" => parse_list(&values[2..]),
        "add" => parse_add(&values[2..]),
        "update" => parse_update(&values[2..]),
        "delete" => parse_delete(&values[2..]),
        "archive" => {
            let id = values
                .get(2)
                .cloned()
                .ok_or_else(|| CliError::usage("usage: pinvou memory archive <id>"))?;
            support::expect_no_arguments(&values[3..], "memory archive")?;
            Ok(MemoryCommand::Archive { id })
        }
        "pending" => parse_pending(&values[2..]),
        "organize" => {
            // organize rewrites the stores under LLM decisions — a
            // destructive action like `memory delete`, so it opts in the
            // same way.
            let options = parse_options(&values[2..], &[], &["--yes"])?;
            options.ensure_no_positionals("memory organize")?;
            Ok(MemoryCommand::Organize {
                confirmed: options.has_flag("--yes"),
            })
        }
        "organize-history" => {
            support::expect_no_arguments(&values[2..], "memory organize-history")?;
            Ok(MemoryCommand::OrganizeHistory)
        }
        other => Err(CliError::usage(format!(
            "unknown memory command '{other}'; {MEMORY_USAGE}"
        ))),
    }
}

fn parse_profile(values: &[String]) -> Result<MemoryCommand, CliError> {
    let action = values.first().ok_or_else(|| {
        CliError::usage(
            "usage: pinvou memory profile <get|set> [--call-name N] [--assistant-alias A]",
        )
    })?;
    match action.as_str() {
        "get" => {
            support::expect_no_arguments(&values[1..], "memory profile get")?;
            Ok(MemoryCommand::ProfileGet)
        }
        "set" => {
            let options = parse_options(&values[1..], &["--call-name", "--assistant-alias"], &[])?;
            // `profile set --call-name X junk` must not write X and drop
            // `junk`: the stray token is almost always a name the caller
            // forgot to quote, so writing the truncated half silently is the
            // worst outcome available.
            options.ensure_no_positionals("memory profile set")?;
            let call_name = options.value("--call-name");
            let assistant_alias = options.value("--assistant-alias");
            if call_name.is_none() && assistant_alias.is_none() {
                return Err(CliError::usage(
                    "memory profile set requires --call-name and/or --assistant-alias",
                ));
            }
            // Round-52 review: a whitespace-only label is not the empty case
            // `parse_options` refuses — `"   "` passes that guard — and the
            // execute-level wipe guard deliberately does not cover it (it
            // classifies labels the store's NORMALIZER would empty, and
            // short-circuits on blank input), so `profile set --call-name
            // "   "` reached the patch and wiped the stored field with exit
            // 0. Blank is argv-class like empty: refuse here, and keep
            // clearing a stored field a desktop-app action.
            for (flag, value) in [
                ("--call-name", &call_name),
                ("--assistant-alias", &assistant_alias),
            ] {
                if value.is_some_and(|label| label.trim().is_empty()) {
                    return Err(CliError::usage(format!(
                        "{flag} requires a non-blank value; clearing a stored field is a \
                         desktop-app action"
                    )));
                }
            }
            Ok(MemoryCommand::ProfileSet {
                call_name: call_name.map(str::to_owned),
                assistant_alias: assistant_alias.map(str::to_owned),
            })
        }
        other => Err(CliError::usage(format!(
            "unknown memory profile action '{other}' (valid: get, set)"
        ))),
    }
}

fn parse_list(values: &[String]) -> Result<MemoryCommand, CliError> {
    let options = parse_options(values, &["--store"], &[])?;
    // `memory list preferences` is the spelling a user reaches for before
    // discovering `--store`; dropping the token made it print all six stores
    // and exit 0, so the command answered a question nobody asked instead of
    // naming the option.
    options.ensure_no_positionals("memory list")?;
    let store = options
        .value("--store")
        .map(MemoryStore::parse_value)
        .transpose()?;
    Ok(MemoryCommand::List { store })
}

fn parse_add(values: &[String]) -> Result<MemoryCommand, CliError> {
    let kind = values.first().ok_or_else(|| {
        CliError::usage("usage: pinvou memory add <preference|work-context> --content S")
    })?;
    let kind = AddKind::parse_value(kind)?;
    let options = parse_options(&values[1..], &["--content", "--file"], &[])?;
    let inline = options.value("--content");
    let file = options.value("--file");
    let source = match (inline, file) {
        (Some(_), Some(_)) => {
            return Err(CliError::usage(
                "memory add accepts one of --content or --file",
            ));
        }
        (Some(content), None) => {
            if !options.positional.is_empty() {
                return Err(CliError::usage(
                    "memory add --content does not take positional arguments",
                ));
            }
            AddSource::Inline(content.to_owned())
        }
        (None, Some(path)) => {
            // Same guard as the `--content` branch above: with `--file` the
            // trailing words are not the content, so storing the file and
            // discarding `extra words` would silently answer a different
            // command than the one that was typed.
            options.ensure_no_positionals("memory add --file")?;
            AddSource::File(PathBuf::from(path))
        }
        (None, None) => {
            if options.positional.is_empty() {
                return Err(CliError::usage(
                    "memory add requires --content S, --file PATH, or content arguments",
                ));
            }
            AddSource::Inline(options.positional.join(" "))
        }
    };
    Ok(MemoryCommand::Add { kind, source })
}

fn parse_update(values: &[String]) -> Result<MemoryCommand, CliError> {
    let store = values
        .first()
        .ok_or_else(|| CliError::usage("usage: pinvou memory update <store> <id> --content S"))?;
    let store = parse_editable_store(store, "update")?;
    let id = values
        .get(1)
        .cloned()
        .ok_or_else(|| CliError::usage("memory update requires <store> <id>"))?;
    let options = parse_options(&values[2..], &["--content"], &[])?;
    options.ensure_no_positionals("memory update")?;
    let content = options
        .value("--content")
        .ok_or_else(|| CliError::usage("memory update requires --content S"))?
        .to_owned();
    Ok(MemoryCommand::Update { store, id, content })
}

fn parse_delete(values: &[String]) -> Result<MemoryCommand, CliError> {
    let store = values
        .first()
        .ok_or_else(|| CliError::usage("usage: pinvou memory delete <store> <id> --yes"))?;
    let store = parse_editable_store(store, "delete")?;
    let id = values
        .get(1)
        .cloned()
        .ok_or_else(|| CliError::usage("memory delete requires <store> <id>"))?;
    let options = parse_options(&values[2..], &[], &["--yes"])?;
    options.ensure_no_positionals("memory delete")?;
    Ok(MemoryCommand::Delete {
        store,
        id,
        confirmed: options.has_flag("--yes"),
    })
}

fn parse_pending(values: &[String]) -> Result<MemoryCommand, CliError> {
    let action = values.first().ok_or_else(|| {
        CliError::usage("usage: pinvou memory pending <confirm|ignore|never> <id> [--reason R]")
    })?;
    let action = match action.as_str() {
        "confirm" => PendingAction::Confirm,
        "ignore" => PendingAction::Ignore,
        "never" => PendingAction::Never,
        other => {
            return Err(CliError::usage(format!(
                "unknown memory pending action '{other}' (valid: confirm, ignore, never)"
            )));
        }
    };
    let id = values
        .get(1)
        .cloned()
        .ok_or_else(|| CliError::usage("memory pending requires <id>"))?;
    // Round-48 review: `--reason` records the justification on the
    // destructive `never` decision; confirm/ignore never read it, and the
    // family's own doctrine (the stray-positional refusal below) treats "a
    // decision recorded without the justification the caller typed" as the
    // worst outcome — silently accepting and dropping the flag is the same
    // loss, so reject it at parse like every other option-shaped mistake.
    let allowed_flags: &[&str] = if matches!(action, PendingAction::Never) {
        &["--reason"]
    } else {
        &[]
    };
    let options = parse_options(&values[2..], allowed_flags, &[])?;
    // `pending never ID my reason` (the `--reason` flag forgotten) used to
    // resolve the candidate with an EMPTY reason and drop the words — a
    // destructive decision recorded without the justification the caller
    // typed, so the stray tokens are a usage error here too.
    options.ensure_no_positionals("memory pending")?;
    Ok(MemoryCommand::Pending {
        action,
        id,
        reason: options.value("--reason").map(str::to_owned),
    })
}

/// `update`/`delete` only apply to stores with per-item content editing;
/// recent-work is archive-only and pending items are resolved, both rejected
/// at parse time with the supported alternative.
fn parse_editable_store(value: &str, action: &str) -> Result<MemoryStore, CliError> {
    let store = MemoryStore::parse_value(value)?;
    if store.supports_content_edit() {
        return Ok(store);
    }
    match store {
        MemoryStore::RecentWork => Err(CliError::usage(format!(
            "memory {action} does not support store 'recent-work'; recent work is \
archive-only: pinvou memory archive <id>"
        ))),
        MemoryStore::Pending => Err(CliError::usage(format!(
            "memory {action} does not support store 'pending'; resolve pending items: \
pinvou memory pending confirm|ignore|never <id>"
        ))),
        MemoryStore::Never => Err(CliError::usage(format!(
            "memory {action} does not support store 'never'; entries are listed via \
'memory list --store never' and re-shaped by 'memory organize', not edited per item"
        ))),
        _ => unreachable!("editable stores are filtered above"),
    }
}

/// Trailing-option parser in the style of the benchmark family: valued
/// `--name value` pairs (each at most once), bare flags, and positional
/// arguments; unknown options are rejected.
struct ParsedOptions {
    valued: Vec<(String, String)>,
    flags: Vec<String>,
    positional: Vec<String>,
}

impl ParsedOptions {
    /// Option-only commands must not silently drop stray tokens.
    fn ensure_no_positionals(&self, usage: &str) -> Result<(), CliError> {
        if self.positional.is_empty() {
            Ok(())
        } else {
            Err(CliError::usage(format!(
                "{usage} takes no positional arguments (got {})",
                self.positional.join(" ")
            )))
        }
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.valued
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    }

    fn has_flag(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }
}

fn parse_options(
    values: &[String],
    allowed_valued: &[&str],
    allowed_flags: &[&str],
) -> Result<ParsedOptions, CliError> {
    let mut options = ParsedOptions {
        valued: Vec::new(),
        flags: Vec::new(),
        positional: Vec::new(),
    };
    let mut index = 0;
    while index < values.len() {
        let token = values[index].as_str();
        if token.starts_with("--") {
            if allowed_flags.contains(&token) {
                // Duplicate boolean flags are a usage error here for the same
                // reason they are in `support::parse_family_flags`: repeating
                // a flag almost always means the command line was assembled
                // wrongly (a script appending `--yes` to an argv that already
                // had one), and for a destructive family that silently
                // accepting it would be the difference between refusing and
                // deleting. Without this check `memory delete X --yes --yes`
                // succeeded while `models remove X --yes --yes` exited 2,
                // which made the "duplicate flags are rejected" contract a
                // per-family accident instead of a rule.
                if options.has_flag(token) {
                    return Err(CliError::usage(format!("duplicate option {token}")));
                }
                options.flags.push(token.to_owned());
                index += 1;
                continue;
            }
            if allowed_valued.contains(&token) {
                let value = values
                    .get(index + 1)
                    .ok_or_else(|| CliError::usage(format!("{token} requires a value")))?
                    .clone();
                // An empty value is rejected alongside a flag-looking one:
                // `--store ""` or `--topic ""` is a missing value that the
                // shell expanded from an unset variable, not a request to
                // address the empty-named item. Letting it through handed the
                // store a blank id/topic to resolve, which is either a
                // confusing host failure or — worse — a match on whatever the
                // store normalizes the empty string to. Mirrors the
                // `value.is_empty()` guard in `support::parse_family_flags`.
                if value.is_empty() || value.starts_with("--") {
                    return Err(CliError::usage(format!("{token} requires a value")));
                }
                if options.value(token).is_some() {
                    return Err(CliError::usage(format!("duplicate option {token}")));
                }
                options.valued.push((token.to_owned(), value));
                index += 2;
                continue;
            }
            return Err(CliError::usage(format!(
                "unknown option '{token}' for pinvou memory"
            )));
        }
        options.positional.push(token.to_owned());
        index += 1;
    }
    Ok(options)
}

pub fn execute(command: MemoryCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    match command {
        MemoryCommand::Overview => overview(output),
        MemoryCommand::ProfileGet => profile_get(output),
        MemoryCommand::ProfileSet {
            call_name,
            assistant_alias,
        } => profile_set(call_name, assistant_alias, output),
        MemoryCommand::List { store } => list(store, output),
        MemoryCommand::Add { kind, source } => add(kind, source, output),
        MemoryCommand::Update { store, id, content } => update(store, &id, &content, output),
        MemoryCommand::Delete {
            store,
            id,
            confirmed,
        } => delete(store, &id, confirmed, output),
        MemoryCommand::Archive { id } => archive(&id, output),
        MemoryCommand::Pending { action, id, reason } => pending(action, &id, reason, output),
        MemoryCommand::Organize { confirmed } => {
            require_yes(confirmed)?;
            organize(output)
        }
        MemoryCommand::OrganizeHistory => organize_history(output),
    }
}

fn feature_error(action: &str, error: std::io::Error) -> CliError {
    CliError::failed(format!("memory_{action}_failed: {error}"))
}

fn not_found(store: MemoryStore, id: &str) -> CliError {
    CliError::failed(format!("{}_not_found: {id}", store.as_str()))
}

/// The shared defence-in-depth refusal of the two per-item edit lanes
/// (`update`/`delete`) for the stores without per-item content editing:
/// `parse_editable_store` already refuses them at parse time, so the argv
/// route never lands here, but the matches must stay exhaustive and a
/// handled refusal beats a panic for any in-process caller that constructs
/// the command directly.
fn unsupported_edit_store(action: &str, store: MemoryStore) -> CliError {
    CliError::usage(format!(
        "memory {action} does not support store '{}' (valid: preferences, \
work-context, current-focus, recent-activity)",
        store.canonical_str()
    ))
}

/// The eight authoritative memory sources loaded through the shared
/// per-source diagnostics, plus the warning list and the per-source
/// availability map: the single loading path behind `overview` and the
/// post-organize snapshot refresh, so the two cannot drift apart (the GUI
/// keeps the same helper: `load_memory_sources`).
struct LoadedMemorySources {
    profile: feature::MemoryProfile,
    preferences: Vec<feature::PreferenceFile>,
    work_context: Vec<feature::WorkContextFile>,
    current_focus: Vec<feature::TimedMemoryItem>,
    recent_activity: Vec<feature::TimedMemoryItem>,
    recent_work: Vec<feature::RecentWorkItem>,
    pending: Vec<feature::PendingMemoryItem>,
    never: Vec<feature::NeverMemoryItem>,
    warnings: Vec<serde_json::Value>,
    sources: BTreeMap<String, serde_json::Value>,
}

fn load_memory_sources() -> LoadedMemorySources {
    let mut warnings = Vec::new();
    let mut sources = BTreeMap::new();
    let profile = loaded_source(
        "profile",
        feature::load_profile(),
        &mut warnings,
        &mut sources,
    );
    let preferences = loaded_topic_source(
        "preferences",
        feature::list_preferences_with_cleanup(),
        &mut warnings,
        &mut sources,
    );
    let work_context = loaded_topic_source(
        "work_context",
        feature::load_work_context_with_cleanup(),
        &mut warnings,
        &mut sources,
    );
    let current_focus = loaded_source(
        "current_focus",
        feature::load_current_focus(),
        &mut warnings,
        &mut sources,
    );
    let recent_activity = loaded_source(
        "recent_activity",
        feature::load_recent_activity(),
        &mut warnings,
        &mut sources,
    );
    let recent_work = loaded_source(
        "recent_work",
        feature::load_recent_work(),
        &mut warnings,
        &mut sources,
    );
    let pending = loaded_source(
        "pending",
        feature::load_pending_memory(),
        &mut warnings,
        &mut sources,
    );
    let never = loaded_source(
        "never",
        feature::load_never_memory(),
        &mut warnings,
        &mut sources,
    );
    LoadedMemorySources {
        profile,
        preferences,
        work_context,
        current_focus,
        recent_activity,
        recent_work,
        pending,
        never,
        warnings,
        sources,
    }
}

/// The outcome of one snapshot.md refresh attempt
/// ([`refresh_snapshot_document`]): either the document was really
/// rewritten, or the attempt carries its diagnostic
/// (`snapshot_refresh_deferred` / `snapshot_refresh_failed` plus the detail)
/// for the caller to map onto its own output channel.
enum SnapshotRefreshOutcome {
    Rewritten(PathBuf),
    Reported { code: &'static str, detail: String },
}

/// One snapshot.md refresh attempt — the flow `overview` and the
/// post-organize refresh implemented line for line (the GUI keeps the same
/// helper shape behind both surfaces): the same all-sources-available gate
/// (a partial read must not wipe that category from the document, so the
/// refresh is deferred when any source is unavailable) and the same write
/// with `runtime: None` (see the runtime source note in `overview` — a
/// one-shot CLI process has no active session to render a prompt for, which
/// is exactly what the GUI passes when none is open).
///
/// Disclosure at the point of action: the rewrite drops the runtime section
/// the desktop app wrote for its active session. The behaviour is deliberate
/// (see the module header), yet a caller polling `overview` in a loop would
/// otherwise keep degrading the app's snapshot with nothing anywhere saying
/// so — the shared stderr note therefore fires here, byte-identically for
/// both lanes, and both lanes also report the rewrite on their own output
/// channel, because stderr is exactly what such a loop discards. The
/// non-rewrite outcomes come back as
/// [`SnapshotRefreshOutcome::Reported`]; `deferred_detail_suffix` extends
/// the deferred detail so each lane keeps its exact current wording
/// (`""` for overview, `" after organize"` for the organize pass).
fn refresh_snapshot_document(
    loaded: &LoadedMemorySources,
    deferred_detail_suffix: &str,
) -> SnapshotRefreshOutcome {
    if !loaded.sources.values().all(available) {
        return SnapshotRefreshOutcome::Reported {
            code: "snapshot_refresh_deferred",
            detail: format!(
                "memory sources unavailable; snapshot refresh deferred{deferred_detail_suffix}"
            ),
        };
    }
    match feature::write_memory_snapshot_document(
        &loaded.profile,
        &loaded.preferences,
        &loaded.work_context,
        &loaded.current_focus,
        &loaded.recent_activity,
        &loaded.recent_work,
        &loaded.pending,
        &loaded.never,
        None,
    ) {
        Ok(path) => {
            note!(
                "[memory] snapshot_rewritten_without_runtime snapshot: {} was rewritten \
without the runtime section (a one-shot CLI owns no active session); the desktop app restores \
it on its next refresh",
                path.display()
            );
            SnapshotRefreshOutcome::Rewritten(path)
        }
        Err(error) => SnapshotRefreshOutcome::Reported {
            code: "snapshot_refresh_failed",
            detail: format!("write memory snapshot: {error}"),
        },
    }
}

fn overview(output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    // The shared refresh core reads the loaded sources map for its
    // availability gate; borrow it first, destructure it below.
    let loaded = load_memory_sources();
    let refresh = refresh_snapshot_document(&loaded, "");
    let LoadedMemorySources {
        profile,
        preferences,
        work_context,
        current_focus,
        recent_activity,
        recent_work,
        pending,
        never,
        mut warnings,
        mut sources,
    } = loaded;
    // Runtime prompt: the GUI overview renders the ACTIVE session's cached
    // runtime memory, but `SessionStore::active_id()` is process-local state —
    // a one-shot CLI process never owns the desktop app's active session — so
    // the previous `boot() + active_id()` resolution here was a dead branch
    // and "Runtime" was always "none". Keep the GUI's own no-active-session
    // arm: the runtime source reports available, nothing is rendered, and the
    // snapshot document below is written without a runtime section. The key
    // stays in the JSON as an always-null value so the shape is stable.
    mark_source(&mut sources, "runtime", true, None);
    // Same gate as the GUI overview: refresh snapshot.md only when every
    // authoritative source is available, otherwise defer (a partial read must
    // not wipe that category from the snapshot document). Applied inside the
    // shared refresh core; overview maps the outcome onto its
    // warnings/sources payload.
    let mut snapshot_failed = false;
    let snapshot_path = match refresh {
        SnapshotRefreshOutcome::Rewritten(path) => {
            mark_source(&mut sources, "snapshot", true, None);
            path.display().to_string()
        }
        SnapshotRefreshOutcome::Reported { code, detail } => {
            push_warning(&mut warnings, code, "snapshot", detail);
            mark_source(&mut sources, "snapshot", false, Some(code));
            if code == "snapshot_refresh_failed" {
                snapshot_failed = true;
            }
            String::new()
        }
    };
    let mut lines = vec![
        format!(
            // Collapsed like every other user-data cell: the identity
            // fields are user-reachable with control characters (clean_text
            // only splits on whitespace), and a bidi override here reorders
            // the overview the user reads. JSON stays verbatim.
            "Profile: call_name={} assistant_alias={}",
            one_line(&profile.identity.call_name),
            one_line(&profile.identity.assistant_alias),
        ),
        format!("Preferences: {}", preferences.len()),
        format!("Work context: {}", work_context.len()),
        format!("Current focus: {}", current_focus.len()),
        format!("Recent activity: {}", recent_activity.len()),
        format!("Recent work: {}", recent_work.len()),
        format!("Pending: {}", pending.len()),
        format!("Never: {}", never.len()),
    ];
    // Always "none": the runtime prompt belongs to the desktop app's active
    // session, which a one-shot CLI process cannot render (see the runtime
    // source note above).
    lines.push("Runtime: none".to_owned());
    lines.push(format!(
        "Snapshot: {}",
        if !snapshot_path.is_empty() {
            &snapshot_path
        } else if snapshot_failed {
            "(failed)"
        } else {
            "(deferred)"
        }
    ));
    // Only when the document was really rewritten (a deferred or failed
    // refresh changed nothing). Deliberately not a `warnings` entry: nothing
    // failed and nothing was deferred, and that array feeds the
    // source-availability diagnostics a consumer branches on.
    let snapshot_rewritten = !snapshot_path.is_empty();
    if snapshot_rewritten {
        lines.push(snapshot_rewrite_note("overview"));
    }
    append_warning_lines(&mut lines, &warnings);
    let value = serde_json::json!({
        "profile": serde_json::to_value(&profile).unwrap_or_default(),
        "preferences": serde_json::to_value(&preferences).unwrap_or_default(),
        "work_context": serde_json::to_value(&work_context).unwrap_or_default(),
        "current_focus": serde_json::to_value(&current_focus).unwrap_or_default(),
        "recent_activity": serde_json::to_value(&recent_activity).unwrap_or_default(),
        "recent_work": serde_json::to_value(&recent_work).unwrap_or_default(),
        "pending": serde_json::to_value(&pending).unwrap_or_default(),
        "never": serde_json::to_value(&never).unwrap_or_default(),
        // Kept as an always-null key so the overview JSON shape stays stable;
        // a one-shot CLI process never renders a runtime prompt (see the
        // runtime source note above).
        "runtime": serde_json::Value::Null,
        "snapshot_path": snapshot_path,
        // True whenever this run really rewrote the document: the same
        // disclosure as the human note above, in the shape a script can test.
        "snapshot_rewritten_without_runtime": snapshot_rewritten,
        "warnings": warnings,
        "sources": sources,
    });
    Ok(success(render(output, lines.join("\n"), &value)))
}

fn profile_get(output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let profile = feature::load_profile().map_err(|error| feature_error("profile_load", error))?;
    // Same collapse discipline as the list rows: identity cells are
    // user-reachable with control characters; JSON stays verbatim.
    let human = format!(
        "call_name: {}\nassistant_alias: {}\nlanguage: {}\nupdated_at: {}",
        one_line(&profile.identity.call_name),
        one_line(&profile.identity.assistant_alias),
        // Round-40 review: `language` is user-settable store data the GUI
        // normalization does not fully scrub, so it gets the same row
        // collapse as the identity cells (the row contract must not depend
        // on which cell happened to be machine-made). `updated_at` is
        // RFC3339 the store writes, collapsed for the same consistency.
        one_line(&profile.conventions.language),
        one_line(&profile.updated_at),
    );
    let value = serde_json::to_value(&profile).unwrap_or_default();
    Ok(success(render(output, human, &value)))
}

fn profile_set(
    call_name: Option<String>,
    assistant_alias: Option<String>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    // Round-40 review: refuse a label the profile normalizer would silently
    // empty BEFORE building the patch. `MemoryProfile::normalize` maps a
    // rejected label (over twelve characters after the punctuation and
    // particle strip, question-shaped, sensitive/task-like) to "" and the
    // update persists it — a misspelled `--call-name "Christian Wolf"`
    // destroyed the stored value with exit 0 and no note on any channel,
    // the exact loss class this family refuses up front everywhere else.
    // The rule runs by value against the store's own normalizer
    // (`profile_label_would_be_wiped`), never a local copy.
    for (topic, value) in [
        ("call_name", &call_name),
        ("assistant_alias", &assistant_alias),
    ] {
        if value
            .as_deref()
            .is_some_and(|label| feature::profile_label_would_be_wiped(label, topic))
        {
            return Err(CliError::failed(format!(
                "memory_profile_label_rejected: the {} label does not survive the profile \
                 normalization (at most twelve characters after the punctuation/particle \
                 strip, no question shapes, not task-like); nothing was written — supply a \
                 shorter label (clearing a stored field stays a desktop-app action)",
                topic
            )));
        }
    }
    // r5 review: a STORED wipe-shaped label (hand-edited profile.json, or
    // data written before these guards) is emptied by `normalize` on the
    // write-back even when this patch only touches another field. A patch
    // that sets the label itself was already judged above by the same rule,
    // so only the untouched-field shape needs the stored check. Read errors
    // fall through to update_profile's own error path.
    if let Ok(stored) = feature::stored_wipe_shaped_identity_labels() {
        for topic in stored {
            let patch_sets_label = match topic {
                "call_name" => call_name.is_some(),
                "assistant_alias" => assistant_alias.is_some(),
                _ => true,
            };
            if !patch_sets_label {
                return Err(CliError::failed(format!(
                    "memory_profile_label_rejected: the stored {} label does not survive \
                     the profile normalization and would be silently emptied by this \
                     update; nothing was written — supply a shorter label, fix the \
                     stored value by hand, or clear the field from the desktop app",
                    topic
                )));
            }
        }
    }
    let patch = feature::ProfilePatch {
        call_name,
        assistant_alias,
        language: None,
        doc_standard: None,
        number_usage: None,
        style_notes: None,
    };
    let profile =
        feature::update_profile(patch).map_err(|error| feature_error("profile_update", error))?;
    // Same collapse discipline as the list rows and `profile get`: identity
    // cells are user-reachable with control characters, and this is persisted
    // store data (post-`normalize()`), not just the argv echo.
    let human = format!(
        "call_name: {}\nassistant_alias: {}",
        one_line(&profile.identity.call_name),
        one_line(&profile.identity.assistant_alias)
    );
    let value = serde_json::to_value(&profile).unwrap_or_default();
    Ok(success(render(output, human, &value)))
}

fn list(store: Option<MemoryStore>, output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    match store {
        Some(store) => {
            // Round-45 review: the header count must be the ITEM count — the
            // cleanup warnings render as rows below the items, not as items.
            let (item_lines, warning_lines, value) = load_store_items(store)?;
            // Round-52 review: the header echoes the canonical hyphen
            // spelling the user typed, not `as_str()`'s storage form.
            let mut lines = vec![format!("{} ({})", store.canonical_str(), item_lines.len())];
            lines.extend(item_lines);
            lines.extend(warning_lines);
            Ok(success(render(output, lines.join("\n"), &value)))
        }
        None => {
            // The cleanup warnings the GUI surfaces as
            // `memory_topic_cleanup_required` are part of the read result;
            // dropping them would hide a store the GUI keeps complaining
            // about.
            let preferences = feature::list_preferences_with_cleanup()
                .map_err(|error| feature_error("list", error))?;
            let work_context = feature::load_work_context_with_cleanup()
                .map_err(|error| feature_error("list", error))?;
            let mut cleanup_warnings: Vec<(String, String)> = Vec::new();
            for (topic, warning) in [
                ("preferences", preferences.cleanup_warning.as_ref()),
                ("work_context", work_context.cleanup_warning.as_ref()),
            ] {
                if let Some(detail) = warning {
                    cleanup_warnings.push((topic.to_owned(), detail.clone()));
                }
            }
            let preferences = &preferences.value;
            let work_context = &work_context.value;
            let current_focus =
                feature::load_current_focus().map_err(|error| feature_error("list", error))?;
            let recent_activity =
                feature::load_recent_activity().map_err(|error| feature_error("list", error))?;
            let recent_work =
                feature::load_recent_work().map_err(|error| feature_error("list", error))?;
            let pending =
                feature::load_pending_memory().map_err(|error| feature_error("list", error))?;
            let never =
                feature::load_never_memory().map_err(|error| feature_error("list", error))?;
            let mut lines = Vec::new();
            let mut section = |label: &str, items: Vec<String>| {
                lines.push(format!("{label} ({})", items.len()));
                lines.extend(items);
            };
            section(
                "preferences",
                preferences.iter().map(render_preference).collect(),
            );
            section(
                "work_context",
                work_context.iter().map(render_work_context).collect(),
            );
            section(
                "current_focus",
                current_focus.iter().map(render_timed).collect(),
            );
            section(
                "recent_activity",
                recent_activity.iter().map(render_timed).collect(),
            );
            section(
                "recent_work",
                recent_work.iter().map(render_recent_work).collect(),
            );
            section("never", never.iter().map(render_never).collect());
            section("pending", pending.iter().map(render_pending).collect());
            // Round-40 review: the detail composes filesystem paths, so it
            // goes through the same collapse as every other warning renderer
            // — a control character in an unremovable file's name must not
            // forge a human row.
            let (warning_rows, warning_values) = cleanup_warning_rows(&cleanup_warnings);
            lines.extend(warning_rows);
            let value = serde_json::json!({
                "cleanup_warnings": warning_values,
                "preferences": serde_json::to_value(preferences).unwrap_or_default(),
                "work_context": serde_json::to_value(work_context).unwrap_or_default(),
                "current_focus": serde_json::to_value(&current_focus).unwrap_or_default(),
                "recent_activity": serde_json::to_value(&recent_activity).unwrap_or_default(),
                "recent_work": serde_json::to_value(&recent_work).unwrap_or_default(),
                "pending": serde_json::to_value(&pending).unwrap_or_default(),
                "never": serde_json::to_value(&never).unwrap_or_default(),
            });
            Ok(success(render(output, lines.join("\n"), &value)))
        }
    }
}

/// The preferences/work-context arms of [`load_store_items`] — 18-line
/// near-copies, single-sourced here: the only two stores whose read carries a
/// cleanup sweep, so their envelope gains one `memory_topic_cleanup_required`
/// `(topic, detail)` warning when the sweep reported one; the JSON DTO array
/// and the envelope shape are the caller's (`load_store_items` folds both
/// into the same `{items, cleanup_warnings}` envelope as the plain stores).
/// `(rendered rows, JSON DTO array, cleanup warnings)` for one store arm.
type TopicArmRender = (Vec<String>, serde_json::Value, Vec<(String, String)>);

fn cleanup_topic_items<T>(
    topic: &str,
    read: std::io::Result<feature::TopicRead<T>>,
    render: impl Fn(&T) -> (Vec<String>, serde_json::Value),
) -> Result<TopicArmRender, CliError> {
    let read = read.map_err(|error| feature_error("list", error))?;
    let (lines, value) = render(&read.value);
    let warnings = read
        .cleanup_warning
        .map(|detail| vec![(topic.to_owned(), detail)])
        .unwrap_or_default();
    Ok((lines, value, warnings))
}

/// The five plain-store arms of [`load_store_items`] (current-focus,
/// recent-activity, recent-work, pending, never) — the same read-render
/// shape as [`cleanup_topic_items`] minus the cleanup sweep: the read's io
/// error maps through `feature_error("list", ..)`, and the envelope carries
/// an empty warning vec. The render closure owns the JSON half because this
/// crate has no direct `serde` dependency (`serde_json` does not re-export
/// `Serialize`), so the serialize call must see the concrete item type.
fn plain_store_items<T>(
    read: std::io::Result<Vec<T>>,
    render: impl Fn(&[T]) -> (Vec<String>, serde_json::Value),
) -> Result<TopicArmRender, CliError> {
    let items = read.map_err(|error| feature_error("list", error))?;
    let (lines, value) = render(&items);
    Ok((lines, value, Vec::new()))
}

/// The cleanup-warning rendering pair shared by the aggregate `memory list`
/// arm and the [`load_store_items`] tail: one collapsed human row per
/// `(topic, detail)` warning — the detail composes filesystem paths, so it
/// goes through the same collapse as every other warning renderer — plus the
/// `cleanup_warnings` JSON array of `{topic, code, detail}` objects the DTO
/// envelopes embed.
fn cleanup_warning_rows(cleanup_warnings: &[(String, String)]) -> (Vec<String>, serde_json::Value) {
    let lines = cleanup_warnings
        .iter()
        .map(|(topic, detail)| {
            format!(
                "warning: memory_topic_cleanup_required ({topic}): {}",
                crate::support::collapse_control_characters(detail)
            )
        })
        .collect();
    let values = cleanup_warnings
        .iter()
        .map(|(topic, detail)| {
            serde_json::json!({
                "topic": topic,
                "code": "memory_topic_cleanup_required",
                "detail": detail,
            })
        })
        .collect::<Vec<_>>();
    (lines, serde_json::Value::Array(values))
}

/// Loads one store for `memory list --store`, returning the human item lines,
/// the human warning rows (kept SEPARATE so the caller's `(N)` header counts
/// items only — round-45 review), and the JSON DTO array mirroring the GUI
/// shapes.
///
/// Every store returns the same `{items, cleanup_warnings}` envelope so a
/// `--output json` consumer never has to branch on the shape per store;
/// stores without a cleanup sweep report an empty `cleanup_warnings` array.
fn load_store_items(
    store: MemoryStore,
) -> Result<(Vec<String>, Vec<String>, serde_json::Value), CliError> {
    let (items, value, cleanup_warnings) = match store {
        MemoryStore::Preferences => cleanup_topic_items(
            "preferences",
            feature::list_preferences_with_cleanup(),
            |value| {
                (
                    value.iter().map(render_preference).collect(),
                    serde_json::to_value(value).unwrap_or_default(),
                )
            },
        )?,
        MemoryStore::WorkContext => cleanup_topic_items(
            "work_context",
            feature::load_work_context_with_cleanup(),
            |value| {
                (
                    value.iter().map(render_work_context).collect(),
                    serde_json::to_value(value).unwrap_or_default(),
                )
            },
        )?,
        MemoryStore::CurrentFocus => plain_store_items(feature::load_current_focus(), |items| {
            (
                items.iter().map(render_timed).collect(),
                serde_json::to_value(items).unwrap_or_default(),
            )
        })?,
        MemoryStore::RecentActivity => {
            plain_store_items(feature::load_recent_activity(), |items| {
                (
                    items.iter().map(render_timed).collect(),
                    serde_json::to_value(items).unwrap_or_default(),
                )
            })?
        }
        MemoryStore::RecentWork => plain_store_items(feature::load_recent_work(), |items| {
            (
                items.iter().map(render_recent_work).collect(),
                serde_json::to_value(items).unwrap_or_default(),
            )
        })?,
        MemoryStore::Pending => plain_store_items(feature::load_pending_memory(), |items| {
            (
                items.iter().map(render_pending).collect(),
                serde_json::to_value(items).unwrap_or_default(),
            )
        })?,
        // Round-39 review: `memory pending never` writes this store while
        // only `memory overview` read it back — the aggregate list gains
        // the same visibility (patterns + reasons are the user's own
        // bookkeeping, not secret state).
        MemoryStore::Never => plain_store_items(feature::load_never_memory(), |items| {
            (
                items.iter().map(render_never).collect(),
                serde_json::to_value(items).unwrap_or_default(),
            )
        })?,
    };
    // Round-40 review: the aggregate `memory list` prints these warnings in
    // BOTH modes, while the per-store lane carried them in JSON only — a
    // human `memory list --store preferences` saw nothing about the store
    // the GUI keeps warning about (the module comment below the aggregate
    // arm states why they must not be dropped at all). Same collapsed
    // warning row, same shape. Round-45 review: the rows come back in their
    // own vec so the caller's header counts items only.
    let (warning_lines, warning_values) = cleanup_warning_rows(&cleanup_warnings);
    Ok((
        items,
        warning_lines,
        serde_json::json!({
            "items": value,
            "cleanup_warnings": warning_values,
        }),
    ))
}

/// Character cap the `memory add` pipeline actually applies, for BOTH kinds.
///
/// `memory add` never writes a store directly: it enqueues a candidate and
/// immediately confirms it, and the FIRST normalization on that route is
/// `pending_item_from_suggestion`'s `clean_text(&suggestion.content, 120)`
/// (`features/memory/io.rs`), whose tail is a hard `.chars().take(120)`. The
/// per-store caps downstream — `PREFERENCE_TEXT_MAX_CHARS` (120) and
/// `WORK_CONTEXT_TEXT_MAX_CHARS` (160) — are applied to a string that is
/// already at most 120 characters, so the work-context store's nominal 160
/// can never bind on this path: input of 121..=160 characters loses its tail
/// in the pending queue before the work-context writer ever sees it.
///
/// Warning against the store cap (160) instead of the cap that is really
/// applied is what made the loss silent, so this constant is deliberately the
/// pending-queue cap rather than either store constant. It is now derived
/// from the feature layer's `PENDING_CONTENT_MAX_CHARS` (formerly an unnamed
/// literal in `pending_item_from_suggestion`; re-exported once the CLI lanes
/// needed to name it), so a cap change moves both surfaces together;
/// `PREFERENCE_TEXT_MAX_CHARS` — which happens to share the value — still
/// describes a different, later stage (round-45 review remark kept for that
/// distinction).
/// `memory_add_work_context_over_the_cap_reports_the_truncation` pins the
/// value against the feature layer's observable behavior — it asserts the
/// stored length against the store itself.
const ADD_PIPELINE_TEXT_MAX_CHARS: usize = feature::PENDING_CONTENT_MAX_CHARS;

/// The never-store reason cap: `never_pending_memory` stores
/// `clean_text(reason, NEVER_REASON_MAX_CHARS)`. Derived from the feature
/// layer's re-export (formerly a hand-mirrored plain literal pinned by
/// `pending_never_reason_over_the_cap_discloses_the_truncation`).
const NEVER_REASON_CAP_CHARS: usize = feature::NEVER_REASON_MAX_CHARS;

/// The stderr half of the truncation disclosure shared by `memory add` and
/// `memory update`, emitted at measurement time — before the store write — so
/// even a command that fails later has already named the loss. One formatter
/// for both lanes so the wording cannot drift.
fn note_truncation(lane: &str, submitted_chars: usize, cap_chars: usize, cap_clause: &str) {
    // Round-37 review: "was truncated" claimed a loss before the command
    // could even store anything — a later failure left stderr asserting a
    // truncation that never happened. State the cap outcome instead; the
    // success-path output channels still report the stored result.
    crate::note!(
        "memory {lane}: content is {submitted_chars} characters and exceeds the \
         {cap_chars}-character cap {cap_clause}; the tail would be truncated to the cap"
    );
}

/// The output half of the same disclosure, appended after the command
/// succeeded: stderr notes vanish into `2>/dev/null` and are invisible to a
/// JSON consumer, so a truncating add or update also reports the loss on the
/// command's own output channel — the item IS stored, just shortened, but
/// neither a human nor a script can miss it. Fields: `truncated`,
/// `submitted_characters`, `stored_characters`, top-level like every other
/// item field.
fn disclose_truncation(
    value: &mut serde_json::Value,
    human: &mut String,
    submitted_chars: usize,
    stored_chars: usize,
    cap_chars: usize,
    cap_clause: &str,
) {
    if let Some(object) = value.as_object_mut() {
        object.insert("truncated".to_owned(), serde_json::json!(true));
        object.insert(
            "submitted_characters".to_owned(),
            serde_json::json!(submitted_chars),
        );
        object.insert(
            "stored_characters".to_owned(),
            serde_json::json!(stored_chars),
        );
    }
    // Round-42 review: not "only the first N characters" — when the
    // submission also carries a 请记住-style prefix, the writer strips it
    // BEFORE capping, so the stored text is not a prefix of the submission
    // and the prefix claim was false in the combined case. State the counts
    // without the substring claim; both single-cause lanes stay accurate.
    human.push_str(&format!(
        "\nNote: the submitted {submitted_chars} characters exceed the \
         {cap_chars}-character cap {cap_clause}; {stored_chars} of the \
         submitted characters were stored (after the prefix strip, when one \
         applied, the stored text need not be a leading substring)"
    ));
}

/// The one formatter for the normalization disclosure, shared by the stderr
/// note ([`note_normalization`]) and the output-channel note
/// ([`disclose_normalization`]) so the wording cannot drift. `committed`
/// selects the tense: the update lane notes at MEASUREMENT time (the write
/// has not run yet) and must not assert characters a subsequent not-found
/// refusal never stored — the same prospective wording the truncation note
/// adopted in the round-37 review; the add lane fires after the write and
/// states the fact.
fn normalization_clause(submitted_chars: usize, stored_chars: usize, committed: bool) -> String {
    if committed {
        format!(
            "the content was normalized before storing (a 请记住-style prefix and \
             outer punctuation are stripped); {stored_chars} of {submitted_chars} characters stored"
        )
    } else {
        format!(
            "the content will be normalized before storing (a 请记住-style prefix and \
             outer punctuation are stripped); {stored_chars} of {submitted_chars} characters would be stored"
        )
    }
}

/// The stderr half of the normalization disclosure (`update` lane only): the
/// writer rewrote the text (请记住-style prefix and outer punctuation
/// stripped) without any cap being involved. Worded against the same
/// misreading the truncation note guards — a script or human comparing the
/// submitted text to the stored item must not conclude content was lost.
fn note_normalization(lane: &str, submitted_chars: usize, stored_chars: usize, committed: bool) {
    crate::note!(
        "memory {lane}: {}",
        normalization_clause(submitted_chars, stored_chars, committed)
    );
}

/// The output half of the normalization disclosure, same shape and reasoning
/// as [`disclose_truncation`]: `normalized` plus the character counts, so a
/// JSON consumer sees the rewrite without reading a `truncated: true` that
/// would be false.
fn disclose_normalization(
    value: &mut serde_json::Value,
    human: &mut String,
    submitted_chars: usize,
    stored_chars: usize,
) {
    if let Some(object) = value.as_object_mut() {
        object.insert("normalized".to_owned(), serde_json::json!(true));
        object.insert(
            "submitted_characters".to_owned(),
            serde_json::json!(submitted_chars),
        );
        object.insert(
            "stored_characters".to_owned(),
            serde_json::json!(stored_chars),
        );
    }
    human.push_str(&format!(
        "\nNote: {}",
        normalization_clause(submitted_chars, stored_chars, true)
    ));
}

/// The exact text `memory add` will store for `content`, derived from the
/// ORIGINAL user input by replaying the feature pipeline stage by stage.
///
/// Stage 1 is the pending queue's `clean_text(content, 120)`; stage 2 is the
/// target store's own normalization — verbatim for preferences
/// (`write_preference_unlocked` stores `item.content` as-is) and
/// `clean_candidate_sentence` for work context (`upsert_work_context_unlocked`
/// strips 请记住-style prefixes and outer punctuation).
///
/// Anchoring the post-write verification on this instead of on the enqueue
/// result is the point: `enqueue_memory_candidate` does not always return the
/// caller's own text. Its dedupe branch matches an existing *pending* row on
/// a LOWERCASED content key and returns that row unchanged, so a re-add that
/// differs only in case gets the earlier row's casing written to the store.
/// Verifying against that returned value compares the store with itself and
/// passes no matter what was lost; verifying against the user's input
/// detects it.
fn expected_stored_text(kind: AddKind, content: &str) -> String {
    let enqueued = feature::clean_text(content, ADD_PIPELINE_TEXT_MAX_CHARS);
    match kind {
        AddKind::Preference => enqueued,
        AddKind::WorkContext => {
            feature::clean_candidate_sentence(&enqueued, feature::WORK_CONTEXT_TEXT_MAX_CHARS)
        }
    }
}

/// The pending-row topic this add would identify as its own, per kind.
///
/// `pending_item_from_suggestion` normalizes topics ONLY for preference-kind
/// suggestions (`features/memory/io.rs`: `if kind == "preference" { topic =
/// normalize_preference_topic(&topic) }`), and the CLI adds without a topic,
/// so the two kinds land on different row topics. The preference value names
/// the feature layer's `DEFAULT_PREFERENCE_TOPIC` re-export (formerly a
/// documented literal pinned by `memory add`'s own contract — a drift failed
/// every ordinary add in the divergence check, which is what
/// `memory_add_still_confirms_when_every_field_matches_this_adds_own_
/// candidate` turns into a red test); the work-context empty string has no
/// feature-side constant to name and stays a literal.
fn expected_pending_topic(kind: AddKind) -> &'static str {
    match kind {
        // `normalize_preference_topic` (features/memory/types.rs) maps the
        // empty suggestion topic onto the default preference bucket.
        AddKind::Preference => feature::DEFAULT_PREFERENCE_TOPIC,
        // No topic normalization for work context at the pending stage: the
        // row an add of this kind calls its own carries the topic verbatim,
        // which for a topic-less CLI add is the empty string. (The store-side
        // `upsert_work_context_memory` maps the empty topic onto
        // "task_pattern" only later, at the confirm.)
        AddKind::WorkContext => "",
    }
}

/// Error for an enqueue that handed back a pending row which is not this
/// add's own candidate, or `None` when the row matches this invocation on
/// every identifying field.
///
/// Round-18 fix: the check used to compare only the text body, so a pending
/// GUI candidate whose text matched but whose topic (or kind) differed was
/// treated as "the same candidate" and confirmed — approving someone else's
/// data and writing through their entry. The comparison now covers every
/// identifying field of a candidate, each in the form that field carries in
/// the pending row.
///
/// Text (as before): `enqueue_memory_candidate` does not always queue what it
/// was handed. Its dedupe branch matches an existing *pending* row on a
/// LOWERCASED content key and returns that row with its own `content` intact
/// (only topic/source/updated_at are touched); confirming the id it returns
/// would approve a candidate the user has not reviewed yet AND write that
/// row's wording into the topic bucket. Topic and kind (round-18): the same
/// dedupe branch matches on the kind plus a case-insensitive content key and
/// IGNORES the topic, so a foreign-topic candidate whose text matches
/// case-insensitively was handed back with its own topic/kind untouched —
/// fields the prior check never looked at.
///
/// On any mismatch the add fails before `confirm_pending_memory` runs: the
/// pending row's STATUS and CONTENT are untouched and nothing is confirmed
/// or materialized (what the remediation below promises). The queue FILE
/// itself can still be rewritten by the dedupe branch's idempotent
/// bookkeeping (an `updated_at` bump, empty topic/source backfill) — a
/// rewrite, not a semantic change, and the divergence refusal is unaffected.
fn diverged_candidate(
    kind: AddKind,
    pending_id: &str,
    pending: &feature::PendingMemoryItem,
    expected: &str,
) -> Option<CliError> {
    let diverge = |field: &str, own: &str, foreign: &str| {
        Some(CliError::failed(format!(
            "memory_add_not_materialized: the candidate pipeline reused the existing \
             pending entry {pending_id}, whose {field} {foreign:?} differs from this add's \
             own {own:?}; nothing was confirmed and no store was written — resolve that \
             entry first (`pinvou memory pending confirm|ignore|never {pending_id}`), \
             then retry this add"
        )))
    };
    if pending.topic != expected_pending_topic(kind) {
        return diverge("topic", expected_pending_topic(kind), &pending.topic);
    }
    // The pending stage's `pending_item_from_suggestion` runs
    // `normalize_pending_kind(clean_text(&suggestion.kind, 20))` on the
    // SUGGESTION kind; both CLI kinds ("preference", "work_context") are
    // recognized there unchanged, so `feature_kind` IS the row kind — no
    // mirror, no drift (the old `expected_pending_kind` accessor existed only
    // so this check read symmetrically next to `expected_pending_topic`).
    if pending.kind != kind.feature_kind() {
        return diverge("kind", kind.feature_kind(), &pending.kind);
    }
    let actually_stored = expected_stored_text(kind, &pending.content);
    if actually_stored == *expected {
        return None;
    }
    Some(CliError::failed(format!(
        "memory_add_not_materialized: the candidate pipeline reused the existing pending entry \
         {pending_id}, whose content {actually_stored:?} would be stored instead of the \
         submitted {expected:?} (the two match case-insensitively); nothing was confirmed and \
         no store was written — resolve that entry first (`pinvou memory pending \
         confirm|ignore|never {pending_id}`), then retry this add"
    )))
}

/// Round-45 review: the runtime memory block is delimited by
/// `<pinvou_user_memory>` markers (`features/memory/render.rs`), so text
/// carrying the marker substring could forge or prematurely close that
/// boundary inside the model-visible block — an injection channel. Every
/// CLI lane that writes user-authored text into a store the block renders
/// (preferences, work-context, both timed stores) refuses such content
/// before any state change — `add`, `update`, and (round-49 review) `pending
/// confirm`, because the pending queue is fed by the GUI's own ungated add
/// path: a candidate row can carry marker text that only the confirm would
/// materialize into a rendered store. The GUI's own add path does not gate
/// markers (pre-existing); the CLI refuses the injection vector on the
/// scriptable lane. `memory pending never --reason` is deliberately NOT
/// gated: the never store does not render into the block (render.rs reads
/// preferences/work_context/current_focus/recent_activity/recent_work only).
fn refuse_memory_block_marker(lane: &str, content: &str) -> Result<(), CliError> {
    if feature::contains_memory_block_marker(content) {
        return Err(CliError::failed(format!(
            "memory_marker_refused: {lane} content contains a <pinvou_user_memory> block \
             marker that could forge the runtime memory boundary; remove it and retry"
        )));
    }
    Ok(())
}

/// Adds a memory item through the same pipeline the GUI uses: enqueue the
/// candidate into `_pending.jsonl` and immediately confirm it so the item is
/// materialized into its authoritative store.
fn add(kind: AddKind, source: AddSource, output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let (content, file_path) = match source {
        AddSource::Inline(content) => (content, None),
        AddSource::File(path) => {
            // Round-43 review: join the gated-file-read rule this PR applies
            // everywhere else user-pointed file content enters a model
            // context (voice postprocess, feedback submit, files ingest,
            // agent run --attach): canonicalize (symlink-accurate), then the
            // sensitive-path refusal. Memory content is rendered into the
            // organize prompt verbatim, so a scripted
            // `--file ~/.aws/credentials` would otherwise store the secret
            // head into a store later LLM calls consume. The CANONICAL path
            // is what was policy-checked, so it is also what gets read.
            let canonical = support::gate_canonical_path(
                &path,
                "memory add",
                "content file",
                "memory add",
                "content file",
            )?;
            (
                support::read_text_file_capped(
                    &canonical,
                    64 * 1024,
                    "memory_content_file_unreadable",
                )?,
                Some(path),
            )
        }
    };
    if content.trim().is_empty() {
        return match file_path {
            // An empty inline value is argv-decidable: the documented
            // usage-class exception ("empty `--content` in `memory`").
            None => Err(CliError::usage("memory add requires non-empty content")),
            // Whether the body is empty depends on the file the command was
            // pointed at, and the crate's exit-class rule puts everything
            // content-dependent on the host-failure side — the same
            // classification the personas sibling applies to its
            // `--file`/`--stdin` empty body.
            Some(path) => Err(CliError::failed(format!(
                // Round-40 review: same read lane, same code convention —
                // every other failure of this lane codes as
                // `memory_content_file_unreadable`; the empty-body refusal
                // was the one unclassifiable exit-1 for a script matching
                // `^memory_[a-z_]+:`.
                "memory_content_file_empty: the file {} holds no non-whitespace content",
                path.display()
            ))),
        };
    }
    // Round-45 review: fail before any state change — an add always lands in
    // a store the runtime block renders (preference or work-context), so
    // marker text must never reach the pending queue either.
    refuse_memory_block_marker("add", &content)?;
    // Fail before any state change: preference-shaped profile text (the
    // feature heuristic `looks_like_profile_preference_text`, Chinese-only
    // needles) is intentionally NOT materialized by the confirm path —
    // `write_preference_unlocked` silently skips it because it belongs to the
    // memory profile, not the preference store — yet confirm still marks the
    // candidate confirmed. Enqueueing anyway would strand a
    // confirmed-but-never-stored pending entry and only fail afterwards, so
    // reject up front with the same message the post-write verification
    // produces, leaving the pending store untouched. The heuristic cleans the
    // text the same way the pending write does, so this probe is exact.
    if kind == AddKind::Preference && feature::looks_like_profile_preference_text(&content) {
        return Err(CliError::failed(
            "memory_add_not_materialized: preference content belongs to the \
memory profile instead",
        ));
    }
    // The text the feature pipeline will really store, predicted from the
    // original input. Computed once and reused for the pre-flight probe, the
    // truncation report and the post-write verification, so those three can
    // never disagree about what "stored" means.
    let expected = expected_stored_text(kind, &content);
    // Same fail-before-state-change discipline for work-context: content the
    // confirm path's sentence cleanup empties ("记住。") would pass the
    // enqueue gates, then fail inside the work-context write with the
    // pending entry already stranded. Reject up front, mirroring the
    // preference probe above. The probe replays the full pipeline (pending
    // truncation first, then the sentence cleanup) rather than cleaning the
    // raw input, so it matches the writer exactly.
    if kind == AddKind::WorkContext && expected.trim().is_empty() {
        return Err(CliError::failed(
            "memory_add_not_materialized: work-context content is empty after \
normalization (task-like or punctuation-only text is not stored)",
        ));
    }
    // Truncation is decided by whether the whitespace-collapsed input still
    // fits the cap the pipeline applies — NOT by `content.chars().count()` on
    // the raw string, which over-reports for input padded with newlines or
    // runs of spaces that normalization removes before the cap is reached.
    //
    // The cap is `ADD_PIPELINE_TEXT_MAX_CHARS` for both kinds: warning
    // work-context input against the work-context store's 160 was the bug —
    // 121..=160 characters are truncated by the pending queue at 120 and the
    // warning never fired, so the tail vanished silently and the post-write
    // check (which compared against the already-truncated echo) still passed.
    let collapsed = feature::clean_text(&content, usize::MAX);
    // Measured once and reused by every disclosure below, so the reported
    // count cannot drift between the stderr note and the output channel.
    let collapsed_chars = collapsed.chars().count();
    let truncated = collapsed_chars > ADD_PIPELINE_TEXT_MAX_CHARS;
    if truncated {
        note_truncation(
            "add",
            collapsed_chars,
            ADD_PIPELINE_TEXT_MAX_CHARS,
            "applied when the candidate is queued",
        );
    }
    // The preference and work-context stores are replace-per-topic: a new
    // item lands in a fixed topic bucket (the CLI adds without a topic, so
    // every add targets the same bucket) and the write deletes that bucket's
    // previous item. Bucket ids are topic-derived, so the replacement keeps
    // the old id for the new text — detection must compare (id, text)
    // entries. The replace semantics are correct feature behavior, but they
    // must not present as append-only: what this add removed is reported in
    // the output below.
    let existing = store_entries(kind).map_err(|error| feature_error("add", error))?;
    let suggestion = MemorySuggestion {
        kind: kind.feature_kind().to_owned(),
        topic: String::new(),
        content,
        source: "cli".to_owned(),
    };
    let pending = feature::enqueue_memory_candidate(suggestion)
        .map_err(|error| feature_error("add", error))?;
    // The enqueue can hand back a row this invocation did not create: its
    // dedupe branch matches an EXISTING pending row on a kind plus
    // lowercased content key and returns that row with its own fields
    // intact. Confirming that id has two real side effects behind what ends
    // up being a FAILED command — it approves a candidate the user never
    // reviewed and writes the other row's wording into ITS topic bucket
    // (round-18: a foreign-topic candidate with the same text was adopted
    // and confirmed through, deleting that bucket's previous item) — so the
    // divergence is caught here, before `confirm_pending_memory` runs:
    // the pending row's status and content stay untouched (the dedupe
    // branch's bookkeeping rewrite can still bump `updated_at` — a
    // no-op semantically) and neither store is written.
    //
    // The comparison replays the pipeline over the returned row's fields, so
    // a row that IS derivable from this caller's input still passes: an add
    // whose text was merely truncated at ADD_PIPELINE_TEXT_MAX_CHARS predicts
    // the same `expected` and proceeds to report its truncation below.
    if let Some(error) = diverged_candidate(kind, &pending.id, &pending, &expected) {
        return Err(error);
    }
    feature::confirm_pending_memory(&pending.id)
        .map_err(|error| feature_error("add", error))?
        .ok_or_else(|| {
            CliError::failed("memory_add_failed: pending candidate disappeared before confirm")
        })?;
    // Every lookup below matches on `expected` — derived from the ORIGINAL
    // user input, never from `pending.content`. `pending.content` is the
    // pipeline's own echo of what it decided to keep, so comparing the store
    // against it asks "did the store keep what the store kept?", which is
    // true even when the submitted text was truncated or replaced by a
    // lowercased dedupe match. Matching on the prediction turns both of
    // those into a visible failure instead of a green no-op.
    let (mut human, mut value, replaced) = match kind {
        AddKind::Preference => {
            let items = feature::list_preferences().map_err(|error| feature_error("add", error))?;
            let item = items
                .iter()
                .rev()
                .find(|item| item.text == expected)
                // A pipeline that queued someone else's text is already
                // refused above, so the only remaining way to miss here is a
                // confirm that wrote nothing: the profile-shaped preference
                // skip (whose Chinese-only heuristic the pre-flight probe
                // shares) or a concurrent writer clearing the bucket.
                .ok_or_else(|| {
                    CliError::failed(
                        "memory_add_not_materialized: the confirmed preference was not found \
in the profile (a concurrent writer cleared the bucket, or the content was routed to \
the memory profile instead)",
                    )
                })?;
            let after = items
                .iter()
                .map(|item| (item.id.clone(), item.text.clone()))
                .collect::<Vec<_>>();
            // The success line is terminal output: the id is store-derived
            // (a hand-planted store file can carry control characters in an
            // id), so it goes through the same `one_line` collapse the row
            // renderers apply — the row contract must not depend on which
            // cell happened to be machine-made, and neither may this line.
            // JSON keeps the raw id.
            (
                format!("Remembered preference: {}", one_line(&item.id)),
                serde_json::to_value(item).unwrap_or_default(),
                replaced_entries(&existing, &after),
            )
        }
        AddKind::WorkContext => {
            // `expected` already carries the confirm path's
            // `clean_candidate_sentence` stage (leading 请记住-style prefixes
            // and outer punctuation stripped), so ordinary punctuated input
            // matches instead of false-failing after storing fine.
            let items =
                feature::load_work_context().map_err(|error| feature_error("add", error))?;
            let item = items
                .iter()
                .rev()
                .find(|item| item.text == expected)
                // Divergent pipeline text is refused before the confirm, so
                // reaching here means the confirm ran and the work-context
                // bucket still does not hold the predicted text.
                .ok_or_else(|| {
                    CliError::failed("memory_add_not_materialized: work context was not stored")
                })?;
            let after = items
                .iter()
                .map(|item| (item.id.clone(), item.text.clone()))
                .collect::<Vec<_>>();
            // Same store-derived-id collapse as the preference arm: the
            // success line is terminal output, JSON keeps the raw id.
            (
                format!("Remembered work context: {}", one_line(&item.id)),
                serde_json::to_value(item).unwrap_or_default(),
                replaced_entries(&existing, &after),
            )
        }
    };
    // stderr notes vanish into `2>/dev/null` and are invisible to a JSON
    // consumer, so a truncating add also reports the loss on the command's
    // own output channel: the add still succeeds (the item IS stored, just
    // shortened), but neither a human nor a script can miss it.
    if truncated {
        disclose_truncation(
            &mut value,
            &mut human,
            collapsed_chars,
            expected.chars().count(),
            ADD_PIPELINE_TEXT_MAX_CHARS,
            "applied when the candidate is queued",
        );
    } else if expected != collapsed {
        // In-cap rewrite (a leading 请记住-style prefix or outer punctuation
        // stripped by the confirm path's `clean_candidate_sentence` stage):
        // the same disclosure the update lane carries, so a consumer diffing
        // the submitted text against the stored item cannot conclude content
        // was lost — the exact misreading the update lane's comment says the
        // disclosure exists to prevent. An over-cap add is covered by the
        // truncation branch above (its counts already show the shrink).
        disclose_normalization(
            &mut value,
            &mut human,
            collapsed_chars,
            expected.chars().count(),
        );
        // Round-40 review: the contract requires truncation AND
        // normalization disclosed on stderr AND in the output — the update
        // lane carries both halves (`note_normalization` at its mirror
        // site); the add lane was missing the stderr half, so a
        // stderr-capturing consumer saw an unexplained shrink.
        note_normalization("add", collapsed_chars, expected.chars().count(), true);
    }
    if !replaced.is_empty() {
        if let Some(object) = value.as_object_mut() {
            object.insert("replaced".to_owned(), serde_json::json!(replaced));
        }
        // The replaced ids are store-derived like the success line's id, so
        // each gets the same `one_line` collapse in the human note; the JSON
        // array keeps the raw values.
        let replaced_list = replaced
            .iter()
            .map(|id| one_line(id))
            .collect::<Vec<_>>()
            .join(", ");
        human.push_str(&format!(
            "\nNote: this replaced {} earlier item(s) in the same topic bucket: {}",
            replaced.len(),
            replaced_list
        ));
    }
    Ok(success(render(output, human, &value)))
}

/// (id, text) snapshot of the store an add targets, for replacement
/// detection (ids are topic-derived, so (id, text) identifies a concrete
/// stored entry).
fn store_entries(kind: AddKind) -> Result<Vec<(String, String)>, std::io::Error> {
    let entries = match kind {
        AddKind::Preference => feature::list_preferences()?
            .into_iter()
            .map(|item| (item.id, item.text))
            .collect::<Vec<_>>(),
        AddKind::WorkContext => feature::load_work_context()?
            .into_iter()
            .map(|item| (item.id, item.text))
            .collect::<Vec<_>>(),
    };
    Ok(entries)
}

/// Entries that were present before an add but are gone after it — the
/// replace-per-topic write's collateral, reported by id.
fn replaced_entries(before: &[(String, String)], after: &[(String, String)]) -> Vec<String> {
    before
        .iter()
        .filter(|entry| !after.contains(entry))
        .map(|(id, _)| id.clone())
        .collect()
}

/// The `memory update` truncation measurement, captured before the write: the
/// target store's writer cap plus the submitted-versus-stored character
/// counts, everything the two disclosure channels need.
struct UpdateTruncation {
    cap_chars: usize,
    cap_clause: String,
    submitted_chars: usize,
    /// The WRITER's real input measured against the cap: the post-strip
    /// sentence (`clean_candidate_sentence` with an unlimited cap). The
    /// writer strips before capping, so this — not `submitted_chars` — is
    /// what can actually exceed `cap_chars` (round-37 review).
    post_strip_chars: usize,
    stored_chars: usize,
}

impl UpdateTruncation {
    /// Predicts, from the ORIGINAL `--content`, what the store's writer will
    /// keep. The submitted side is measured whitespace-collapsed — the exact
    /// measurement the add lane warns against, so input padded with newlines
    /// or runs of spaces cannot manufacture a disclosure — and the stored
    /// side is the writer's own `clean_candidate_sentence(text, cap)`, the
    /// same normalization the empty check above replays (there against the
    /// exported work-context constant, which cannot change the emptiness
    /// outcome; here the per-store cap is the whole point).
    ///
    /// The cap is the `clean_candidate_sentence` cap at each store's write
    /// site (`features/memory/io.rs`: `update_preference_unlocked`,
    /// `update_work_context_unlocked`, `update_timed_memory_unlocked`). The
    /// constants are re-exported from `features::memory` (round-41 review),
    /// so the caps are the store's own values instead of documented
    /// literals; the update truncation contract test still reads the stored
    /// length back from the store as the authority. `None` for the stores
    /// `parse_update` refuses: they have no writer, so there is nothing to
    /// predict.
    fn measure(store: MemoryStore, content: &str) -> Option<Self> {
        let cap_chars = match store {
            MemoryStore::Preferences => feature::PREFERENCE_TEXT_MAX_CHARS,
            MemoryStore::WorkContext => feature::WORK_CONTEXT_TEXT_MAX_CHARS,
            // Shared by both timed stores.
            MemoryStore::CurrentFocus | MemoryStore::RecentActivity => {
                feature::TIMED_TEXT_MAX_CHARS
            }
            MemoryStore::RecentWork | MemoryStore::Pending | MemoryStore::Never => return None,
        };
        Some(Self {
            submitted_chars: feature::clean_text(content, usize::MAX).chars().count(),
            cap_clause: format!("applied when the {} item is written", store.as_str()),
            cap_chars,
            post_strip_chars: feature::clean_candidate_sentence(content, usize::MAX)
                .chars()
                .count(),
            stored_chars: feature::clean_candidate_sentence(content, cap_chars)
                .chars()
                .count(),
        })
    }

    /// Cap-gated like the `add` lane (`submitted > cap`): `clean_candidate_sentence`
    /// strips a 请记住-style prefix and outer punctuation BEFORE applying the
    /// cap, so `stored < submitted` alone also fires for ordinary
    /// normalization — an intact, in-cap content that was never tail-truncated
    /// used to be reported as "exceeds the cap; the tail was truncated", all
    /// three claims false. The normalization-only case gets its own honest
    /// disclosure ([`Self::is_normalized`]).
    fn is_truncated(&self) -> bool {
        // Round-37 review: measure the cap against what the writer actually
        // caps — the POST-strip sentence. `submitted` alone crosses the cap
        // whenever a 请记住-style prefix is long enough, and a strip-only
        // crossing stored an intact sentence while this field reported
        // "the tail was truncated" (all three claims false — the same bug
        // shape as the in-cap fix below, one window over).
        self.post_strip_chars > self.cap_chars
    }

    /// Shorter after the writer's normalization while never having exceeded
    /// the cap: nothing was lost, the text was rewritten (prefix/punctuation
    /// stripped) — disclosed as normalization, not truncation.
    fn is_normalized(&self) -> bool {
        !self.is_truncated() && self.stored_chars < self.submitted_chars
    }
}

fn update(
    store: MemoryStore,
    id: &str,
    content: &str,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // Same parse-time gate as `add`: an empty/whitespace body is a usage
    // error, not a host failure (the store rejection would exit 1 with a
    // store-flavored message for a knowable-at-parse-time invalid argument).
    if content.trim().is_empty() {
        return Err(CliError::usage("memory update requires non-empty content"));
    }
    // Round-47 review: validate the sandbox before the pure content probes,
    // mirroring `add` (which validates first) — the truncation/normalization
    // stderr notes used to fire before the misconfigured-home refusal, so a
    // bad PINVOU3_HOME produced content notes followed by an unrelated
    // sandbox error.
    support::sandbox_home()?;
    // Round-45 review: every updatable store renders into the runtime memory
    // block, so marker text is refused before any state change (same gate
    // and code as `add`).
    refuse_memory_block_marker("update", content)?;
    // Same fail-before-the-write classification as `add`: every editable
    // store's writer normalizes the patch text with `clean_candidate_sentence`
    // (preferences, work context and both timed stores all do) and rejects the
    // result when it is empty, so text like "记住。" — a 请记住-style prefix
    // plus punctuation — reached the store and came back as a
    // `memory_update_failed: ...` io error, while the identical input is
    // classified up front by `add`. Predict it here instead so the two
    // commands answer the same input the same way.
    //
    // Which cap is passed cannot change the outcome: `clean_candidate_sentence`
    // truncates AFTER stripping, so a non-empty stripped text stays non-empty
    // for every cap — the work-context constant is passed merely as a
    // representative cap (round-41 review re-exported the store caps, so the
    // CLI could name any of them).
    let normalized =
        feature::clean_candidate_sentence(content, feature::WORK_CONTEXT_TEXT_MAX_CHARS);
    if normalized.is_empty() {
        return Err(CliError::failed(format!(
            "memory_update_not_applied: {} content is empty after normalization \
(prefix-only or punctuation-only text is not stored)",
            store.as_str()
        )));
    }
    // Truncation honesty, the same disclosure `add` performs for the same
    // loss class: every editable store's writer truncates the patch text to
    // its own `clean_candidate_sentence` cap with a hard `chars().take`, so
    // an over-cap `--content` stores fewer characters than submitted and
    // still exits 0 — with nothing anywhere saying so. Predicted before the
    // write, mirroring `add`: the stderr note fires even when the write later
    // fails (an unknown id), and the JSON fields and human note ride the
    // successful output at the bottom of this function.
    let truncation = UpdateTruncation::measure(store, content);
    // Classified once for both disclosure points (the pre-write stderr note
    // here and the post-success output note below): `is_normalized` already
    // implies `!is_truncated`, so at most one of the two is `Some`.
    let over_cap = truncation.as_ref().filter(|t| t.is_truncated());
    let renormalized = truncation.as_ref().filter(|t| t.is_normalized());
    if let Some(truncation) = over_cap {
        note_truncation(
            "update",
            truncation.submitted_chars,
            truncation.cap_chars,
            &truncation.cap_clause,
        );
    } else if let Some(truncation) = renormalized {
        // Round-48 review: fired at measurement time — BEFORE the write — so
        // the wording is prospective (the truncation note's round-37
        // discipline): a subsequent not-found refusal must not leave stderr
        // asserting characters that were never stored.
        note_normalization(
            "update",
            truncation.submitted_chars,
            truncation.stored_chars,
            false,
        );
    }
    let patch = MemoryTextPatch {
        topic: None,
        text: Some(content.to_owned()),
    };
    // The feature layer reports topic-directory cleanup warnings
    // (TopicMutation.cleanup_warning) alongside the write; the GUI surfaces
    // them, so the CLI must not swallow them.
    let (human, value, warning) = match store {
        MemoryStore::Preferences => {
            let event = feature::update_preference(id, patch)
                .map_err(|error| feature_error("update", error))?
                .ok_or_else(|| not_found(store, id))?;
            // Store-derived id into terminal text: the same `one_line`
            // collapse the row renderers apply (JSON keeps the raw id).
            (
                format!("Updated preference: {}", one_line(&event.value.id)),
                serde_json::to_value(&event.value).unwrap_or_default(),
                event.cleanup_warning,
            )
        }
        MemoryStore::WorkContext => {
            let event = feature::update_work_context(id, patch)
                .map_err(|error| feature_error("update", error))?
                .ok_or_else(|| not_found(store, id))?;
            // Same store-derived-id collapse as the preference arm.
            (
                format!("Updated work context: {}", one_line(&event.value.id)),
                serde_json::to_value(&event.value).unwrap_or_default(),
                event.cleanup_warning,
            )
        }
        MemoryStore::CurrentFocus | MemoryStore::RecentActivity => {
            let item = feature::update_timed_memory(store.as_str(), id, patch)
                .map_err(|error| feature_error("update", error))?
                .ok_or_else(|| not_found(store, id))?;
            // Same store-derived-id collapse as the preference arm.
            (
                format!("Updated {}: {}", store.canonical_str(), one_line(&item.id)),
                serde_json::to_value(&item).unwrap_or_default(),
                None,
            )
        }
        // Kept as defence in depth, not as a reachable path: `parse_update`
        // already refuses both stores through `parse_editable_store`, so the
        // CLI argv route never lands here. The match still has to be
        // exhaustive, and the choice is between this usage error and an
        // `unreachable!` panic — an in-process caller that builds
        // `MemoryCommand::Update` directly (a test, a future embedding of
        // `execute`) deserves a refusal it can handle rather than a crash
        // that also loses the report.
        MemoryStore::RecentWork | MemoryStore::Pending | MemoryStore::Never => {
            // Round-50 review: echo the canonical hyphen spelling (the one
            // the valid list in this very message uses), not `as_str()`'s
            // underscore form.
            return Err(unsupported_edit_store("update", store));
        }
    };
    // The warning composes filesystem paths (cleanup failures), so it gets
    // the same collapse as user-data cells before it reaches the terminal.
    let mut human = human;
    let mut value = value;
    if let Some(warning) = warning {
        human.push_str(&format!(
            "\nwarning: {}",
            support::collapse_control_characters(&warning)
        ));
        // Item fields stay top-level with `warning` appended (mirroring
        // `add`): nesting the item under a key only when a warning exists
        // would change the JSON shape exactly when a consumer is least
        // likely to re-check it. `value` is always `to_value` of a DTO
        // struct, so the object arm always matches.
        if let Some(object) = value.as_object_mut() {
            object.insert("warning".to_owned(), serde_json::Value::String(warning));
        }
    }
    // The command succeeded, but "succeeded" can still mean "stored fewer
    // characters than submitted" — the same disclosure `add` appends for its
    // own truncations, on both output channels (the stderr note already fired
    // at measurement time above).
    if let Some(truncation) = over_cap {
        disclose_truncation(
            &mut value,
            &mut human,
            truncation.submitted_chars,
            truncation.stored_chars,
            truncation.cap_chars,
            &truncation.cap_clause,
        );
    } else if let Some(truncation) = renormalized {
        disclose_normalization(
            &mut value,
            &mut human,
            truncation.submitted_chars,
            truncation.stored_chars,
        );
    }
    Ok(success(render(output, human, &value)))
}

fn delete(
    store: MemoryStore,
    id: &str,
    confirmed: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // `--yes` gates first, like every sibling: a misconfigured home must
    // produce the documented exit-2 confirmation refusal, not an exit-1
    // sandbox error, so scripts keying on the refusal class stay stable.
    require_yes(confirmed)?;
    support::sandbox_home()?;
    let changed = match store {
        MemoryStore::Preferences => {
            feature::delete_preference(id).map_err(|error| feature_error("delete", error))?
        }
        MemoryStore::WorkContext => {
            feature::delete_work_context(id).map_err(|error| feature_error("delete", error))?
        }
        MemoryStore::CurrentFocus | MemoryStore::RecentActivity => {
            feature::delete_timed_memory(store.as_str(), id)
                .map_err(|error| feature_error("delete", error))?
        }
        // Defence in depth for the same reason as the `update` arm above:
        // `parse_delete` rejects both stores at parse time, but the match must
        // be exhaustive and a handled refusal beats a panic for any in-process
        // caller that constructs the command directly.
        MemoryStore::RecentWork | MemoryStore::Pending | MemoryStore::Never => {
            // Round-50 review: canonical hyphen spellings (as_str()
            // is the underscore storage form).
            return Err(unsupported_edit_store("delete", store));
        }
    };
    if !changed {
        return Err(not_found(store, id));
    }
    // Round-52 review: the echo uses the canonical hyphen spelling the user
    // typed, not `as_str()`'s storage form (the JSON keys stay canonical).
    let human = format!("Deleted {}: {}", store.canonical_str(), id);
    let value = serde_json::json!({ "store": store.as_str(), "id": id, "deleted": true });
    Ok(success(render(output, human, &value)))
}

fn archive(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let changed =
        feature::archive_recent_work(id).map_err(|error| feature_error("archive", error))?;
    if !changed {
        return Err(not_found(MemoryStore::RecentWork, id));
    }
    let human = format!("Archived recent work: {id}");
    let value = serde_json::json!({ "id": id, "archived": true });
    Ok(success(render(output, human, &value)))
}

fn pending(
    action: PendingAction,
    id: &str,
    reason: Option<String>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let (human, value) = match action {
        PendingAction::Confirm => {
            // Round-49 review: the confirm is a lane that writes
            // user-authored text into a store the runtime block renders, and
            // the candidate's content never passed the marker gate — the
            // pending queue is fed by the GUI's ungated add path, so a
            // pending row can carry marker text this command would
            // materialize. Read the candidate back and refuse BEFORE
            // `confirm_pending_memory` touches any state, mirroring the
            // confirm's own id resolution (feature `clean_id`) so the gate
            // covers exactly the row the confirm would act on.
            let candidate = feature::load_pending_memory()
                .map_err(|error| feature_error("pending", error))?
                .into_iter()
                .find(|item| item.id == feature::clean_id(id));
            if let Some(candidate) = candidate.as_ref() {
                refuse_memory_block_marker("pending confirm", &candidate.content)?;
            }
            let event = feature::confirm_pending_memory(id)
                .map_err(|error| feature_error("pending", error))?
                .ok_or_else(|| not_found(MemoryStore::Pending, id))?;
            // The confirm path can mark a candidate confirmed while the
            // target store is never written (profile-shaped preference text
            // is the best-known case). Reporting success would strand the
            // item confirmed-but-never-materialized, so read the row back and
            // ask the feature layer whether the write is visible.
            //
            // The read-back matches the RAW argv id, while
            // `confirm_pending_memory` resolves `clean_id(id)` and
            // `load_pending_memory` normalizes stored ids the same way: an id
            // whose cleaned form differs (quoted, punctuated, padded) confirms
            // a real row and then matches nothing here. Defaulting that to
            // "materialized" skipped the honesty check exactly when the input
            // was off, so a row we cannot read back is its own failure rather
            // than a silent success.
            let confirmed = feature::load_pending_memory()
                .map_err(|error| feature_error("pending", error))?
                .into_iter()
                .find(|item| item.id == id);
            let Some(confirmed) = confirmed else {
                return Err(CliError::failed(format!(
                    "memory_pending_confirm_unverified: {id}: the confirm was accepted, but no \
                     pending entry with this id can be read back, so whether the target store \
                     was written cannot be verified; the id given probably differs from its \
                     stored spelling (ids normalize to letters, digits, '-' and '_'), or the \
                     entry was removed concurrently — check `pinvou memory list --store pending`"
                )));
            };
            // The observable fact is only that the confirm produced no store
            // row we can see; `confirmed_pending_memory_is_materialized`
            // returns false for several distinct causes and does not say
            // which, so the message lists them instead of asserting one. In
            // particular its catch-all arm reports false for a `profile`
            // candidate with any topic other than call_name/assistant_alias,
            // where a write may well have happened.
            if !feature::confirmed_pending_memory_is_materialized(&confirmed) {
                return Err(CliError::failed(format!(
                    "memory_pending_confirm_not_materialized: {id}: the candidate is marked \
                     confirmed, but no matching item is visible in its target store. Known \
                     causes: the content is profile-shaped preference text the write \
                     deliberately skips (never materialized); a current-focus/recent-activity \
                     item whose store row is no longer active (TTL archival); an item deleted \
                     after an earlier confirm (a re-confirm short-circuits and rewrites \
                     nothing); a concurrent removal of a just-written item; or a profile \
                     candidate whose topic is neither call_name nor assistant_alias, which \
                     this check cannot verify at all. Inspect the target store with \
                     `pinvou memory list` before retrying"
                )));
            }
            (
                format!("Confirmed pending: {id}"),
                serde_json::json!({ "id": id, "result": "confirmed", "event": serde_json::to_value(&event).unwrap_or_default() }),
            )
        }
        PendingAction::Ignore => {
            let outcome = feature::ignore_pending_memory(id)
                .map_err(|error| feature_error("pending", error))?;
            match outcome {
                PendingIgnoreOutcome::Ignored(event) => (
                    format!("Ignored pending: {id}"),
                    serde_json::json!({ "id": id, "result": "ignored", "event": serde_json::to_value(&event).unwrap_or_default() }),
                ),
                PendingIgnoreOutcome::AlreadyDecided => (
                    format!("Pending already decided: {id}"),
                    serde_json::json!({ "id": id, "result": "already_decided", "event": null }),
                ),
                PendingIgnoreOutcome::NotFound => {
                    return Err(not_found(MemoryStore::Pending, id));
                }
            }
        }
        PendingAction::Never => {
            // Round-40 review: the store truncates the reason at 80
            // characters (`clean_text(s, 80)` in `never_pending_memory`)
            // and the write event carries no reason at all, so an
            // over-long `--reason` silently lost its tail — against this
            // family's contract that truncation is disclosed on stderr AND
            // in the output. Both halves of the add lane's disclosure fire
            // here: the stderr note before the write (state the cap
            // outcome, not a claim) and the output-channel fields after it
            // succeeded (stderr notes vanish into `2>/dev/null`).
            //
            // The write also drops the reason WHOLE when the never store
            // already holds the pending content as its pattern (the push is
            // gated on `pattern != content`), and the event cannot say so —
            // the truncation counts would then be false facts ("80 stored"
            // about a reason nothing kept). Resolve the row first, and let
            // a duplicate take the nothing-stored path on both channels.
            // Measured on the whitespace-collapsed text, the same mirror
            // of the store's `clean_text` the add lane pins: the store
            // collapses BEFORE taking the 80 characters, so measuring
            // the raw argv string over-reports for input padded with
            // newlines or runs of spaces and published false
            // `truncated`/`submitted_characters` facts (round-41 review
            // — the exact bug class the add lane fixed two hunks
            // earlier).
            let collapsed_count = reason
                .as_deref()
                .map(|reason_text| feature::clean_text(reason_text, usize::MAX).chars().count());
            // The same row resolution the confirm lane's gate mirrors
            // (feature `clean_id`): `never_pending_memory` compares the
            // stored pattern against THIS row's content, so the duplicate
            // pre-check must resolve the id the same way. The check is
            // advisory across processes — a concurrent never write in the
            // window before the store's own check is the cross-process race
            // the module header already discloses.
            let reason_already_present = if reason.is_some() {
                match feature::load_pending_memory()
                    .map_err(|error| feature_error("pending", error))?
                    .into_iter()
                    .find(|item| item.id == feature::clean_id(id))
                {
                    Some(candidate) => feature::load_never_memory()
                        .map_err(|error| feature_error("pending", error))?
                        .iter()
                        .any(|never| never.pattern == candidate.content),
                    // No row to act on: the write below refuses with
                    // not-found, which needs no duplicate knowledge.
                    None => false,
                }
            } else {
                false
            };
            let mut truncation: Option<(usize, usize)> = None;
            if let Some(submitted) = collapsed_count {
                if reason_already_present {
                    // The reason will not be stored at all, so the cap
                    // note's "would be truncated to the cap" would be as
                    // false as its counts — the duplicate note replaces it.
                    crate::note!(
                        "memory pending never --reason: the never store already holds \
                         this pending item's content as a pattern; the submitted reason \
                         was not stored"
                    );
                } else if submitted > NEVER_REASON_CAP_CHARS {
                    note_truncation(
                        "pending never --reason",
                        submitted,
                        NEVER_REASON_CAP_CHARS,
                        "the never-store reason field",
                    );
                    truncation = Some((submitted, NEVER_REASON_CAP_CHARS));
                }
            }
            let event = feature::never_pending_memory(id, reason)
                .map_err(|error| feature_error("pending", error))?
                .ok_or_else(|| not_found(MemoryStore::Pending, id))?;
            let mut human = format!("Marked pending as never: {id}");
            let mut value = serde_json::json!({ "id": id, "result": "never", "event": serde_json::to_value(&event).unwrap_or_default() });
            if reason_already_present {
                // Same key vocabulary as the truncation disclosure — a
                // boolean fact flag plus the character counts — with the
                // store-observable truth where the stored count goes and no
                // `truncated`: nothing was cut to the cap, the reason was
                // dropped whole.
                if let Some(object) = value.as_object_mut() {
                    object.insert("reason_stored".to_owned(), serde_json::json!(false));
                    object.insert(
                        "submitted_characters".to_owned(),
                        serde_json::json!(collapsed_count.unwrap_or_default()),
                    );
                    object.insert("stored_characters".to_owned(), serde_json::json!(0));
                }
                human.push_str(
                    "\nNote: the never store already holds this pending item's content as a \
                     pattern; nothing was stored — the existing pattern and its reason \
                     stand, and the submitted reason was dropped whole",
                );
            } else if let Some((submitted, stored)) = truncation {
                disclose_truncation(
                    &mut value,
                    &mut human,
                    submitted,
                    stored,
                    NEVER_REASON_CAP_CHARS,
                    "the never-store reason field",
                );
            }
            (human, value)
        }
    };
    Ok(success(render(output, human, &value)))
}

/// The one busy refusal for both single-flight gates: the CLI's own
/// `memory-organize.lock` (CLI vs CLI) and the feature layer's
/// `.organize.lock` (GUI button and scheduled executor vs CLI). The same
/// situation — another organize in flight — must produce the same documented
/// error whichever lock refuses.
fn organize_busy_error() -> CliError {
    CliError::failed(
        "memory_organize_busy: another pinvou process is organizing memory; retry after \
         it finishes",
    )
}

/// Maps an already-redacted host-path organize failure to the documented
/// CLI error. A lock held by another SURFACE (the GUI button or the
/// scheduled executor) surfaces here, not at the CLI lock above: the feature
/// layer's `.organize.lock` is taken inside `organize_memory_with_llm`, on
/// the host path, and reaches this map as an error chain carrying
/// [`ORGANIZE_LOCK_BUSY`]. That is the same "another organize is in flight"
/// situation as the CLI-vs-CLI `WouldBlock`, so it must get the same
/// documented `memory_organize_busy` refusal instead of a generic
/// `memory_organize_failed` that reads like a crashed pass. Free fn (not a
/// closure inside `organize`) so the marker-preserving mapping is unit-pinned
/// without booting the windowless host.
fn map_organize_error_detail(detail: &str) -> CliError {
    if detail.contains(ORGANIZE_LOCK_BUSY) {
        organize_busy_error()
    } else {
        CliError::failed(format!("memory_organize_failed: {detail}"))
    }
}

/// Cross-process single-flight lock for `memory organize` — see [`organize`]
/// for why the feature layer's in-memory guard is not enough for two CLI
/// processes. Same `$PINVOU3_HOME/locks` directory and same fd-lock primitive
/// as `voice asr-install`'s install lock. The open goes through
/// `support::family_lock` (round-49 review, the connectors/code.rs
/// conversion wave): one copy of the directory-create and open code, plus the
/// family permission posture — the file is created 0600 AND re-tightened to
/// 0600 on EVERY open (best-effort, the chmod-on-every-append doctrine), so a
/// lock file left at the umask default by an older build heals instead of
/// staying readable by every local account that could then hold LOCK_EX and
/// wedge organize behind this command's documented busy refusal. The caller
/// must keep the returned lock alive alongside its write guard.
fn organize_lock() -> Result<fd_lock::RwLock<std::fs::File>, CliError> {
    // `sandbox_home` already ran in `execute`, so the lock cannot land in a
    // cwd-relative directory.
    support::family_lock(
        "memory-organize.lock",
        |dir, error| {
            CliError::failed(format!(
                "memory organize: cannot create {}: {error}",
                dir.display()
            ))
        },
        |path, error| {
            CliError::failed(format!(
                "memory organize: cannot open {}: {error}",
                path.display()
            ))
        },
    )
}

/// Runs one full memory organize pass through the windowless product host —
/// the same wiring as the scheduled memory-organize executor. Requires a
/// display (xvfb on headless Linux) and a configured, active model; organize
/// calls the LLM and applies delete/update/merge actions to every store, then
/// refreshes the snapshot.md device document like the GUI command does.
///
/// Cross-process single-flight, now closed where every surface meets: the
/// feature layer's `ORGANIZE_IN_FLIGHT` guard is process-local
/// (`features/memory/organize.rs`: "the two passes would interleave
/// destructive actions based on their own (up to 75-second-old) snapshots"),
/// so it serializes the GUI's own two triggers but says nothing about a
/// second CLI process. That half no longer depends on this command's lock:
/// `organize_memory_with_llm` itself now takes the feature layer's
/// cross-process `.organize.lock` (`io.rs` `try_lock_organize_pass`) around
/// the whole pass, and every surface — the GUI button, the scheduled
/// executor, and this CLI host lane — goes through it. So a GUI-triggered
/// organize now fails busy while a CLI pass runs and vice versa, and the
/// destructive-apply phases can no longer interleave across processes.
/// Residual, disclosed: the post-pass `snapshot.md` refresh runs after
/// `organize_memory_with_llm` returns — outside the `.organize.lock` — so
/// two passes' snapshot refreshes can still interleave; the store mutations
/// the lock exists for are inside it on every surface. This command's own
/// earlier `memory-organize.lock` remains as the CLI-vs-CLI gate covering
/// the host-boot window the feature lock does not see.
fn organize(output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let gate_prefs = match feature::memory_organize_preflight() {
        Ok(prefs) => prefs,
        Err(message) if message.starts_with("settings read degraded:") => {
            return Err(CliError::failed(message));
        }
        Err(_) => {
            // Genuine loaded/default-off memory toggle: the CLI-writable
            // `memory_enabled` remedy applies here and nowhere else.
            return Err(CliError::failed(
                "memory_organize_disabled: the memory feature is disabled \
                 (memory_enabled = false in settings; it is force-disabled while the app \
                 language is not zh-Hans, and off by default even under zh-Hans) — enable \
                 it with `pinvou settings set memory_enabled true` under a zh-Hans UI language",
            ));
        }
    };
    let mut organize_lock = organize_lock()?;
    let _organize_guard = organize_lock.try_write().map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            organize_busy_error()
        } else {
            CliError::failed(format!(
                "memory organize: cannot acquire the organize lock: {error}"
            ))
        }
    })?;
    // A bootstrap or event-loop panic on this path is contained inside
    // `run_windowless_host` (its single shared catch_unwind) and surfaces
    // here as an ordinary Err, so the documented exit-code contract holds —
    // every host lane is covered at the source, and this call site carries
    // no wrap of its own.
    let host_result =
        pinvou3_lib::headless_bridge::run_windowless_host(|pool, _store| async move {
            // Same shared-bridge fallback as the GUI command and the scheduled
            // executor; the pool's own constructor keeps the snapshot handling
            // in one place — the validated preflight snapshot stays the run's
            // prefs (the gate decision), while its model credentials are first
            // reconciled with the boot load's migrated metadata (round-16
            // review P2-3: the read-only snapshot cannot carry the
            // `credential_ref` this boot minted for a legacy plaintext key, and
            // replacing the prefs wholesale used to discard it, so the first
            // run resolved the model keyless).
            let bridge = pool.shared_bridge_with_preflight_prefs(gate_prefs);
            feature::organize_memory_with_llm(&bridge, None).await
            // No runtime prompt refresh here: the previous `store.active_id()`
            // branch was dead (the active session is process-local state a
            // one-shot CLI process never owns), and the live GUI's cached prompt
            // can only be refreshed by the GUI process itself. The snapshot
            // document refresh happens below, outside the host.
        });
    let report = match host_result {
        Ok(report) => report,
        Err(error) => {
            // Round-44 review: scrub URL userinfo before token shapes — the
            // transport error can embed the request URL of a free-form
            // stored base_url. The shared helper keeps that two-pass order.
            let detail = support::redact_error_text(&format!("{error:#}"));
            return Err(map_organize_error_detail(&detail));
        }
    };
    // Same post-organize refresh as the GUI command (app/commands/memory.rs
    // `organize_memory` → `refresh_memory_snapshot_document`): reload every
    // authoritative source and rewrite the snapshot document so it reflects
    // the organize pass. A refresh failure is a warning, never a failed
    // organize — the GUI treats it the same way. The rewrite's
    // runtime-section drop is disclosed in the report (round-41 review):
    // stderr above, plus the human note and JSON field below — the same
    // three-channel disclosure the `overview` rewrite makes.
    let snapshot_rewritten_without_runtime = refresh_snapshot_document_after_organize();
    let mut lines = vec![
        support::collapse_control_characters(&report.summary()),
        // Round-46 review: store-derived timestamps collapse like every
        // other human cell.
        format!(
            "Started: {}",
            support::collapse_control_characters(&report.started_at)
        ),
        format!(
            "Finished: {}",
            support::collapse_control_characters(&report.finished_at)
        ),
        format!(
            "Model: {}",
            support::collapse_control_characters(&report.model)
        ),
    ];
    if snapshot_rewritten_without_runtime {
        lines.push(snapshot_rewrite_note("organize pass"));
    }
    if !report.warnings.is_empty() {
        // Warnings quote store ids and pass names: collapse like every
        // other human row.
        lines.push(format!(
            "Warnings: {}",
            report
                .warnings
                .iter()
                .map(|warning| support::collapse_control_characters(warning))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let mut value = serde_json::to_value(&report).unwrap_or_default();
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "snapshot_rewritten_without_runtime".to_owned(),
            serde_json::Value::Bool(snapshot_rewritten_without_runtime),
        );
    }
    Ok(success(render(output, lines.join("\n"), &value)))
}

/// Post-organize snapshot refresh: reload the eight authoritative memory
/// sources and rewrite the snapshot.md device document, mirroring the GUI
/// organize command's `refresh_memory_snapshot_document` (which reuses the
/// same overview loading and snapshot-write helpers). All diagnostics go to
/// stderr as warnings — the organize result is never failed by a refresh
/// problem, exactly like the GUI. The same all-sources-available gate as the
/// overview applies: a partial read must not wipe that category from the
/// document, so the refresh is deferred when any source is unavailable.
/// Returns whether the document was rewritten WITHOUT its runtime section —
/// the organize report discloses it on both channels, the same disclosure
/// the `overview` command makes for the identical rewrite (round-41 review).
fn refresh_snapshot_document_after_organize() -> bool {
    let loaded = load_memory_sources();
    // Surface every load/cleanup diagnostic on stderr like the GUI's
    // load_memory_source does, so a deferred or partial refresh is explained.
    append_warning_lines_to_stderr(&loaded.warnings);
    // Disclosure at the point of action (round-41 review): the rewrite drops
    // the runtime section the desktop app wrote for its active session — the
    // shared core fires that stderr note for both lanes; the deferred /
    // failed diagnostics map onto stderr notes here, keeping their exact
    // current texts.
    match refresh_snapshot_document(&loaded, " after organize") {
        SnapshotRefreshOutcome::Rewritten(_) => true,
        SnapshotRefreshOutcome::Reported { code, detail } => {
            note!("[memory] {code} snapshot: {detail}");
            false
        }
    }
}

/// stderr variant of `append_warning_lines` for paths without a JSON payload
/// (the post-organize refresh reports through stderr only).
fn append_warning_lines_to_stderr(warnings: &[serde_json::Value]) {
    for warning in warnings {
        // The detail composes filesystem paths (cleanup failures), so it
        // gets the same control-character collapse as the human-lines
        // variant of this helper.
        note!(
            "[memory] {} {}: {}",
            support::collapse_control_characters(warning["code"].as_str().unwrap_or("")),
            support::collapse_control_characters(warning["source"].as_str().unwrap_or("")),
            support::collapse_control_characters(warning["detail"].as_str().unwrap_or("")),
        );
    }
}

fn organize_history(output: OutputMode) -> Result<CliOutcome, CliError> {
    support::sandbox_home()?;
    let history = feature::load_organize_history();
    let human = if history.is_empty() {
        "No organize history.".to_owned()
    } else {
        history
            .iter()
            .map(|report| {
                // Round-46 review: `started_at` is store-derived and was
                // the one row cell taken raw — a forged/corrupt history
                // file could forge rows or columns through it. Same
                // collapse as the two cells beside it (`profile get`
                // collapses its store-written `updated_at` for the same
                // consistency).
                format!(
                    "{}\t{}\t{}",
                    support::collapse_control_characters(&report.started_at),
                    support::collapse_control_characters(&report.model),
                    support::collapse_control_characters(&report.summary())
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let value = serde_json::to_value(&history).unwrap_or_default();
    Ok(success(render(output, human, &value)))
}

// ---- shared overview loading helpers (mirror app/commands/memory.rs) ----

fn available(status: &serde_json::Value) -> bool {
    status["available"] == true
}

fn mark_source(
    sources: &mut BTreeMap<String, serde_json::Value>,
    name: &str,
    ok: bool,
    code: Option<&str>,
) {
    sources.insert(
        name.to_owned(),
        serde_json::json!({ "available": ok, "code": code }),
    );
}

fn push_warning(warnings: &mut Vec<serde_json::Value>, code: &str, source: &str, detail: String) {
    warnings.push(serde_json::json!({
        "code": code,
        "source": source,
        "detail": detail,
    }));
}

fn loaded_source<T: Default>(
    source: &str,
    result: std::io::Result<T>,
    warnings: &mut Vec<serde_json::Value>,
    sources: &mut BTreeMap<String, serde_json::Value>,
) -> T {
    match result {
        Ok(value) => {
            mark_source(sources, source, true, None);
            value
        }
        Err(error) => {
            push_warning(
                warnings,
                "memory_source_unavailable",
                source,
                format!("load {source}: {error}"),
            );
            mark_source(sources, source, false, Some("memory_source_unavailable"));
            T::default()
        }
    }
}

fn loaded_topic_source<T: Default>(
    source: &str,
    result: std::io::Result<feature::TopicRead<T>>,
    warnings: &mut Vec<serde_json::Value>,
    sources: &mut BTreeMap<String, serde_json::Value>,
) -> T {
    match result {
        Ok(read) => {
            let code = read
                .cleanup_warning
                .as_ref()
                .map(|_| "memory_topic_cleanup_required");
            if let Some(detail) = read.cleanup_warning {
                push_warning(warnings, "memory_topic_cleanup_required", source, detail);
            }
            mark_source(sources, source, true, code);
            read.value
        }
        Err(error) => loaded_source(source, Err(error), warnings, sources),
    }
}

fn append_warning_lines(lines: &mut Vec<String>, warnings: &[serde_json::Value]) {
    for warning in warnings {
        // Same collapse as the update lane's warning line: the detail
        // composes filesystem paths, which are terminal input here.
        lines.push(format!(
            "Warning: {} {}: {}",
            warning["code"].as_str().unwrap_or(""),
            warning["source"].as_str().unwrap_or(""),
            support::collapse_control_characters(warning["detail"].as_str().unwrap_or("")),
        ));
    }
}

// ---- per-store human line renderers (one item per line, tab separated) ----

/// One human row cell. Stored user content is rendered verbatim in JSON but
/// must not reach the terminal raw: the shared
/// `support::collapse_control_characters` replaces control characters (ESC,
/// newline, …) and the invisible bidi/zero-width formatters with spaces
/// FIRST — the same hygiene the `sessions`/`projects`/`code` rows apply — so
/// the row stays one line with columns that mean what they show. The
/// whitespace join then flattens the collapsed text (including runs the
/// collapse introduced) to single separators.
fn one_line(value: &str) -> String {
    support::collapse_control_characters(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The row scaffolding the six per-store renderers share: sanitize every
/// cell through [`one_line`] and tab-join the row (same shape as the
/// personas family's `collapsed_row`).
fn row(cells: &[&str]) -> String {
    cells
        .iter()
        .map(|cell| one_line(cell))
        .collect::<Vec<_>>()
        .join("\t")
}

/// The row contract must not depend on which cell happened to be
/// machine-made: id/topic/status/kind collapse through the same helper as
/// the text cell (the topic is engine/user-derived, and a forged column or
/// row must stay impossible). JSON keeps the originals.
fn render_preference(item: &PreferenceFile) -> String {
    row(&[&item.id, &item.topic, &item.text])
}

fn render_work_context(item: &WorkContextFile) -> String {
    row(&[&item.id, &item.topic, &item.text])
}

fn render_timed(item: &TimedMemoryItem) -> String {
    row(&[&item.id, &item.topic, &item.text, item.status.as_str()])
}

fn render_recent_work(item: &RecentWorkItem) -> String {
    row(&[&item.id, item.status.as_str(), &item.title])
}

fn render_pending(item: &feature::PendingMemoryItem) -> String {
    row(&[
        &item.id,
        item.status.as_str(),
        item.kind.as_str(),
        &item.content,
    ])
}

/// `never` rows read back what `memory pending never` recorded: id, the
/// blocked-content pattern, the caller's reason, and the stamp. The reason is
/// optional in the store, so it renders as `-` like the other absent cells.
fn render_never(item: &feature::NeverMemoryItem) -> String {
    row(&[
        &item.id,
        &item.pattern,
        if item.reason.is_empty() {
            "-"
        } else {
            &item.reason
        },
        &item.created_at,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-16 review P2-3 production-wiring pin: both CLI organize lanes
    /// (this family and `scheduled run`'s memory-organize arm) must build
    /// their host bridge through the pool's shared preflight constructor,
    /// which reconciles the read-only gate snapshot's model credentials with
    /// the boot load's migrated metadata before it becomes the run's prefs.
    /// A revert to the hand-rolled `bridge.prefs = snapshot` swap sends the
    /// first run after a legacy inline key out with an empty bearer; the
    /// behavioral pin lives in the app crate (and the opt-in `memory_contract`
    /// end-to-end test), and this pin keeps the CLI wiring from drifting.
    #[test]
    fn organize_lanes_use_the_shared_preflight_bridge_constructor() {
        let memory = include_str!("memory.rs");
        assert!(
            memory.contains("pool.shared_bridge_with_preflight_prefs(gate_prefs)"),
            "`memory organize` must run the gate snapshot through the pool's shared constructor"
        );
        let scheduled = include_str!("scheduled.rs");
        assert!(
            scheduled.contains("pool.shared_bridge_with_preflight_prefs(prefs)"),
            "`scheduled run`'s memory-organize arm must run the gate snapshot through the pool's shared constructor"
        );
    }

    /// The GUI-held `.organize.lock` surfaces as an error chain carrying
    /// `ORGANIZE_LOCK_BUSY`; the mapping to `memory_organize_busy` must key
    /// on the marker surviving `redact_secret` (which only rewrites
    /// secret-shaped spans) and route everything else to
    /// `memory_organize_failed`. This is the cross-surface busy contract the
    /// docs promise; the mapping is extracted so it can be pinned without
    /// booting the windowless host.
    #[test]
    fn organize_host_busy_marker_maps_to_the_busy_refusal() {
        let detail = format!(
            "memory organize pass failed: {} (held by pid 4242)",
            ORGANIZE_LOCK_BUSY
        );
        let mapped = map_organize_error_detail(&detail);
        assert!(
            mapped.to_string().starts_with("memory_organize_busy:"),
            "the busy marker must map to the documented busy refusal: {mapped}"
        );

        let mapped = map_organize_error_detail("the embedder failed to load: connection refused");
        assert!(
            mapped.to_string().starts_with("memory_organize_failed:"),
            "a non-busy failure must keep the failed code: {mapped}"
        );
    }

    /// `redact_secret` must not destroy the busy marker: the marker string
    /// passes through the same redaction the host error chain gets before
    /// the mapping sees it.
    #[test]
    fn redaction_keeps_the_busy_marker_visible() {
        let detail = pinvou3_lib::platform::credential_store::redact_secret(&format!(
            "pass failed: {}",
            ORGANIZE_LOCK_BUSY
        ));
        assert!(
            detail.contains(ORGANIZE_LOCK_BUSY),
            "redaction rewrote the busy marker away: {detail}"
        );
    }
}
