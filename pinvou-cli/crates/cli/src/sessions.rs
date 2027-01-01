//! `sessions` family: chat / scheduled-run history inspection and metadata
//! management, mirroring `pinvou3-app/src-tauri/src/app/commands/sessions.rs`.
//!
//! Pure-storage only: the store is opened with `SessionStore::boot()` (the
//! same standalone constructor the GUI-side tests use); no Tauri host and no
//! engine is started. When the GUI command layer relies on a `pub(crate)`
//! helper (timeline reader, session-id validator, hidden/pinned sidecar
//! logic), this module mirrors it over the exact same `pinvou3_lib` paths:
//! - list/show/rename/pin/unpin/archive/restore/delete →
//!   `pinvou3_lib::features::sessions::SessionStore` public methods
//!   (`list`, `list_scheduled`, `load`, `set_title`, `set_pinned`,
//!   `set_hidden`, `is_pinned`, `is_hidden`, `delete`, `session_kind`),
//!   the same calls the GUI commands make after their `State<'_, SessionStore>`
//!   extraction.
//!
//! Boot retention caveat (round-40 review): `boot()` runs the durable
//! retention sweep (`enforce_session_retention_locked`) BEFORE any read, so
//! even read-only commands — `sessions list` included — can irreversibly
//! evict over-cap unpinned sessions and reclaim orphan-aux directories
//! exactly like the GUI's own boot does, with no per-eviction output (the
//! `agent run` lane arms an eviction observer; the read commands do not).
//! `headless_bridge::run_bare_host` refuses to boot the store for its
//! status lanes for precisely this reason — a status command there must
//! not carry the sweep. The read commands here keep the boot semantics for
//! GUI parity ("same stores, same boot"); scripts that must not evict
//! anything should keep the store under the per-kind cap or pin sessions.
//! - timeline → `pinvou3_lib::platform::paths::session_timing_events` (the
//!   path used by `features::assistant::timing::read_timeline`, which is
//!   crate-private), parsed with the same tolerant one-JSON-object-per-line
//!   rules and ascending-timestamp ordering.
//! - subagents → `pinvou3_lib::features::multiagent::transcripts::list`, the
//!   exact read-only function behind the GUI `list_subagent_transcripts`
//!   command, with the session ledger root and `engine_epoch_ms = None`
//!   (the CLI never owns a live engine, so non-terminal workers report as
//!   interrupted, matching a stopped GUI process).
//!
//! Row-set caveat (round-40 review): `list` keeps every non-hidden record,
//! while the GUI chat sidebar additionally filters out native-code/ACP
//! sessions — those appear here as extra rows labeled `kind: "chat"` with no
//! distinguishing marker. Record-level operations behave identically; only
//! the row set and the label differ, and scripting a strict diff against the
//! sidebar will see them.
//!
//! Cross-process caveat: the GUI serializes its mutations behind in-process
//! locks that a separate CLI process cannot see. A CLI `rename`/`pin` on a
//! session the GUI is ACTIVELY streaming rewrites the whole transcript JSON
//! from a snapshot read moments earlier, so the engine's newest messages
//! can be lost (the store's own `set_title` comment names this hazard).
//! `archive`/`restore` race the same way, and a `delete` of a streaming
//! session can leave the GUI engine rebuilding a zombie transcript when its
//! in-flight turn commits. Avoid mutations on a session the desktop app is
//! currently writing; the last-writer-wins windows on the sidecar
//! registries (viewed/pinned state) are cosmetic by comparison.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use crate::support::{join_rows, render, require_yes, sandbox_home, success};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::codex_acp::SessionAgentStore;
use pinvou3_lib::features::sessions::{SessionKind, SessionStore, is_aux_session_id};

const SHOW_PREVIEW_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionsCommand {
    List {
        archived: bool,
        limit: Option<usize>,
    },
    Show {
        id: String,
        last: Option<usize>,
        full: bool,
    },
    Rename {
        id: String,
        title: String,
    },
    Pin {
        id: String,
    },
    Unpin {
        id: String,
    },
    Archive {
        id: String,
    },
    Restore {
        id: String,
    },
    Delete {
        id: String,
        yes: bool,
    },
    Export {
        id: String,
        format: ExportFormat,
        output: Option<PathBuf>,
    },
    Timeline {
        id: String,
    },
    Subagents {
        id: String,
    },
    Folder {
        id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Json => "json",
        }
    }
}

/// Flags that carry a value, per subcommand.
const LIST_OPTIONS: &[&str] = &["--limit"];
const SHOW_OPTIONS: &[&str] = &["--last"];
const EXPORT_OPTIONS: &[&str] = &["--format", "--output"];

/// Boolean (valueless) flags, per subcommand.
const LIST_FLAGS: &[&str] = &["--archived"];
const SHOW_FLAGS: &[&str] = &["--full"];
const DELETE_FLAGS: &[&str] = &["--yes"];

pub fn parse(values: &[String]) -> Result<SessionsCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    let rest = &values[2..];
    match subcommand.as_str() {
        "list" => {
            let (options, flags) = parse_flags(rest, LIST_OPTIONS, LIST_FLAGS)?;
            let limit = parse_positive(&options, "--limit")?;
            Ok(SessionsCommand::List {
                archived: flags.contains(&"--archived"),
                limit,
            })
        }
        "show" => {
            let id = require_id(rest.first())?;
            let (options, flags) = parse_flags(&rest[1..], SHOW_OPTIONS, SHOW_FLAGS)?;
            Ok(SessionsCommand::Show {
                id,
                last: parse_positive(&options, "--last")?,
                full: flags.contains(&"--full"),
            })
        }
        "rename" => {
            let id = require_id(rest.first())?;
            // `require_id` proved `rest[0]` exists, so the title slice is
            // always in range.
            let title = rest[1..].join(" ");
            if title.trim().is_empty() {
                return Err(CliError::usage(format!(
                    "sessions rename requires a title\n{RENAME_OUTPUT_NOTE}"
                )));
            }
            // A title whose first token looks like a flag ("--limit") would be
            // swallowed as a flag by every other subcommand, so reject titles
            // that LOOK like flags; a title that merely CONTAINS "--" ("War
            // and Peace -- annotated") is legitimate text — the shell has
            // already stripped any quotes by the time the CLI sees the token.
            if title.starts_with('-') {
                return Err(CliError::usage(format!(
                    "sessions rename takes a plain title and cannot accept one that looks \
                     like a flag; retitling text like `--limit` must go through the desktop \
                     app instead (got '{title}')\n{RENAME_OUTPUT_NOTE}"
                )));
            }
            // The global `--output` scan no longer strips `--output json|human`
            // out of the middle of the line (parse_args claims a mode only in
            // the leading run or at the very end of argv). A pair that is
            // still visible in the title therefore has ordinary title words
            // AFTER it — it cannot be the caller asking for JSON output
            // (that pair would have ended the line and been consumed there).
            // Refuse it instead of renaming to an unintended title: exit 2,
            // nothing stored. A `--output` with a non-mode value ("see
            // --output now") is ordinary text and stays allowed.
            if rest
                .windows(2)
                .skip(1)
                .any(|pair| pair[0] == "--output" && (pair[1] == "json" || pair[1] == "human"))
            {
                return Err(CliError::usage(format!(
                    "sessions rename cannot accept a title containing the global `--output \
                     json|human` flag pair followed by more title words (`--output json` as \
                     the LAST two tokens of the line is the legal way to ask for JSON \
                     output); retitling to such text must go through the desktop app \
                     instead (got '{title}')\n{RENAME_OUTPUT_NOTE}"
                )));
            }
            Ok(SessionsCommand::Rename { id, title })
        }
        "pin" | "unpin" | "archive" | "restore" | "timeline" | "subagents" | "folder" => {
            let id = require_id(rest.first())?;
            if rest.len() > 1 {
                return Err(CliError::usage(format!(
                    "sessions {subcommand} accepts no options"
                )));
            }
            Ok(match subcommand.as_str() {
                "pin" => SessionsCommand::Pin { id },
                "unpin" => SessionsCommand::Unpin { id },
                "archive" => SessionsCommand::Archive { id },
                "restore" => SessionsCommand::Restore { id },
                "timeline" => SessionsCommand::Timeline { id },
                "subagents" => SessionsCommand::Subagents { id },
                _ => SessionsCommand::Folder { id },
            })
        }
        "delete" => {
            let id = require_id(rest.first())?;
            let (_, flags) = parse_flags(&rest[1..], &[], DELETE_FLAGS)?;
            Ok(SessionsCommand::Delete {
                id,
                yes: flags.contains(&"--yes"),
            })
        }
        "export" => {
            if rest.is_empty() {
                // Missing id: show the export-specific usage so the global
                // --output collision note is disclosed at the point of
                // invocation (see EXPORT_USAGE).
                return Err(CliError::usage(EXPORT_USAGE));
            }
            let id = require_id(rest.first())?;
            let (options, _) = parse_flags(&rest[1..], EXPORT_OPTIONS, &[])?;
            let format = match crate::support::family_option(&options, "--format") {
                None => ExportFormat::Markdown,
                Some("markdown") => ExportFormat::Markdown,
                Some("json") => ExportFormat::Json,
                Some(other) => {
                    return Err(CliError::usage(format!(
                        "sessions export --format must be markdown or json (got {other})"
                    )));
                }
            };
            let output = crate::support::family_option(&options, "--output").map(PathBuf::from);
            Ok(SessionsCommand::Export { id, format, output })
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

const USAGE: &str = "usage: pinvou sessions <list|show|rename|pin|unpin|archive|restore|delete|export|timeline|subagents|folder>";

/// Export-specific usage. The note discloses the global `--output` mode
/// scan: `parse_args` claims `--output json|human` where a global flag is
/// legal (the leading run and the very end of the line, lib.rs), so
/// `sessions export s-1 --output json` still selects JSON stdout instead
/// of writing a file named "json".
const EXPORT_USAGE: &str = "usage: pinvou sessions export <id> [--format markdown|json] \
[--output PATH]\n\
note: the global --output flag claims the values 'json' and 'human' wherever a global flag is \
legal, so `--output json` prints JSON stdout instead of writing a file named 'json'; spell such \
a destination as --output ./json (or use any other path)";

/// Rename's share of the same disclosure. `export` loses a FILE NAME to the
/// global scan; `rename` used to lose two WORDS out of the middle of a
/// title: before the round-18 fix, `parse_args` stripped `--output json`
/// from ANYWHERE in argv, so `sessions rename s-1 see --output json now`
/// stored "see now" and exited 0. The scan now leaves the pair alone inside
/// family input, so the title arrives intact as "see --output json now":
/// rename refuses it (the flag-shaped-title rule) because a title that
/// begins with a flag token would be swallowed as a flag by every other
/// subcommand. The disclosure rides on the usage errors a caller fighting
/// the collision does reach.
const RENAME_OUTPUT_NOTE: &str = "note: the global --output flag claims the values 'json' and \
'human' only where a global flag is legal (the leading run or the last two tokens of the line); \
a title that starts like a flag, or that contains the `--output json|human` pair with more \
title words after it, is refused rather than silently edited — retitle through the desktop app \
instead";

fn require_id(value: Option<&String>) -> Result<String, CliError> {
    // Shared guard (`support::require_family_id`, which carries the
    // flag-shaped-id rationale, including the `require_yes` misdirection it
    // avoids): reproduces "sessions command requires a session id" and
    // "sessions: expected a session id, got flag-shaped …" byte-for-byte.
    crate::support::require_family_id(value, "sessions command", "sessions", "a session id")
}

/// Shared implementation in `support::parse_family_flags`; `family`
/// only names this family in error messages.
fn parse_flags<'a>(
    values: &'a [String],
    value_flags: &[&str],
    boolean_flags: &[&str],
) -> Result<crate::support::FamilyFlags<'a>, CliError> {
    crate::support::parse_family_flags(values, value_flags, boolean_flags, "sessions")
}

fn parse_positive(options: &[(&str, &str)], name: &str) -> Result<Option<usize>, CliError> {
    crate::support::parse_family_positive::<usize>(options, name, "sessions")
}

fn open_store() -> Result<SessionStore, CliError> {
    // Same absolute-path contract as `sessions folder`: a relative
    // PINVOU3_HOME would silently resolve against the cwd.
    crate::support::sandbox_home()?;
    crate::support::boot_session_store()
}

fn require_existing(store: &SessionStore, id: &str, action: &str) -> Result<(), CliError> {
    store
        .load(id)
        .map(|_| ())
        .map_err(|error| crate::support::store_error("sessions", action, id, error))
}

/// The shared aux-session refusal (`sessions <prefix>(<id>): auxiliary
/// conversations are managed through their main session`), stated once:
/// every mutating subcommand that takes an id refuses aux ids with this
/// exact text — retitling one would desync the rename pair, and
/// pin/archive ones would land ghost sidecar entries no list can clear,
/// because aux sessions are invisible in every list. `delete` is the one
/// carve-out: the store derives aux ids from their main, so removing the
/// main leaves no dangling pointer and the GUI's delete cascade removes
/// the aux ids with the parent the same way. Shared with the `projects
/// move` ghost-entry gate.
pub(crate) fn aux_session_error(prefix: &str, id: &str) -> CliError {
    CliError::failed(format!(
        "{prefix}({id}): auxiliary conversations are managed through their main session"
    ))
}

fn kind_label(store: &SessionStore, id: &str) -> &'static str {
    match store.session_kind(id) {
        Ok(SessionKind::Chat) => "chat",
        Ok(SessionKind::ScheduledRun) => "scheduled-run",
        // A transient profiles-file error must not mislabel a chat session
        // as a scheduled run; surface it as unknown instead.
        Err(_) => "unknown",
    }
}

impl SessionsCommand {
    /// The id positional of every id-taking subcommand; `List` takes none.
    /// Lets `execute` state the one shared id validation once, above the
    /// match, instead of repeating the identical first line in every arm.
    fn session_id(&self) -> Option<&str> {
        match self {
            Self::List { .. } => None,
            Self::Show { id, .. }
            | Self::Rename { id, .. }
            | Self::Pin { id }
            | Self::Unpin { id }
            | Self::Archive { id }
            | Self::Restore { id }
            | Self::Delete { id, .. }
            | Self::Export { id, .. }
            | Self::Timeline { id }
            | Self::Subagents { id }
            | Self::Folder { id } => Some(id.as_str()),
        }
    }
}

pub fn execute(command: SessionsCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    // Every id-taking subcommand rejects an invalid id with the same usage
    // error (exit 2), whether or not the store layer would also catch it.
    // Hoisted above the match (eleven of the twelve arms used to repeat the
    // identical `named_id(&id)?` first line); the check still runs before
    // any arm boots the store, and `list` is the only id-less subcommand.
    if let Some(id) = command.session_id() {
        crate::support::require_valid_session_id(id, "sessions")?;
    }
    match command {
        SessionsCommand::List { archived, limit } => list(archived, limit, output),
        SessionsCommand::Show { id, last, full } => show(&id, last, full, output),
        SessionsCommand::Rename { id, title } => rename(&id, &title, output),
        SessionsCommand::Pin { id } => set_pinned(&id, true, output),
        SessionsCommand::Unpin { id } => set_pinned(&id, false, output),
        SessionsCommand::Archive { id } => set_hidden(&id, true, output),
        SessionsCommand::Restore { id } => set_hidden(&id, false, output),
        SessionsCommand::Delete { id, yes } => delete(&id, yes, output),
        SessionsCommand::Export {
            id,
            format,
            output: destination,
        } => export(&id, format, destination, output),
        SessionsCommand::Timeline { id } => timeline(&id, output),
        SessionsCommand::Subagents { id } => subagents(&id, output),
        SessionsCommand::Folder { id } => folder(&id, output),
    }
}

/// One rendered row of `sessions list`: the same fields the GUI history
/// panels read (`SessionListItem` / `HiddenSessionListItem`), flattened.
struct SessionRow {
    id: String,
    title: String,
    updated_at: String,
    pinned: bool,
    archived: bool,
    kind: &'static str,
}

fn collect_rows(store: &SessionStore, archived: bool) -> Result<Vec<SessionRow>, CliError> {
    let mut metas = store
        .list()
        .map_err(|error| crate::support::store_error("sessions", "list", "-", error))?;
    if archived {
        // Same merge as the GUI `list_archived_sessions`: scheduled-run
        // sessions live in the same durable store but need the extra listing.
        let scheduled = store
            .list_scheduled()
            .map_err(|error| crate::support::store_error("sessions", "list", "-", error))?;
        metas.extend(scheduled);
        metas.retain(|metadata| store.is_hidden(&metadata.id));
        metas.sort_by_key(|metadata| std::cmp::Reverse(metadata.updated_at));
    } else {
        metas.retain(|metadata| !store.is_hidden(&metadata.id));
    }
    Ok(metas
        .into_iter()
        .map(|metadata| SessionRow {
            id: metadata.id.clone(),
            title: metadata.title.clone(),
            updated_at: metadata.updated_at.to_rfc3339(),
            pinned: store.is_pinned(&metadata.id),
            // The retain above already filtered the rows to the requested
            // side (kept when `is_hidden` on the archived list, kept when
            // `!is_hidden` on the live one), so the field IS the parameter —
            // re-probing the registry per row would answer the same value.
            archived,
            kind: kind_label(store, &metadata.id),
        })
        .collect())
}

fn list(archived: bool, limit: Option<usize>, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let mut rows = collect_rows(&store, archived)?;
    if let Some(limit) = limit {
        rows.truncate(limit);
    }
    let value = serde_json::json!({
        "sessions": rows.iter().map(|row| serde_json::json!({
            "id": row.id,
            "title": row.title,
            "updated_at": row.updated_at,
            "pinned": row.pinned,
            "archived": row.archived,
            "kind": row.kind,
        })).collect::<Vec<_>>(),
    });
    let human = join_rows(&rows, |row| {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            // The id is NOT machine-made here: `store.list()` reports the
            // ids it scanned off `sessions/*.json` filenames, and a POSIX
            // filename may contain `\t` or `\n` (only ids arriving via
            // argv pass `require_valid_session_id`). A hand-placed or
            // restored-from-backup file is enough to break the row, so the
            // id gets the same collapse as the title rather than a comment
            // claiming it cannot.
            crate::support::collapse_control_characters(&row.id),
            if row.pinned { "pinned" } else { "-" },
            if row.archived { "archived" } else { "-" },
            row.kind,
            row.updated_at,
            // Titles are stored verbatim and legitimately contain newlines
            // (the GUI's attachment marker embeds "\n\n") or a tab, either
            // of which would split this row into two lines or invent a
            // seventh column for whoever is cutting on \t. The full
            // collapse (tab and newline included, unlike the
            // transcript-body sanitizer above) is what keeps the row
            // contract; JSON keeps the real title. The remaining columns
            // are genuinely machine-made (fixed markers, a fixed kind
            // label, an RFC3339 timestamp).
            crate::support::collapse_control_characters(&row.title),
        )
    });
    Ok(success(render(output, human, &value)))
}

/// Full transcript text of one message, concatenated over its text blocks;
/// non-text blocks render as a `[type]` placeholder. `value` is one entry of
/// the serialized `SavedSession.messages` array.
fn message_text(message: &serde_json::Value) -> String {
    let mut parts = Vec::new();
    if let Some(blocks) = message.get("content").and_then(|value| value.as_array()) {
        for block in blocks {
            // A text block concatenates its `text` values; a named non-text
            // block renders as a `[type]` placeholder, and a block with no
            // usable `type` contributes nothing (the old `None => {}` arm,
            // folded into the `else if`).
            let block_type = block.get("type").and_then(|value| value.as_str());
            if block_type == Some("text") {
                if let Some(text) = block.get("text").and_then(|value| value.as_str()) {
                    parts.push(text.to_owned());
                }
            } else if let Some(other) = block_type {
                parts.push(format!("[{other}]"));
            }
        }
    }
    parts.join("\n")
}

fn preview(text: &str, full: bool) -> (String, bool) {
    if full || text.chars().count() <= SHOW_PREVIEW_CHARS {
        return (text.to_owned(), false);
    }
    let truncated: String = text.chars().take(SHOW_PREVIEW_CHARS).collect();
    (format!("{truncated} …"), true)
}

fn show(
    id: &str,
    last: Option<usize>,
    full: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let mut session = store
        .load(id)
        .map_err(|error| crate::support::store_error("sessions", "show", id, error))?;
    let kind = kind_label(&store, id);
    // The session log is the source of truth for the total (the metadata
    // counter can lag behind hand-seeded or replayed transcripts).
    let total_messages = session.messages.len();
    // Window FIRST, on the owned transcript, and serialize only what survives.
    // Serializing the whole `SavedSession` up front (and then cloning its
    // `messages` array out of the result) materialized two more full copies of
    // a transcript that `--last 1` is about to throw away — plus the journal,
    // which this command never renders. Draining first makes the peak scale
    // with the WINDOW instead of with the transcript. The two `to_value` calls
    // below produce exactly the bytes the single whole-session call produced
    // for these two subtrees, so the output shape is unchanged (in particular
    // the timestamps keep serde's spelling, not `to_rfc3339`'s).
    if let Some(last) = last {
        let start = session.messages.len().saturating_sub(last);
        session.messages.drain(..start);
    }
    let metadata = serde_json::to_value(&session.metadata)
        .map_err(|error| crate::support::store_error("sessions", "show", id, error))?;
    let messages = serde_json::to_value(&session.messages)
        .map_err(|error| crate::support::store_error("sessions", "show", id, error))?;
    drop(session);
    // Take the array by value; `as_array().cloned()` would reintroduce a copy
    // of the very window this function just narrowed. (`to_value` of a `Vec`
    // always serializes as an array, so the fallback arm is unreachable.)
    let messages = match messages {
        serde_json::Value::Array(messages) => messages,
        _other => unreachable!("to_value of a Vec is always an array"),
    };
    let rendered = messages
        .iter()
        .map(|message| {
            let role = message
                .get("role")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown");
            let (text, truncated) = preview(&message_text(message), full);
            serde_json::json!({
                "role": role,
                "text": text,
                "truncated": truncated,
            })
        })
        .collect::<Vec<_>>();
    let mut human = format!(
        "id: {}\ntitle: {}\nkind: {}\nupdated: {}\nmessages: {} (showing {})",
        id,
        crate::support::collapse_control_characters(
            metadata
                .get("title")
                .and_then(|value| value.as_str())
                .unwrap_or(""),
        ),
        kind,
        metadata
            .get("updated_at")
            .and_then(|value| value.as_str())
            .unwrap_or(""),
        total_messages,
        rendered.len(),
    );
    // The transcript body is the real injection surface of this family: every
    // byte is model-authored (or tool output the model echoed back) and it is
    // printed straight to a terminal. Block sanitizer, not the column one —
    // a transcript is meant to keep its lines and indentation; see
    // [`crate::support::collapse_block_control_characters`]. The JSON payload below is
    // untouched, so a consumer that wants the verbatim bytes asks for JSON.
    for (index, message) in rendered.iter().enumerate() {
        human.push_str(&format!(
            "\n\n[{}] {}\n{}",
            index + 1,
            // `role` is a plain `String` on the deserialized message, not an
            // enum: a transcript can carry `assistant\x1b]0;pwned\x07` and the
            // header would hand the terminal the exact OSC sequence the body
            // sanitizer on the next line exists to stop. It is a one-line
            // header cell, so it takes the COLUMN collapse (newline and tab
            // included) rather than the block one — a role that spans lines
            // would push the body out of its own header.
            crate::support::collapse_control_characters(
                message["role"].as_str().unwrap_or("unknown")
            ),
            crate::support::collapse_block_control_characters(
                message["text"].as_str().unwrap_or("")
            ),
        ));
    }
    let json = serde_json::json!({
        "id": id,
        "title": metadata.get("title"),
        "kind": kind,
        "updated_at": metadata.get("updated_at"),
        "created_at": metadata.get("created_at"),
        // Session total (GUI `message_count` semantics) — `--last` only
        // windows the rendered messages below.
        "message_count": total_messages,
        "shown_message_count": rendered.len(),
        "messages": rendered,
    });
    Ok(success(render(output, human, &json)))
}

fn rename(id: &str, title: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    // GUI `rename_session` parity: retitling an aux id would desync the pair.
    if is_aux_session_id(id) {
        return Err(aux_session_error("sessions rename", id));
    }
    let store = open_store()?;
    store
        .set_title(id, title.to_owned())
        .map_err(|error| crate::support::store_error("sessions", "rename", id, error))?;
    let value = serde_json::json!({ "id": id, "action": "renamed", "title": title });
    // The echo goes through the same collapse as the list/show title columns:
    // a title is argv here, but it is rendered back on one line and the CLI
    // must not be the place where the same string is safe in one command and
    // raw in another.
    Ok(success(render(
        output,
        format!(
            "renamed {id}: {}",
            crate::support::collapse_control_characters(title)
        ),
        &value,
    )))
}

/// Error for a sidecar toggle that reported success in memory but never
/// reached the durable registry. Same shape as the connectors disabled-mirror
/// verification: name the sidecar, state what the durable file still says,
/// and tell the caller what to do about it.
///
/// `verb` is the SUBCOMMAND the caller typed (`pin`/`unpin`/`archive`/
/// `restore`), because that is what `sessions <verb>(<id>)` must name; handing
/// it the past participle rendered `sessions unpinned(s-1): ...`, a command
/// spelling that does not exist.
fn sidecar_not_persisted(
    verb: &str,
    id: &str,
    sidecar: &str,
    still: &str,
    // Threading the store error keeps the registry's own root-cause chain —
    // a corrupt registry quarantines its bytes and refuses the mutation to
    // protect the surviving entries (`sidecars.rs`), a diagnosis the fixed
    // "check writability" remedy used to swallow.
    error: impl std::fmt::Display,
) -> CliError {
    // The sidecar registries live next to the transcripts, so a read-only or
    // full sessions directory is the failure a caller can actually act on.
    let location = crate::support::sandbox_home()
        .map(|home| home.join("sessions").display().to_string())
        .unwrap_or_else(|_| "the sessions directory".to_owned());
    CliError::failed(format!(
        "sessions {verb}({id}): the {sidecar} sidecar did not persist the change (the session \
         is still {still}; root cause: {error:#}); check that {location} is writable and retry \
         the command"
    ))
}

/// Mirrors the GUI `set_session_pinned` / `set_session_archived` guards: the
/// session must exist first so the sidecar tables never keep a stale id.
fn set_pinned(id: &str, pinned: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    // Two labels on purpose: `verb` is the subcommand the caller typed and is
    // what every `sessions <verb>(<id>)` error prefix must carry (an `unpin`
    // failure reported itself as `sessions pin(...)` before), while `action`
    // is the past participle the success line and the JSON `action` field use.
    let (verb, action) = if pinned {
        ("pin", "pinned")
    } else {
        ("unpin", "unpinned")
    };
    // GUI `set_session_pinned` parity: an aux id would land in the pinned
    // table as a ghost entry no list can clear (see [`aux_session_error`]).
    if is_aux_session_id(id) {
        return Err(aux_session_error(&format!("sessions {verb}"), id));
    }
    require_existing(&store, id, verb)?;
    if let Err(error) = store.set_pinned(id, pinned) {
        return Err(sidecar_not_persisted(
            verb,
            id,
            "pinned-sessions",
            if pinned { "unpinned" } else { "pinned" },
            &error,
        ));
    }
    // This process boots its own store, so the throttle stamp the unpin
    // cleared (`mark_retention_reconciliation_due`) dies with it: a
    // concurrently running desktop store's stamp is untouched and its next
    // ordinary save could skip reconciliation while the counted history
    // sits over a cap. Reconcile the shared on-disk budget before returning;
    // the GUI command layer takes the same immediate path after unpin/archive.
    // The sweep reads fresh metadata: a desktop activity save that landed
    // between this process's boot and this reconciliation refreshes a
    // record's `updated_at` on disk without changing the filename set, so
    // the boot-time list cache would sort the eviction by stale activity
    // times. A sweep fault is reported to stderr and must not fail the
    // command: the pin write above is already durable.
    if !pinned {
        store.reconcile_retention_with_fresh_metadata("sessions unpin");
        // The reconciliation can evict the freshly unpinned session itself
        // (at the cap it is the oldest counted record again the moment the
        // pin clears). Report the actual outcome instead of a bare success:
        // the record may no longer exist to inspect or restore.
        let mut value = serde_json::json!({ "id": id, "action": action });
        let evicted = record_is_gone(&store, id);
        if evicted {
            value["retention_evicted"] = serde_json::json!(true);
        }
        let human = if evicted {
            format!("{action} {id} (retention evicted this session)")
        } else {
            format!("{action} {id}")
        };
        return Ok(success(render(output, human, &value)));
    }
    let value = serde_json::json!({ "id": id, "action": action });
    Ok(success(render(output, format!("{action} {id}"), &value)))
}

/// True when the session record for `id` is no longer on disk — the shape a
/// retention eviction leaves behind. A read failure counts as present: an
/// unreadable record is not proof of an eviction, and claiming one on a
/// fault would misreport.
fn record_is_gone(store: &SessionStore, id: &str) -> bool {
    // The store owns the `<sessions root>/<id>.json` layout and the
    // fail-closed probe (round-39 review): reuse it instead of hand-mirroring
    // the path here.
    store.durable_session_record_is_absent(id)
}

fn set_hidden(id: &str, hidden: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    // Same verb/participle split as `set_pinned`: a `restore` failure reported
    // itself as `sessions archive(...)` before.
    let (verb, action) = if hidden {
        ("archive", "archived")
    } else {
        ("restore", "restored")
    };
    // Same ghost-entry argument as the pin gate (GUI
    // `set_session_archived` parity).
    if is_aux_session_id(id) {
        return Err(aux_session_error(&format!("sessions {verb}"), id));
    }
    require_existing(&store, id, verb)?;
    // Round-34 P2-6 (restore direction only): un-archiving re-enters the
    // counted population with the record's archived-era age. At the cap the
    // restored record IS the oldest counted record, and the NEXT command's
    // store-open boot sweep would delete the conversation this command is
    // about to restore before `sessions show` ever reads it. Gate BEFORE the
    // hidden state changes: within cap, or when the sweep's victim is
    // provably some other record, proceed (and reconcile immediately after,
    // same duty as unpin); otherwise decline and keep the archive — the
    // durable protection — so the user resolves the capacity explicitly.
    if !hidden {
        match store.restore_from_archive_is_safe(id) {
            Ok(true) => {}
            Ok(false) => {
                return Err(CliError::failed(format!(
                    "sessions {verb}({id}): restoring would push the counted history over the \
                     retention cap with this record as its oldest, so the next store-open sweep \
                     would delete the conversation this command is about to restore; the archive \
                     is kept — resolve the capacity first (delete or archive other sessions)"
                )));
            }
            Err(error) => {
                return Err(CliError::failed(format!(
                    "sessions {verb}({id}): the restore-capacity gate failed, refusing to restore \
                     (the archive is kept): {error:#}"
                )));
            }
        }
    }
    if let Err(error) = store.set_hidden(id, hidden) {
        // Round-34 P1-3: a failed archive is a clean retryable refusal.
        // `set_hidden` persists the hidden protection BEFORE clearing the
        // pin, so this failure leaves the durable pin untouched — the
        // session keeps its retention exemption and no reconciliation may
        // run on this path (the pre-fix "pin cleared, hidden persist failed"
        // compensation is gone together with the ordering that required it).
        return Err(sidecar_not_persisted(
            verb,
            id,
            "hidden-sessions",
            if hidden { "visible" } else { "archived" },
            &error,
        ));
    }
    // `set_hidden(id, true)` is TWO durable writes: it persists the hidden
    // flag first, then clears the pin (`features/sessions/sidecars.rs`, so
    // an archived session cannot keep a pinned slot), and the pin registry
    // is a different file with its own failure mode. Verifying only the
    // hidden flag let a half-landed archive — hidden on disk, still pinned
    // on disk — exit 0, and the stale pin then keeps the session exempt from
    // retention forever. `restore` has no such side effect, so only the
    // archive direction is re-checked.
    // Round-40 review: the half-landed guard protects the DURABLE retention
    // exemption, so it consults the durable registry (file first, booted map
    // as fallback — the reader retention's sweep uses), not
    // `store.is_pinned`'s in-memory cache: a pin the desktop app wrote after
    // this CLI booted never entered that cache, and a failed pin-clear
    // rolls the cache back even when the durable file still holds the pin,
    // so the cache answered "unpinned" for a half-landed archive and let it
    // exit 0. An unreadable registry (None) refuses the report too: claiming
    // success while the durable pin state cannot be verified is the exact
    // half-landed shape this guard exists to catch.
    if hidden {
        match store.durable_pinned_sessions() {
            // The durable registry answers: still pinned -> half-landed.
            Some(pins) => {
                if pins.contains(id) {
                    return Err(sidecar_not_persisted(
                        verb,
                        id,
                        "pinned-sessions",
                        "pinned",
                        "the pin-clear half of the archive did not land",
                    ));
                }
            }
            // Unreadable registry: the pin-clear cannot be verified -
            // refuse rather than claim success over unverifiable durable
            // state.
            None => {
                return Err(sidecar_not_persisted(
                    verb,
                    id,
                    "pinned-sessions",
                    "pinned",
                    "the pinned-sessions registry could not be read, so the pin-clear half of the archive cannot be verified",
                ));
            }
        }
        // The verified pin-clear above is the same exemption transition an
        // unpin is: an archived session still counts toward the retention
        // cap, so the shared on-disk budget is reconciled before returning,
        // on fresh metadata (see `set_pinned` for the rationale). The GUI
        // archive command runs the same immediate reconciliation. A sweep
        // fault is reported to stderr and must not fail the command: both
        // durable writes above have already landed. That reconciliation can evict
        // the just-archived session itself (at the cap it is the oldest
        // counted record the moment its pin clears), so the outcome states
        // it — an `archived` report over a record that no longer exists to
        // list or restore would be a lie by omission.
        store.reconcile_retention_with_fresh_metadata("sessions archive");
    }
    // Round-34 P2-6: the restore direction resolves the capacity immediately
    // too (same duty as unpin/archive): the gate above proved the restored
    // record is not the sweep's victim, so this reconciliation may evict some
    // other oldest counted record — a shared on-disk budget that must not
    // silently wait for the next command's boot sweep. The eviction report
    // below stays truthful for both directions (defensively so for restore:
    // the gate makes an evicted restored record unreachable, and a truthful
    // report beats a silent lie).
    if !hidden {
        store.reconcile_retention_with_fresh_metadata("sessions restore");
    }
    let mut value = serde_json::json!({ "id": id, "action": action });
    let evicted = record_is_gone(&store, id);
    if evicted {
        value["retention_evicted"] = serde_json::json!(true);
    }
    let human = if evicted {
        format!("{action} {id} (retention evicted this session)")
    } else {
        format!("{action} {id}")
    };
    Ok(success(render(output, human, &value)))
}

fn delete(id: &str, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let store = open_store()?;
    // Unknown ids exit 1 like every other sessions command (show/export/
    // rename gate on existence): the store's own delete treats NotFound as
    // success for the GUI cascade, but a CLI caller asking to delete a
    // session that is not there must not be told "deleted".
    //
    // Round-50 review: the gate probes the record file's presence
    // (`durable_session_record_is_absent` — the same fail-closed probe the
    // projects rebind orphan classification and the GUI's delete plumbing
    // use) instead of `require_existing`'s full `load`. The store delete
    // never parses the record (it removes the JSON like the GUI and the
    // CodeWhale session manager do), so a strict load made a corrupt record
    // exit 1 exactly when deletion is most needed. The other
    // `require_existing` callers keep the strict load on purpose: show,
    // folder, timeline, and the sidecar writers cannot do their job without
    // a readable record.
    if store.durable_session_record_is_absent(id) {
        // The record is durably gone: reproduce the load gate's exact
        // NotFound message. The probe guarantees this load fails with
        // NotFound, never a parse error; its `Ok` arm only covers a session
        // created inside the probe→load window, which falls through to the
        // delete the caller asked for.
        if let Err(error) = store.load(id) {
            return Err(crate::support::store_error("sessions", "delete", id, error));
        }
    }
    // The store delete path mirrors the GUI chat-session cascade (session
    // JSON + artifacts directory) and refuses scheduled-run sessions, which
    // the GUI deletes through their automation only.
    store
        .delete(id)
        .map_err(|error| crate::support::store_error("sessions", "delete", id, error))?;
    // Second half of the GUI cascade (`app/commands/sessions.rs` calls
    // `acp_pool.agents().remove(&id)` after a successful chat delete): drop the
    // session's record from `~/.pinvou3/session-agents.json`. `store.delete`
    // only sweeps `sessions/<id>/` (the per-session `code-session.json` sidecar
    // included) — the INDEX record survives it, and the app's boot-time
    // `backfill_missing_code_session_sidecars` runs over exactly
    // "record says code-session, sidecar missing" and re-creates
    // `sessions/<deleted-id>/code-session.json`, resurrecting a directory for a
    // session that no longer exists. `remove_for_second_process` also re-sweeps
    // that sidecar, which is idempotent here.
    //
    // Round-40 review: this process is a second writer of the index, so the
    // removal runs under the store's cross-process section lock with a fresh
    // reload instead of the whole-table `load_or_empty` snapshot (a GUI
    // creation landing inside the window used to be dropped from the index,
    // and a corrupt index used to be persisted back as an empty table). The
    // index file is only consulted when it exists: a `sessions delete` in a
    // home that never ran an ACP session must not be the thing that creates
    // `session-agents.json`.
    // Round-45 review: path-sourcing only — the removal channel re-reads under
    // the lock, so an empty instance that never touches disk avoids printing
    // the app-side "starting empty" stderr line a corrupt index would emit here.
    let agents = SessionAgentStore::empty_without_loading();
    agents.remove_for_second_process(id).map_err(|error| {
        // The transcript is already gone, so this cannot roll back — but it
        // must not be silent either (the next app boot would rebuild the
        // ghost directory). Mirrors the GUI, which also propagates this
        // failure after the delete has committed. A corrupt index refuses
        // here rather than being replaced by an empty-table persist.
        CliError::failed(format!(
            "sessions delete({id}): the session was deleted but its record in {} could not \
             be removed ({error:#}); the desktop app will re-create \
             sessions/{id}/code-session.json on its next start until that record is gone",
            agents.path().display()
        ))
    })?;
    // Round-44 review: the GUI's delete cascade also prunes the session's
    // `projects.json` assignment (the `session_deleted_hook` registered in
    // the desktop composition root); without this the dead id stayed in
    // `projects list` forever in a CLI-only workflow. Mirror the hook
    // best-effort — a persist failure is noted by the store itself and must
    // not fail the delete (the desktop boot's `retain_sessions` reconciles
    // the rest). Same disclosed whole-file store discipline as every
    // `pinvou projects` command.
    pinvou3_lib::features::projects::ProjectStore::boot().forget_session(id);
    let value = serde_json::json!({ "id": id, "action": "deleted" });
    Ok(success(render(output, format!("deleted {id}"), &value)))
}

fn export(
    id: &str,
    format: ExportFormat,
    destination: Option<PathBuf>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let session = store
        .load(id)
        .map_err(|error| crate::support::store_error("sessions", "export", id, error))?;
    // Consumed, not borrowed: an export renders the WHOLE transcript, so the
    // `Value` cannot be narrowed the way `show` narrows its window — but
    // moving the session in lets it be freed as soon as the `Value` exists,
    // instead of being held alive alongside both the `Value` and the rendered
    // `content` string until the end of this function.
    let value = serde_json::to_value(session)
        .map_err(|error| crate::support::store_error("sessions", "export", id, error))?;
    let content = match format {
        ExportFormat::Json => serde_json::to_string_pretty(&value)
            .map_err(|error| crate::support::store_error("sessions", "export", id, error))?,
        ExportFormat::Markdown => render_markdown(id, &value),
    };
    match destination {
        Some(path) => {
            // An existing destination is refused, not overwritten: the
            // transcript store lives in plain files under the same root, so
            // a silent `fs::write` could destroy a stored session (or any
            // other file the user pointed at) with exit 0. `create_new`
            // makes the check and the write one atomic step, so a
            // destination created (or swapped onto a symlink) after a
            // plain exists() probe can no longer be truncated.
            let bytes = content.len();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                // A transcript is the whole conversation — system prompt,
                // every turn, tool calls and their results — so a default
                // umask file (~0644) would publish it to every local user.
                // Same 0600 contract as `code providers export`. Unlike that
                // path no follow-up `set_permissions` is needed: `mode` only
                // applies at create time, and `create_new` guarantees this
                // call is the create (a pre-existing destination is refused
                // below instead of being reused).
                options.mode(0o600);
            }
            // Non-unix: no POSIX mode bits; ACL tightening is out of scope
            // here exactly as it is for `code providers export`.
            //
            // The create and the body write are kept as SEPARATE failures.
            // Fused through `and_then`, the error handler could not tell which
            // of the two failed and still deleted the destination — while only
            // a create this call actually made may be deleted. The
            // classification needed splitting too: `AlreadyExists` is the
            // exclusive-create refusal on unix, but Windows `CREATE_NEW`
            // against an existing DIRECTORY reports ERROR_ACCESS_DENIED
            // (`PermissionDenied`), so the refusal is decided by "the path is
            // already there", with the raw error only as the fallback message.
            let mut file = match options.open(&path) {
                Ok(file) => file,
                Err(error) => {
                    let already_there =
                        error.kind() == std::io::ErrorKind::AlreadyExists || path.exists();
                    return Err(CliError::failed(if already_there {
                        format!(
                            "sessions export({id}): refusing to overwrite {}; choose a \
                             destination that does not exist yet",
                            path.display()
                        )
                    } else {
                        // Nothing was created, so nothing is removed here.
                        format!(
                            "sessions export({id}): cannot create {}: {error}",
                            path.display()
                        )
                    }));
                }
            };
            if let Err(error) = file.write_all(content.as_bytes()) {
                // The exclusive create DID succeed and the body failed
                // (ENOSPC, quota): this call owns the destination, so drop the
                // truncated file — a retry becomes possible and no half-written
                // transcript masquerades as an export. Close the handle first
                // so Windows can unlink it.
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(CliError::failed(format!(
                    "sessions export({id}): cannot write {}: {error}",
                    path.display()
                )));
            }
            let value = serde_json::json!({
                "id": id,
                "format": format.as_str(),
                "output": path.display().to_string(),
                "bytes": bytes,
            });
            Ok(success(render(
                output,
                format!(
                    "exported {id} -> {} ({bytes} bytes)",
                    crate::support::collapse_control_characters(&path.display().to_string())
                ),
                &value,
            )))
        }
        None => {
            let value = serde_json::json!({
                "id": id,
                "format": format.as_str(),
                "content": content,
            });
            // Stdout is a terminal here, and the markdown body is the model's
            // own text (`render_markdown` interleaves role headers with raw
            // message text). Sanitizing at this one boundary covers both
            // formats and leaves `render_markdown` itself verbatim, which is
            // what the `--output PATH` arm and the JSON `content` field above
            // must keep: a file and a JSON string are not a terminal, and an
            // export that silently differs from the stored transcript would
            // be a worse bug than the one being fixed.
            Ok(success(render(
                output,
                crate::support::collapse_block_control_characters(&content),
                &value,
            )))
        }
    }
}

/// Human-readable transcript with role headers, built from the serialized
/// `SavedSession` (messages carry `role` plus tagged `content` blocks).
fn render_markdown(id: &str, value: &serde_json::Value) -> String {
    let meta = |pointer: &str| {
        value
            .pointer(pointer)
            .and_then(|value| value.as_str())
            .unwrap_or("")
    };
    let title = meta("/metadata/title");
    let created = meta("/metadata/created_at");
    let updated = meta("/metadata/updated_at");
    let model = meta("/metadata/model");
    let messages = value
        .get("messages")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = format!(
        "# {title}\n\n- id: {id}\n- created: {created}\n- updated: {updated}\n- model: {model}\n- messages: {}\n",
        messages.len()
    );
    for message in &messages {
        let role = message
            .get("role")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown");
        out.push_str(&format!("\n## {role}\n\n{}\n", message_text(message)));
    }
    out
}

/// Per-turn timing/usage events from `timing_events.jsonl`, tolerating
/// corrupt lines the same way `features::assistant::timing::read_timeline`
/// does: skip anything that is not a JSON object, sort by `timestamp`.
/// Event whitelist from `timing::parse_timeline_line` (base events plus the
/// benchmark observation events the CLI build enables).
fn is_timeline_event(value: &serde_json::Value) -> bool {
    const EVENTS: [&str; 14] = [
        "user_start",
        "assistant_done",
        "context_snapshot",
        "model_recovery",
        "model_recovery_terminal",
        "engine_turn_started",
        "first_message_delta",
        "first_tool_call_started",
        "first_tool_call_completed",
        "turn_started",
        "first_delta",
        "tool_call_started",
        "tool_call_completed",
        "model_request_metric",
    ];
    // (The `is_object` half of the old conjunction is implied: `Value::get`
    // with a string key answers `None` for every non-object value, so the
    // predicates below already reject them.)
    value
        .get("turn_id")
        .and_then(|v| v.as_str())
        .is_some_and(|turn| !turn.trim().is_empty())
        && value
            .get("event")
            .and_then(|v| v.as_str())
            .is_some_and(|event| EVENTS.contains(&event))
        && value.get("timestamp").and_then(|v| v.as_i64()).is_some()
        && value
            .get("ts")
            .and_then(|v| v.as_str())
            .is_some_and(|ts| !ts.trim().is_empty())
}

fn timeline(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    // A missing sidecar and a missing session both read as empty output, so
    // gate on the session like list/show do.
    require_existing(&open_store()?, id, "timeline")?;
    let path = pinvou3_lib::platform::paths::session_timing_events(id);
    let mut events = Vec::new();
    match std::fs::File::open(&path) {
        Ok(file) => {
            // Same 32 MiB cap as `timing::read_timeline` (crate-private): a
            // runaway sidecar must not be read fully into memory. The file
            // may grow after the metadata check, so the limit is re-checked
            // per line like the GUI reader does.
            const MAX_TIMING_FILE_BYTES: u64 = 32 * 1024 * 1024;
            let file_len = file
                .metadata()
                .map_err(|error| {
                    CliError::failed(format!(
                        "sessions timeline({id}): cannot stat {}: {error}",
                        path.display()
                    ))
                })?
                .len();
            if file_len > MAX_TIMING_FILE_BYTES {
                return Err(CliError::failed(format!(
                    "sessions timeline({id}): timing sidecar too large: {file_len} bytes \
                     (limit {MAX_TIMING_FILE_BYTES})"
                )));
            }
            let mut bytes_read = 0_u64;
            for line in std::io::BufReader::new(file).lines() {
                let line = line.map_err(|error| {
                    CliError::failed(format!(
                        "sessions timeline({id}): cannot read {}: {error}",
                        path.display()
                    ))
                })?;
                bytes_read = bytes_read.saturating_add(line.len() as u64 + 1);
                if bytes_read > MAX_TIMING_FILE_BYTES {
                    return Err(CliError::failed(format!(
                        "sessions timeline({id}): timing sidecar grew beyond \
                         {MAX_TIMING_FILE_BYTES} bytes while reading"
                    )));
                }
                // Same line contract as `timing::parse_timeline_line`
                // (this crate builds pinvou3-lib with benchmark-hooks, so
                // the observation events are part of the whitelist):
                // non-empty turn_id, known event, integer timestamp,
                // non-empty ts. The GUI reader drops anything else, and so
                // must the CLI — a stray JSON object would otherwise sort to
                // the front of the timeline.
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line)
                    && is_timeline_event(&value)
                {
                    events.push(value);
                }
            }
            // `is_timeline_event` already required an integer `timestamp` on
            // every event it admitted, so the `unwrap_or(0)` fallback below
            // is unreachable.
            events.sort_by_key(|event| {
                event
                    .get("timestamp")
                    .and_then(|value| value.as_i64())
                    .unwrap_or(0)
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CliError::failed(format!(
                "sessions timeline({id}): cannot read {}: {error}",
                path.display()
            )));
        }
    }
    // Every cell comes out of the JSONL sidecar, which is only as trustworthy
    // as whatever wrote it: `event` is whitelisted above but `ts`, `turn_id`
    // and `status` are free strings. One embedded tab or newline would add a
    // column or split a row, so each cell goes through the column collapse.
    let cell = |event: &serde_json::Value, key: &str, fallback: &str| {
        crate::support::collapse_control_characters(
            event
                .get(key)
                .and_then(|value| value.as_str())
                .unwrap_or(fallback),
        )
    };
    let human = join_rows(&events, |event| {
        format!(
            "{}\t{}\t{}\t{}",
            cell(event, "ts", ""),
            cell(event, "event", ""),
            cell(event, "turn_id", ""),
            cell(event, "status", "-"),
        )
    });
    let value = serde_json::json!({ "id": id, "events": events });
    Ok(success(render(output, human, &value)))
}

/// Read-only subagent transcript listing: the exact
/// `features::multiagent::transcripts::list` call the GUI
/// `list_subagent_transcripts` command makes, with the session ledger root
/// (the GUI's `session_state_root`) and no live-engine epoch.
fn subagents(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    require_existing(&store, id, "subagents")?;
    let ledger = store
        .ledger_root(id)
        .map_err(|error| crate::support::store_error("sessions", "subagents", id, error))?;
    let summaries = pinvou3_lib::features::multiagent::transcripts::list(&ledger, None)
        .map_err(|error| crate::support::store_error("sessions", "subagents", id, error))?;
    let human = join_rows(&summaries, |summary| {
        let state = if !summary.has_transcript {
            "queued"
        } else if summary.failed {
            // Every terminal non-success lands here — failed, cancelled and
            // interrupted alike — because the foundation defines
            // `failed = done && status != Completed`
            // (`features/multiagent/transcripts.rs`), so `failed` already
            // implies `done` and there is no second `failed` arm to reach.
            // The human column prints the foundation's own status name
            // rather than flattening all three into "failed"; the fallback
            // is the interrupted projection, which is what a listing with
            // no live engine (this CLI) reports for a worker that never
            // reached a terminal status.
            summary.status.as_deref().unwrap_or("interrupted")
        } else if summary.blocked {
            "blocked"
        } else if summary.done {
            "done"
        } else {
            "running"
        };
        // `objective` is verbatim from the model's own `agent` tool call
        // and `error` carries whatever the failing worker reported, so
        // both are untrusted here. They are also the two rightmost cells
        // of a tab-separated row: an embedded tab would invent a fifth
        // column and a newline would turn one subagent into two rows, so
        // the whole row goes through the column collapse (agent_id and
        // state included — the row contract must not depend on which
        // cell happened to be machine-made).
        let cell = crate::support::collapse_control_characters;
        format!(
            "{}\t{}\t{}\t{}",
            cell(&summary.agent_id),
            cell(state),
            cell(summary.objective.as_deref().unwrap_or("-")),
            cell(summary.error.as_deref().unwrap_or("-")),
        )
    });
    // A failed serialization is a host failure, not an empty roster: telling
    // a script "no subagents dispatched" when the listing could not be
    // rendered turns a reportable error into a wrong answer (same propagation
    // as `show` and `export` above).
    let serialized = serde_json::to_value(&summaries)
        .map_err(|error| crate::support::store_error("sessions", "subagents", id, error))?;
    let value = serde_json::json!({ "id": id, "subagents": serialized });
    Ok(success(render(output, human, &value)))
}

/// Same folder the GUI `reveal_session_folder` resolves: scheduled-run
/// sessions have no per-session runtime directory, so their shared task
/// workspace (the ledger root) is the folder; chat sessions map to
/// `sessions_root()/<id>`.
fn folder(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    // Validate the sandbox-home contract before touching the store so a bad
    // PINVOU3_HOME is refused instead of resolving session paths against the
    // current working directory.
    let home = sandbox_home()?;
    let store = open_store()?;
    require_existing(&store, id, "folder")?;
    let path = if store.scheduled_profile(id).is_some() {
        store
            .ledger_root(id)
            .map_err(|error| crate::support::store_error("sessions", "folder", id, error))?
    } else {
        home.join("sessions").join(id)
    };
    // Round-50 review: the folder path is derived from the sandbox home and
    // the session id, so a hostile-but-legal home directory name (POSIX
    // filenames may carry `\t`/ESC) would reach the terminal raw. The human
    // line goes through the same column collapse as every other
    // user-controlled cell in this family (list's id/title, export's
    // destination); JSON keeps the verbatim path.
    let value = serde_json::json!({ "id": id, "path": path.display().to_string() });
    Ok(success(render(
        output,
        crate::support::collapse_control_characters(&path.display().to_string()),
        &value,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CliCommand, parse_args};

    fn parse(arguments: &[&str]) -> Result<SessionsCommand, CliError> {
        let mut owned: Vec<String> = arguments.iter().map(|value| value.to_string()).collect();
        // arguments start at the subcommand token; parse_args strips argv[0].
        owned.insert(0, "sessions".to_owned());
        owned.insert(0, "pinvou".to_owned());
        match parse_args(&owned)?.command() {
            CliCommand::Sessions(command) => Ok(command.clone()),
            _other => panic!(
                "parsed an unexpected command family; the fixture argv does not match the test"
            ),
        }
    }

    #[test]
    fn rename_accepts_titles_containing_flags_but_not_flag_shaped_ones() {
        // A title that merely CONTAINS "--" is legitimate text; this
        // acceptance previously existed only as a comment — pin it.
        assert_eq!(
            parse(&["rename", "s-1", "War", "and", "Peace --", "annotated"]).unwrap(),
            SessionsCommand::Rename {
                id: "s-1".into(),
                title: "War and Peace -- annotated".into(),
            }
        );
        // A title that LOOKS like a flag is rejected as a usage error; the
        // message must not pretend quoting could help (the shell strips
        // quotes before argv).
        let error = parse(&["rename", "s-1", "--limit"]).unwrap_err();
        assert!(error.to_string().contains("plain title"), "{error}");
    }

    #[test]
    fn export_usage_discloses_the_global_output_collision() {
        // `sessions export --output json` silently flips the GLOBAL output
        // mode to json instead of writing a file named "json"; the export
        // usage text must surface the ./ workaround at the point of
        // invocation instead of leaving it as a lib.rs code comment.
        let error = parse(&["export"]).unwrap_err();
        assert_eq!(error.exit_code(), crate::ExitCode::Usage);
        assert!(error.to_string().contains("--output ./json"), "{error}");
    }

    #[test]
    fn rename_usage_discloses_the_global_output_collision() {
        // `sessions rename s-1 see --output json now` used to lose two words
        // of the title to the global --output scan (which stripped the pair
        // from ANYWHERE in argv) and store "see now" with exit 0. The scan
        // now claims the mode only at a legal global flag position (the
        // leading run / the very end of the line); a pair still visible in
        // the title has title words after it, so rename refuses it: exit 2,
        // nothing stored.
        let error = parse(&["rename", "s-1", "see", "--output", "json", "now"])
            .expect_err("a title containing a global flag pair must be refused");
        assert_eq!(error.exit_code(), crate::ExitCode::Usage, "{error}");
        assert!(
            error
                .to_string()
                .contains("cannot accept a title containing"),
            "the refusal must name the pair rule: {error}"
        );
        // The other legal spelling of the same request (pair at the END of
        // the line) still works: mode applied, title from the words before.
        assert_eq!(
            parse(&["rename", "s-1", "see", "--output", "json"]).unwrap(),
            SessionsCommand::Rename {
                id: "s-1".into(),
                title: "see".into(),
            }
        );
        for arguments in [vec!["rename", "s-1"], vec!["rename", "s-1", "--limit"]] {
            let error = parse(&arguments).expect_err("a usage error");
            assert_eq!(error.exit_code(), crate::ExitCode::Usage, "{arguments:?}");
            assert!(
                error
                    .to_string()
                    .contains("refused rather than silently edited"),
                "{arguments:?} must disclose the --output collision rule: {error}"
            );
        }
    }

    #[test]
    fn parses_every_subcommand() {
        assert_eq!(
            parse(&["list"]).unwrap(),
            SessionsCommand::List {
                archived: false,
                limit: None,
            }
        );
        assert_eq!(
            parse(&["list", "--archived", "--limit", "5"]).unwrap(),
            SessionsCommand::List {
                archived: true,
                limit: Some(5),
            }
        );
        assert_eq!(
            parse(&["show", "s-1"]).unwrap(),
            SessionsCommand::Show {
                id: "s-1".into(),
                last: None,
                full: false,
            }
        );
        assert_eq!(
            parse(&["show", "s-1", "--last", "3", "--full"]).unwrap(),
            SessionsCommand::Show {
                id: "s-1".into(),
                last: Some(3),
                full: true,
            }
        );
        assert_eq!(
            parse(&["rename", "s-1", "new", "title"]).unwrap(),
            SessionsCommand::Rename {
                id: "s-1".into(),
                title: "new title".into(),
            }
        );
        for (name, expected) in [
            ("pin", SessionsCommand::Pin { id: "s-1".into() }),
            ("unpin", SessionsCommand::Unpin { id: "s-1".into() }),
            ("archive", SessionsCommand::Archive { id: "s-1".into() }),
            ("restore", SessionsCommand::Restore { id: "s-1".into() }),
        ] {
            assert_eq!(parse(&[name, "s-1"]).unwrap(), expected, "{name}");
        }
        assert_eq!(
            parse(&["delete", "s-1", "--yes"]).unwrap(),
            SessionsCommand::Delete {
                id: "s-1".into(),
                yes: true,
            }
        );
        // --yes stays parseable-but-unconfirmed: the exit-2 contract is
        // enforced by support::require_yes at execute time.
        assert_eq!(
            parse(&["delete", "s-1"]).unwrap(),
            SessionsCommand::Delete {
                id: "s-1".into(),
                yes: false,
            }
        );
        assert_eq!(
            parse(&["export", "s-1"]).unwrap(),
            SessionsCommand::Export {
                id: "s-1".into(),
                format: ExportFormat::Markdown,
                output: None,
            }
        );
        assert_eq!(
            parse(&["export", "s-1", "--format", "json", "--output", "out.json"]).unwrap(),
            SessionsCommand::Export {
                id: "s-1".into(),
                format: ExportFormat::Json,
                output: Some(PathBuf::from("out.json")),
            }
        );
        assert_eq!(
            parse(&["timeline", "s-1"]).unwrap(),
            SessionsCommand::Timeline { id: "s-1".into() }
        );
        assert_eq!(
            parse(&["subagents", "s-1"]).unwrap(),
            SessionsCommand::Subagents { id: "s-1".into() }
        );
        assert_eq!(
            parse(&["folder", "s-1"]).unwrap(),
            SessionsCommand::Folder { id: "s-1".into() }
        );
    }

    /// Usage rejections, each pinned to the reason it is rejected FOR.
    ///
    /// The fixtures start at the SUBCOMMAND token: `parse` prepends
    /// "pinvou" and "sessions" itself. Spelling the family again here would
    /// double-prefix every argv into `pinvou sessions sessions …`, which
    /// dies on the unknown-subcommand arm before reaching the shape under
    /// test — twenty cases passing for one wrong reason. The expected
    /// message fragment is what keeps that from silently happening again:
    /// exit code 2 alone cannot tell the two failures apart.
    #[test]
    fn rejects_invalid_usage_with_exit_code_two() {
        let invalid: [(Vec<&str>, &str); 20] = [
            (vec![], "usage: pinvou sessions"),
            (vec!["bogus"], "usage: pinvou sessions"),
            (vec!["list", "--bogus"], "unsupported sessions option"),
            (
                vec!["list", "--limit", "0"],
                "sessions --limit must be a positive integer",
            ),
            (
                vec!["list", "--limit", "x"],
                "sessions --limit must be a positive integer",
            ),
            (
                vec!["list", "--limit"],
                "sessions option --limit requires a value",
            ),
            (
                vec!["list", "--archived", "--archived"],
                "duplicate sessions option --archived",
            ),
            (vec!["show"], "requires a session id"),
            (vec!["show", "s-1", "--nope"], "unsupported sessions option"),
            (
                vec!["show", "s-1", "--last"],
                "sessions option --last requires a value",
            ),
            (vec!["rename"], "requires a session id"),
            (vec!["rename", "s-1"], "sessions rename requires a title"),
            (
                vec!["rename", "s-1", "   "],
                "sessions rename requires a title",
            ),
            (vec!["pin"], "requires a session id"),
            (
                vec!["pin", "s-1", "--extra"],
                "sessions pin accepts no options",
            ),
            (
                vec!["delete", "s-1", "--nope"],
                "unsupported sessions option",
            ),
            (
                vec!["export", "s-1", "--format", "html"],
                "sessions export --format must be markdown or json",
            ),
            (
                vec!["export", "s-1", "--format"],
                "sessions option --format requires a value",
            ),
            (vec!["timeline"], "requires a session id"),
            (
                vec!["timeline", "s-1", "--full"],
                "sessions timeline accepts no options",
            ),
        ];
        for (arguments, expected) in invalid {
            let error = parse(&arguments).expect_err(arguments.join(" ").as_str());
            assert_eq!(error.exit_code(), crate::ExitCode::Usage, "{arguments:?}");
            assert!(
                error.to_string().contains(expected),
                "{arguments:?} was rejected for the wrong reason: {error}"
            );
        }
    }

    /// The transcript sanitizer must keep the layout of the output it
    /// protects: a transcript dump is meant to span lines and to indent, so
    /// collapsing `\n`/`\t` the way the column sanitizer does would destroy
    /// the very thing the caller asked to read. Everything else in the
    /// control range — ESC above all, plus CR, which redraws the current
    /// line and can hide earlier output — must not reach the terminal.
    #[test]
    fn transcript_sanitizer_keeps_layout_and_drops_escapes() {
        assert_eq!(
            crate::support::collapse_block_control_characters("line1\n\tindented\n"),
            "line1\n\tindented\n"
        );
        assert_eq!(
            crate::support::collapse_block_control_characters("safe\x1b[2J\x1b]0;pwned\x07done"),
            "safe [2J ]0;pwned done"
        );
        assert_eq!(
            crate::support::collapse_block_control_characters("visible\rhidden"),
            "visible hidden"
        );
        // Non-control text, including multi-byte characters, is untouched.
        assert_eq!(
            crate::support::collapse_block_control_characters("已完成 — ok"),
            "已完成 — ok"
        );
        // Bidi overrides/isolates and zero-width joiners are invisible but
        // reorder or glue text (Trojan-Source class): the shared block
        // sanitizer must drop them, not just C0/C1 — this is the exact hole
        // the pre-fix local copy had.
        assert_eq!(
            crate::support::collapse_block_control_characters(
                "safe\u{202E}txt\u{2066}x\u{2069}\u{200D}end"
            ),
            "safe txt x  end"
        );
    }
}
