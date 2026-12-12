//! `projects` family: the project layer (logical session grouping),
//! mirroring `pinvou3-app/src-tauri/src/app/commands/projects.rs`.
//!
//! Every operation calls the same `pinvou3_lib::features` store methods the
//! GUI commands call (`list`, `create_project`, `update_project`,
//! `delete_project`, `move_session_to_project`, `assignments_snapshot`,
//! `assigned_session_ids`, and for `rebind`: `begin_rebind`,
//! `plan_rebind_roots`, `rebind_roots`, `rebind_source_display`,
//! `SessionAgentStore::rebind_workspace_prefix`,
//! `SessionStore::plan_rebind_workspace_bindings` +
//! `SessionStore::apply_rebind_workspace_bindings` (the split forms both
//! surfaces drive), `SessionStore::set_workspace`). The list JSON is a
//! CLI-shaped superset of the GUI wire DTO: the GUI's `ProjectListItem`
//! omits the `created_at`/`updated_at` timestamps from the wire (its
//! per-root `available` field is part of the wire DTO — restored by
//! #463's round-14 review), while the CLI renders them (`id`, `name`,
//! `roots` with per-root `path`, `position`, `available`, `created_at`,
//! `updated_at`, `assigned_session_count`) plus the full `assignments` map.
//! Additive only: every GUI field name is preserved. Pure storage: no Tauri
//! host, no engine.
//!
//! The per-root `available` field costs one `stat(2)` per root per list row
//! on both surfaces. See [`project_item`] for why that is kept and why it
//! is not memoized.
//!
//! Headless deviations, disclosed:
//! - `move` always passes `add_workspace_root = None`: folding the session's
//!   bound workspace folder into the target roots resolves through the
//!   desktop app's ACP pool, which a one-shot CLI does not boot.
//! - `move` without a project id writes the store's explicit-ungroup entry,
//!   which is irreversible to "auto-grouped" on either surface, so it is
//!   gated the way the GUI gates it: the session must currently RESOLVE to a
//!   project. Tier 1 of that resolution is the store's own assignments map;
//!   tier 2 (auto-grouping by the session's bound workspace directory) lives
//!   only in the frontend and is reproduced in [`resolved_project_id`], with
//!   its one deviation documented on [`path_is_under_root`].
//! - The GUI can set a project's roots back to the empty list through
//!   `update_project`; the CLI mirrors that with `projects update
//!   --clear-roots` (bare `--root` absence keeps the current roots).
//! - `move` keeps the GUI's product decision that assignments only accept
//!   chat sessions (scheduled-run sessions are managed from Scheduled), and
//!   still resolves existence through a real `SessionStore::load` FIRST:
//!   `session_kind` now runs a strict record gate (id validation plus an
//!   on-disk `is_file` check) and fails an unknown id instead of reporting
//!   Chat for it, but its failure is classification-shaped, while this
//!   surface's contract (and the GUI's move dialog) is the curated "does not
//!   exist" failure naming the session — see the call site in [`move_session`].
//! - `rebind` is the storage half of the GUI's `rebind_workspace_root`
//!   (the broken-link repair after a project directory moved): the same
//!   store writes through the same public store APIs and under the same
//!   rebind gate — codex lane (`session-agents.json` index + code-session
//!   sidecars, including off-index orphans), plain-chat lane
//!   (`workspace-binding.json` sidecars + legacy global table), SavedSession
//!   metadata replay, baseline recapture, and project roots last. What is
//!   NOT reproducible headless is the desktop-process half, disclosed on the
//!   success report's stderr note (early-aborted runs exit 1/2 before any
//!   note): the active-turn fence, the post-migration
//!   busy recheck and the idle-gated runtime eviction need the app's
//!   `AcpPool`/`EnginePool`, so a live desktop app's active turns against
//!   the old directory are not reclaimed from here — close the app or
//!   re-run the rebind from the desktop for that half. `--yes` is required
//!   unconditionally, which subsumes the GUI's confirm-existing escalation
//!   (the GUI demands strong confirmation only while the old directory
//!   still exists); the dialog's post-busy retry plumbing
//!   (`previous_post_busy_session_ids`) has no headless counterpart. The
//!   GUI's pre-rewrite plain-lane snapshot and its post-pass fence rescan
//!   live behind `pub(crate)` store helpers, so the metadata replay is
//!   driven by the lanes' outcomes (what each rewrote, plus what each
//!   reported failed) instead of a pre-rewrite snapshot: every pre-existing
//!   under-`from` binding still reaches the report through the rebound or
//!   failed arm, only by a different route. What the GUI covered with its
//!   pre-rewrite snapshot — the to-lane retry population — IS reproduced
//!   post-rewrite (both scan helpers are reachable): a binding already
//!   under the destination whose SavedSession metadata still names another
//!   workspace is an earlier run's unfinished half, and without folding it
//!   in a rerun would claim `rebound 0 (0 failed)` while the stale metadata
//!   survived.
//!
//! Error copy: the feature's own error strings are English and pass through
//! prefixed with `projects <subcommand>`; unknown ids and operational
//! failures exit 1, usage errors exit 2, and the destructive `delete`, the
//! irreversible ungrouping `move`, and the wholesale `rebind` all require
//! `--yes` before any store access (deleting a project never deletes
//! sessions — affected code-session members get the explicit-None
//! tombstone, plain bindings are unassigned; round-38 minor 13 wording
//! fix to match the tombstone semantics the delete path documents).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::support::{render, require_yes, sandbox_home, success};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::codex_acp::{SessionAgentStore, validate_codex_project_workspace};
use pinvou3_lib::features::projects::{
    Project, ProjectStore, RebindRootsError, rebind_source_display,
};
use pinvou3_lib::features::sessions::{SessionKind, SessionStore};

const USAGE: &str = "usage: pinvou projects <list|create|update|delete|move|rebind>";

/// Disclosure carried by every `projects move` usage error, because the
/// asymmetry is not guessable from the command shape: omitting the project id
/// does not "clear" the assignment back to its default, it writes an EXPLICIT
/// ungroup entry (`store.rs`: "null = 显式移出，阻止自动归组复活") whose whole
/// purpose is to stop auto-grouping from putting the session back. Nothing in
/// either surface turns that entry back into "no entry": `delete_project`
/// only filters assignments that name a project, and `forget_session` /
/// `retain_sessions` only fire when the session itself is deleted. The only
/// way out is another `move <session> <project>`.
const MOVE_UNGROUP_NOTE: &str = "note: `projects move <session>` without a project id writes an \
EXPLICIT ungroup that permanently opts the session out of auto-grouping; it cannot be reverted \
to \"grouped automatically\" — only another `projects move <session> <project>` overwrites it, \
and it requires --yes";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectsCommand {
    List,
    Create {
        name: String,
        roots: Vec<PathBuf>,
    },
    Update {
        id: String,
        name: Option<String>,
        roots: Option<Vec<PathBuf>>,
    },
    Delete {
        id: String,
        yes: bool,
    },
    Move {
        session_id: String,
        project_id: Option<String>,
        yes: bool,
    },
    Rebind {
        from: PathBuf,
        to: PathBuf,
        yes: bool,
    },
}

/// Flags that carry a value, per subcommand. `--root` is the one repeatable
/// flag (the GUI create/update take a root list), so it is pre-extracted
/// before the single-use flags go through the shared parser. `create` and
/// `update` both accept exactly `--name`.
const NAME_OPTIONS: &[&str] = &["--name"];
const UPDATE_FLAGS: &[&str] = &["--clear-roots"];

/// Boolean (valueless) flags, per subcommand. `delete`, `move` and `rebind`
/// all gate on exactly `--yes`.
const YES_FLAGS: &[&str] = &["--yes"];

pub fn parse(values: &[String]) -> Result<ProjectsCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    let rest = &values[2..];
    match subcommand.as_str() {
        "list" => {
            parse_flags(rest, &[], &[])?;
            Ok(ProjectsCommand::List)
        }
        "create" => {
            let (rest, roots) = extract_roots(rest)?;
            let (options, _) = parse_flags(&rest, NAME_OPTIONS, &[])?;
            let name = crate::support::family_option(&options, "--name")
                .ok_or_else(|| CliError::usage("projects create requires --name N"))?
                .to_owned();
            if name.trim().is_empty() {
                return Err(CliError::usage("projects create --name must not be empty"));
            }
            Ok(ProjectsCommand::Create { name, roots })
        }
        "update" => {
            let id = require_id(rest.first(), "update")?;
            let (rest, roots) = extract_roots(&rest[1..])?;
            let (options, flags) = parse_flags(&rest, NAME_OPTIONS, UPDATE_FLAGS)?;
            let name = crate::support::family_option(&options, "--name");
            if name.is_some_and(|name| name.trim().is_empty()) {
                return Err(CliError::usage("projects update --name must not be empty"));
            }
            // `--clear-roots` expresses the GUI's Some([]) (drop every root):
            // bare `--root` absence still means "keep the current roots", so
            // the two forms are exclusive by construction.
            let roots = if flags.contains(&"--clear-roots") {
                if !roots.is_empty() {
                    return Err(CliError::usage(
                        "projects update: pass either --root values or --clear-roots, not both",
                    ));
                }
                Some(Vec::new())
            } else if roots.is_empty() {
                None
            } else {
                Some(roots)
            };
            Ok(ProjectsCommand::Update {
                id,
                name: name.map(str::to_owned),
                roots,
            })
        }
        "delete" => {
            let id = require_id(rest.first(), "delete")?;
            let (_, flags) = parse_flags(&rest[1..], &[], YES_FLAGS)?;
            Ok(ProjectsCommand::Delete {
                id,
                yes: flags.contains(&"--yes"),
            })
        }
        "move" => {
            let session_id = require_id(rest.first(), "move")?;
            // Split the session-id tail into the project positional and the
            // flag region, positional first like every sibling subcommand
            // (delete/show parse their flags after the id). Omitting the
            // project id is the ungroup form — the store's None arm, the
            // same entry the GUI's move picker offers as ungrouped. Its
            // remaining tokens are only `--yes`; with a project id the line
            // ends there. What the None arm WRITES is irreversible, so every
            // usage error on this lane carries the disclosure.
            let (project_id, flag_tail): (Option<String>, &[String]) = match rest.get(1) {
                // No project id: ungroup form, all remaining tokens are flags.
                None => (None, &rest[1..]),
                // The confirmation flag is the only legal non-positional
                // after the session id, but a flag BEFORE the positional
                // (`--yes prj-1`) is malformed.
                Some(token) if token == "--yes" => match rest.get(2) {
                    Some(_) => {
                        return Err(CliError::usage(format!(
                            "projects move: invalid project id\n{MOVE_UNGROUP_NOTE}"
                        )));
                    }
                    None => (None, &rest[1..]),
                },
                // Explicit empty or other flag-shaped project token.
                Some(id) if id.is_empty() || id.starts_with("--") => {
                    return Err(CliError::usage(format!(
                        "projects move: invalid project id\n{MOVE_UNGROUP_NOTE}"
                    )));
                }
                // A project id: the line ends there, no flags this form takes.
                Some(id) => {
                    if rest.len() > 2 {
                        return Err(CliError::usage(format!(
                            "projects move accepts no options\n{MOVE_UNGROUP_NOTE}"
                        )));
                    }
                    (Some(id.clone()), &[])
                }
            };
            let (_, flags) = parse_flags(flag_tail, &[], YES_FLAGS)?;
            Ok(ProjectsCommand::Move {
                session_id,
                project_id,
                yes: flags.contains(&"--yes"),
            })
        }
        "rebind" => {
            // Two path positionals, flags after them like every sibling
            // subcommand. A flag-shaped token before a positional is
            // malformed (the shared parser would otherwise eat it as a
            // flag), but an EMPTY positional parses through: the
            // execute-level validation mirrors the GUI command's rules
            // verbatim and its message is the single place that names
            // empty, relative and filesystem-root `from` alike.
            let from = rest
                .first()
                .ok_or_else(|| CliError::usage("projects rebind <from> <to> are required"))?;
            if from.starts_with("--") {
                return Err(CliError::usage(format!(
                    "projects rebind: expected a path, got flag-shaped {from:?}"
                )));
            }
            let from = PathBuf::from(from);
            let to = rest
                .get(1)
                .ok_or_else(|| CliError::usage("projects rebind <from> <to> are required"))?;
            if to.starts_with("--") {
                return Err(CliError::usage(format!(
                    "projects rebind: expected a path, got flag-shaped {to:?}"
                )));
            }
            let to = PathBuf::from(to);
            let (_, flags) = parse_flags(&rest[2..], &[], YES_FLAGS)?;
            Ok(ProjectsCommand::Rebind {
                from,
                to,
                yes: flags.contains(&"--yes"),
            })
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

/// Pre-extracts the repeatable `--root PATH` flags the shared single-use
/// parser cannot express; remaining tokens flow into `parse_family_flags`
/// and malformed `--root` values reproduce the shared parser's error copy.
fn extract_roots(values: &[String]) -> Result<(Vec<String>, Vec<PathBuf>), CliError> {
    let mut rest = Vec::new();
    let mut roots = Vec::new();
    let mut index = 0;
    while index < values.len() {
        if values[index] == "--root" {
            let value = values
                .get(index + 1)
                .ok_or_else(|| CliError::usage("projects option --root requires a value"))?;
            if value.is_empty() || value.starts_with("--") {
                return Err(CliError::usage("projects option --root requires a value"));
            }
            roots.push(PathBuf::from(value));
            index += 2;
            continue;
        }
        rest.push(values[index].clone());
        index += 1;
    }
    Ok((rest, roots))
}

fn require_id(value: Option<&String>, subcommand: &str) -> Result<String, CliError> {
    // Shared guard (`support::require_family_id`, which carries the
    // flag-shaped-id rationale, including the `require_yes` misdirection it
    // avoids); both messages name the subcommand: "projects {subcommand}
    // requires an id" / "projects {subcommand}: expected an id, got
    // flag-shaped …".
    let prefix = format!("projects {subcommand}");
    crate::support::require_family_id(value, &prefix, &prefix, "an id")
}

/// Shared implementation in `support::parse_family_flags`; `family`
/// only names this family in error messages.
fn parse_flags<'a>(
    values: &'a [String],
    value_flags: &[&str],
    boolean_flags: &[&str],
) -> Result<crate::support::FamilyFlags<'a>, CliError> {
    crate::support::parse_family_flags(values, value_flags, boolean_flags, "projects")
}

// ─────────────────────────────── execute ───────────────────────────────

pub fn execute(command: ProjectsCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    match command {
        ProjectsCommand::List => list(output),
        ProjectsCommand::Create { name, roots } => create(&name, roots, output),
        ProjectsCommand::Update { id, name, roots } => update(&id, name, roots, output),
        ProjectsCommand::Delete { id, yes } => delete(&id, yes, output),
        ProjectsCommand::Move {
            session_id,
            project_id,
            yes,
        } => move_session(&session_id, project_id.as_deref(), yes, output),
        ProjectsCommand::Rebind { from, to, yes } => rebind(&from, &to, yes, output),
    }
}

fn project_error(context: &str, error: impl std::fmt::Display) -> CliError {
    CliError::failed(format!("projects {context}: {error:#}"))
}

fn open_store() -> Result<ProjectStore, CliError> {
    // Same absolute-path contract as the other families: a relative
    // PINVOU3_HOME would silently resolve against the cwd. The store boot
    // itself never fails (corrupt files degrade to the empty state).
    sandbox_home()?;
    Ok(ProjectStore::boot())
}

fn open_session_store() -> Result<SessionStore, CliError> {
    sandbox_home()?;
    let sessions = crate::support::boot_session_store()?;
    // Both callers of this constructor are the family's store-rewriting
    // lanes (`move`, `rebind`), so the legacy binding-table convergence the
    // GUI gets from its process-startup boot must run here too: plain
    // `boot()` deliberately skips the migration (it is the secondary-store
    // constructor), and a one-shot CLI process's first open IS its process
    // startup. Without it, the rebind's wholesale legacy-table rewrite
    // would publish `cache ∪ plan` from a cache that never saw the legacy
    // entries — silently dropping legacy-format-only bindings (including
    // ones unrelated to the rebind) while reporting success. Round-50
    // review: a table this process failed to read or parse is left
    // untouched by two mechanisms, neither a stored flag — the migration
    // returns early on a read or parse failure and keeps the file as-is
    // (workspace_bindings.rs "refuses to touch a table it cannot parse"),
    // and the rebind's wholesale rewrite goes through the typed sync whose
    // `REBIND_LEGACY_TABLE_CORRUPT` refusal aborts the run with nothing
    // moved when the per-run re-check also fails to parse.
    sessions.migrate_legacy_session_workspaces();
    Ok(sessions)
}

/// One list row in the GUI `ProjectListItem` shape: the stored project with
/// per-root availability and the explicit member count (`from_project`).
///
/// Cost of the `available` field, at the point of action: `is_dir()` is one
/// `stat(2)` per root per row on BOTH surfaces — the GUI's wire DTO carries
/// the same field (restored by #463's round-14 review, `ProjectRootStatus`)
/// and pays the same stat; only the timestamps are omitted from the wire.
/// On a network mount each of those stats can
/// block for as long as the mount takes to answer, so a `projects list` over
/// an unreachable NFS/SMB root is as slow as the mount, not as slow as the
/// store. The headless CLI keeps the field — a headless caller has no other way
/// to learn a root went missing — and it is NOT memoized across rows on
/// purpose: `validate_roots` rejects a root that is the same as, or nested
/// under, a root of any other project, so no two rows in one listing can ever
/// stat the same path and a cache would only add bookkeeping.
///
/// A serialization failure is propagated rather than degraded to
/// `json!({})`/`json!([])`: that placeholder answers a caller's `.id` with
/// `null` under exit 0, which is a successful WRONG answer — the same rule
/// `personas::summary_value` spells out, applied here so the PR has one rule.
fn project_item(
    project: &Project,
    assigned_session_count: usize,
    context: &str,
) -> Result<serde_json::Value, CliError> {
    let roots = project
        .roots
        .iter()
        .map(|path| {
            serde_json::json!({
                "path": path.display().to_string(),
                "available": path.is_dir(),
            })
        })
        .collect::<Vec<_>>();
    let mut item = serde_json::to_value(project)
        .map_err(|error| CliError::failed(format!("projects {context}: {error}")))?;
    // Already `Vec<Value>`: wrapping it directly skips a `to_value` round-trip
    // that could only ever succeed.
    item["roots"] = serde_json::Value::Array(roots);
    item["assigned_session_count"] = serde_json::json!(assigned_session_count);
    Ok(item)
}

fn roots_human(project: &Project) -> String {
    if project.roots.is_empty() {
        return "-".to_owned();
    }
    project
        .roots
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// One human-mode `projects list` row: four tab-separated columns
/// (id, name, member count, roots).
///
/// Two of the four cells carry strings this CLI does not control. The project
/// name is stored as typed — `features::projects::store` only trims the ends,
/// so a tab, a newline or an ESC survives into the store file and back out
/// here — and root paths are filesystem paths, where the same bytes are
/// legal. A tab would invent a fifth column and a newline would split one
/// project across two rows for whoever is cutting the output on `\t`, so both
/// cells go through the column collapse. Human mode only: the JSON payload
/// keeps the real name and paths (`serde_json` escapes everything below
/// 0x20, so it is already safe to read back).
fn project_row(project: &Project, assigned_session_count: usize) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        project.id,
        crate::support::collapse_control_characters(&project.name),
        assigned_session_count,
        crate::support::collapse_control_characters(&roots_human(project)),
    )
}

/// Mirror of `list_projects`: projects in store order (position, id) with
/// per-root availability and the full assignment map.
fn list(output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    let assignments = store.assignments_snapshot();
    let projects = store.list();
    let mut rows = Vec::new();
    let mut items = Vec::new();
    for project in &projects {
        let count = store.assigned_session_ids(&project.id).len();
        rows.push(project_row(project, count));
        items.push(project_item(project, count, "list")?);
    }
    let value = serde_json::json!({
        "projects": items,
        "assignments": assignments,
    });
    Ok(success(render(output, rows.join("\n"), &value)))
}

/// Mirror of `create_project`: roots are optional (a pure-label project);
/// the GUI response carries an explicit member count of zero for a fresh
/// project.
fn create(name: &str, roots: Vec<PathBuf>, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    // Round-47 M12: root-accepting writers hold `rebind_fence` — the GUI's
    // create does (app commands/projects.rs, review #464 round-6 finding 6),
    // and this PR's own round-40 M4 rationale (same durable assignment map
    // via GUI or CLI) closes the class for update/delete; create joins them
    // (a create landing mid-rebind would re-add a `from`-prefixed root after
    // the rebind's snapshot). Precision (round-48): the fence is a
    // process-local mutex — it serializes writers on this store handle, it
    // does NOT exclude a separately running desktop or CLI process (the
    // cross-process boundary is the section-lock discipline).
    let _fence = store
        .rebind_fence()
        .map_err(|error| project_error("create", error))?;
    let project = store
        .create_project(name.to_owned(), roots)
        .map_err(|error| project_error("create", error))?;
    let value = project_item(&project, 0, "create")?;
    Ok(success(render(
        output,
        format!("created {}", project.id),
        &value,
    )))
}

/// Mirror of `update_project`: name and roots are optional patches; a root
/// list replaces the stored roots wholesale, absence keeps them.
fn update(
    id: &str,
    name: Option<String>,
    roots: Option<Vec<PathBuf>>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let store = open_store()?;
    // Round-40 M4: a root REPLACEMENT routes through the GUI's
    // expel flow (enumeration + tombstones) — the same operation via GUI
    // vs CLI must write the same durable assignment map (plain
    // update_project left removed-root members silently re-adoptable).
    let project = match roots {
        Some(roots) => {
            // Same rebind fence as the GUI update command (review #484
            // round-14 MAJOR 1): a root replacement must not interleave
            // with an in-flight rebind.
            let _fence = store
                .rebind_fence()
                .map_err(|error| project_error("update", error))?;
            let sessions = open_session_store()?;
            let agents = match SessionAgentStore::load() {
                Ok(agents) => agents,
                Err(_) => {
                    return Err(CliError::failed(
                        "update: the code-session agent index is unreadable; nothing was updated — repair or remove session-agents.json, then retry",
                    ));
                }
            };
            cli_replace_roots_and_expel(&store, &sessions, &agents, id, name, roots)
        }
        None => store
            .update_project(id, name, None)
            .map_err(|error| project_error("update", error)),
    }?;
    let count = store.assigned_session_ids(&project.id).len();
    let value = project_item(&project, count, "update")?;
    Ok(success(render(
        output,
        format!("updated {}", project.id),
        &value,
    )))
}

/// Mirror of the GUI `delete_project` command: `--yes` is checked before any
/// store access; affected sessions are unassigned and their auto-membership
/// tombstoned, never deleted.
fn delete(id: &str, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    let store = open_store()?;
    // Same rebind fence as the GUI command: the tombstone writes are
    // translation-domain state, and committing them mid-rebind lets
    // pre-translation spellings escape (review #484 round-13 minor 2).
    let _fence = store
        .rebind_fence()
        .map_err(|error| project_error("delete", error))?;
    // Enumerate the auto-grouped members the GUI command tombstones — the
    // agents index plus the plain workspace bindings under the project's
    // roots. Without the tombstone, tier-② grouping could silently
    // re-adopt a member into a surviving project sharing the root
    // (review #484 round-19 minor 5's global-tombstone ruling).
    let roots = store
        .get(id)
        .map(|project| project.roots)
        .unwrap_or_default();
    let agents = match SessionAgentStore::load() {
        Ok(agents) => agents,
        Err(_) => return Err(delete_index_unreadable()),
    };
    let mut expel_session_ids: Vec<String> = Vec::new();
    for root in &roots {
        // Round-37 M4: the CHECKED twin, mirroring the GUI delete this
        // function documents itself against — a transient sidecar-root
        // read failure fails the delete ("nothing was deleted — retry")
        // instead of silently under-enumerating members the next folder
        // materialization revives.
        for (session_id, _) in
            agents.try_sessions_under_workspace(root).map_err(|error| {
                project_error(
                    "delete",
                    format!(
                        "the code-session directory became unreadable ({}); nothing was deleted — retry",
                        error.kind()
                    ),
                )
            })?
        {
            expel_session_ids.push(session_id);
        }
    }
    let sessions = open_session_store()?;
    for (session_id, _) in sessions
        .try_workspace_bindings_under_any(&roots)
        .map_err(|error| {
            project_error(
                "delete",
                format!(
                    "the sessions directory became unreadable ({}); nothing was deleted — retry",
                    error.kind()
                ),
            )
        })?
    {
        expel_session_ids.push(session_id);
    }
    let report = store
        .delete_project(id, &expel_session_ids)
        .map_err(|error| project_error("delete", error))?;
    let value = serde_json::json!({
        "id": id,
        "action": "deleted",
        "affected_session_ids": report.affected_session_ids,
    });
    Ok(success(render(output, format!("deleted {id}"), &value)))
}

/// Read cap for the agent index (`session-agents.json`) tier 2 consults. A
/// file this CLI only reads to resolve one session's workspace record is
/// pathological beyond this size; over-cap degrades exactly like a parse
/// failure (the fail-safe in [`session_workspace_path`]) instead of being
/// slurped whole. Same fixed-path-index cap class as
/// `support::VENDOR_CONFIG_READ_CAP_BYTES`.
const AGENT_INDEX_READ_CAP_BYTES: usize = 16 * 1024 * 1024;

/// What the direct agent-index probe answered for one session's
/// project-workspace record.
enum AgentIndexWorkspace {
    /// The record names a project workspace.
    Found(PathBuf),
    /// The index is absent, or readable and holds no project workspace for
    /// the session: fall through to the plain binding sidecar.
    None,
    /// The index exists but cannot be read or parsed. Tier 2 must not answer
    /// from it (the fail-safe below), and the caller discloses why.
    Unreadable(String),
}

/// The directory a session is bound to, for tier-2 auto-grouping.
///
/// Same union the app's own execution-root resolver builds (`lib.rs`) and the
/// same two sources the frontend's session items carry: an ACP/code session's
/// project workspace comes from the agent index (`session-agents.json`), a
/// bound plain work session's comes from its `workspace-binding.json`
/// sidecar. A session with neither has no project directory at all, which is
/// the frontend's `hasProjectWorkspace(item) === false` — it cannot be
/// auto-grouped.
///
/// The agent record is read directly rather than through
/// `code_project_workspace`, which additionally requires code MODE: an ACP
/// session in plain mode still carries a project workspace, and the frontend
/// lists it.
///
/// The index is probed DIRECTLY instead of through `SessionAgentStore`
/// loading (round-49 review, the round-45 `sessions delete` pattern):
/// `load_or_empty` boot-loads the index, so on a corrupt file it prints the
/// app-side zh `[pinvou3-app] … starting empty` line into this CLI's output
/// and answers tier 2 from an empty table — the ungroup gate then refuses a
/// codex-workspace-only session as "not in a project" without saying why in
/// words the CLI user was given. Here the store's path is sourced without
/// boot-loading, the file is read bounded and parsed, and an unreadable
/// index fails safe: the agent half of tier 2 answers nothing (the refusal
/// stands, as with an empty table) and a CLI-styled stderr note names the
/// index so the user can repair it. The plain-binding half is independent of
/// the index and keeps resolving either way, exactly as before.
fn session_workspace_path(sessions: &SessionStore, session_id: &str) -> Option<PathBuf> {
    match agent_index_workspace(session_id) {
        AgentIndexWorkspace::Found(path) => Some(path),
        AgentIndexWorkspace::None => sessions.session_workspace_binding(session_id),
        AgentIndexWorkspace::Unreadable(reason) => {
            note!(
                "[projects] the ACP session index {} is unreadable ({}); sessions bound only \
                 through it resolve to no project for this run",
                agent_index_path().display(),
                reason
            );
            sessions.session_workspace_binding(session_id)
        }
    }
}

/// The agent index path, sourced WITHOUT boot-loading: `empty_without_loading`
/// exists precisely so a caller that only needs the path never runs the
/// boot-time load whose failure prints the app-side recovery line (store.rs).
fn agent_index_path() -> PathBuf {
    SessionAgentStore::empty_without_loading()
        .path()
        .to_path_buf()
}

/// Direct bounded read + parse of the agent index's record for one session.
/// The parsed map is read field-for-field with `SessionAgentRecord`'s serde
/// defaults (a missing `workspace_kind` is Temporary, a missing
/// `workspace_path` is None), so an empty record answers "no project
/// workspace" exactly like the store's `get` does.
fn agent_index_workspace(session_id: &str) -> AgentIndexWorkspace {
    let index_path = agent_index_path();
    // A home that never ran an ACP session has no index: tier 2 simply has
    // no agent half to consult — the same answer a store load gives, no note.
    if !index_path.exists() {
        return AgentIndexWorkspace::None;
    }
    let raw = match crate::support::read_text_file_capped(
        &index_path,
        AGENT_INDEX_READ_CAP_BYTES,
        "projects move",
    ) {
        Ok(raw) => raw,
        Err(error) => return AgentIndexWorkspace::Unreadable(error.to_string()),
    };
    let parsed: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => return AgentIndexWorkspace::Unreadable(error.to_string()),
    };
    let record = &parsed["sessions"][session_id];
    // `CodexWorkspaceKind` serializes kebab-case (`#[serde(rename_all =
    // "kebab-case")]`, store.rs), so the Project variant is "project" on
    // disk. The healthy arm of the corrupt-index contract test seeds a real
    // record through `bind_code_native_session`, so a repr change here fails
    // there instead of silently dropping tier 2.
    if record["workspace_kind"] == serde_json::json!("project")
        && let Some(path) = record["workspace_path"].as_str()
    {
        return AgentIndexWorkspace::Found(PathBuf::from(path));
    }
    AgentIndexWorkspace::None
}

/// Containment rule behind tier-2 grouping.
///
/// The frontend compares strings and guards the boundary by hand
/// (`a.startsWith(b) && a[b.length] === '/'`, after stripping trailing
/// separators). `Path::starts_with` is the same rule expressed in components:
/// it matches whole components only, so `/srv/appdata` is not under `/srv/app`,
/// and trailing separators stop mattering. An empty root is excluded — for the
/// frontend that case degenerates to "any absolute path", which would make one
/// hand-edited blank root swallow every session.
///
/// Known limit: the frontend also case-folds when BOTH sides look like Windows
/// paths. This comparison does not, so on Windows a root and a workspace that
/// differ only in case resolve as unrelated, and the gate below then refuses
/// a move the GUI would allow (the resolution comes back None where the GUI
/// resolves Some). Refusing an irreversible write is the safe direction —
/// but it IS a refusal, not a permission: a user hitting it must re-run the
/// move from the GUI.
fn path_is_under_root(path: &Path, root: &Path) -> bool {
    !root.as_os_str().is_empty() && path.starts_with(root)
}

/// The project a session currently resolves to, mirroring the frontend's
/// `resolveSessionProjectId` (`features/projects/projectGrouping.js`): tier 1
/// is the explicit assignment, tier 2 is auto-grouping by the session's bound
/// workspace directory under the §9.9 rule — projects ordered by
/// (position, id), first root match wins (round-46 M3: this used to resolve
/// by longest root, a rule the frontend retired; the parity claim below was
/// false until the rules matched).
///
/// The Rust store exposes tier 1 only, and only as the whole map: the
/// per-session `assignment_of` is `#[cfg(test)]`, so the production reader is
/// `assignments_snapshot` — the same call the command layer ships to the
/// frontend alongside `list_projects`. Tier 2 lives in the frontend, so it is
/// reproduced here from the store's own data rather than left unchecked. The
/// one deviation is the case folding documented on [`path_is_under_root`].
fn resolved_project_id(
    store: &ProjectStore,
    sessions: &SessionStore,
    session_id: &str,
) -> Option<String> {
    let projects = store.list();
    match store.assignments_snapshot().get(session_id).cloned() {
        // Assigned to a project that still exists: that is the answer.
        Some(Some(project_id)) if projects.iter().any(|project| project.id == project_id) => {
            return Some(project_id);
        }
        // An explicit ungroup entry resolves to "no project", full stop — it
        // exists precisely to stop tier 2 from answering.
        Some(None) => return None,
        // A dangling id (its project was deleted out from under the entry) and
        // "no entry at all" both fall through to tier 2, exactly as the
        // frontend does.
        Some(Some(_)) | None => {}
    }
    let workspace = session_workspace_path(sessions, session_id)?;
    // §9.9: the (position, id) display order decides, first root match wins.
    let mut ordered: Vec<_> = projects.iter().collect();
    ordered.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.id.cmp(&b.id)));
    ordered
        .into_iter()
        .find(|project| {
            project
                .roots
                .iter()
                .any(|root| path_is_under_root(&workspace, root))
        })
        .map(|project| project.id.clone())
}

/// Mirror of `move_session_to_project` (storage-only subset): the assignment
/// write is the exact store call, gated by the GUI's chat-session checks.
fn move_session(
    session_id: &str,
    project_id: Option<&str>,
    yes: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // Session ids join onto store paths inside the session store, so apply
    // the same `[A-Za-z0-9_-]` restriction the sessions family enforces
    // before any store use; anything else is a usage error, never a
    // traversal. Usage wins over Failed: a malformed session id reports the
    // usage error even when the project id is unknown too.
    crate::support::require_valid_session_id(session_id, "projects move")?;
    // GUI `move_session_to_project` parity: aux sessions are chat-kind, so
    // the chat-only admission below would pass them — but admitting them
    // into the assignments table creates the ghost-entry class (aux ids are
    // invisible in every list, so an assignment could never be cleared from
    // the UI). Same refusal text as the sessions family's mutators.
    if pinvou3_lib::features::sessions::is_aux_session_id(session_id) {
        return Err(crate::sessions::aux_session_error(
            "projects move",
            session_id,
        ));
    }
    // Omitting the project id is the ungrouping form, whose write is
    // irreversible on both surfaces (neither can turn the explicit entry
    // back into "auto-grouped"). Every other irreversible write in this
    // crate already carries the `support::require_yes` confirmation gate
    // (`projects delete`, `sessions delete`), so the ungrouping move gets
    // the same gate: same exit class (usage, exit 2), same copy shape, and
    // before any store access — with the reason spelled out via
    // MOVE_UNGROUP_NOTE.
    if project_id.is_none() {
        require_yes(yes)?;
    }
    let sessions = open_session_store()?;
    // Resolve existence BEFORE the kind classification: `session_kind`'s
    // strict record gate fails an unknown id with a classify message, while
    // this surface's contract (and the GUI's move dialog) is the curated
    // "does not exist" failure naming the session.
    sessions.load(session_id).map_err(|error| {
        CliError::failed(format!(
            "projects move: session {session_id} does not exist ({error})"
        ))
    })?;
    match sessions
        .session_kind(session_id)
        .map_err(|error| project_error("move", error))?
    {
        SessionKind::ScheduledRun => {
            return Err(CliError::failed(format!(
                "projects move: session {session_id} is a scheduled run; \
                 scheduled-run sessions are managed from Scheduled"
            )));
        }
        SessionKind::Chat => {}
    }
    let store = open_store()?;
    // Ungrouping is gated the way the GUI gates it. `MoveToProjectDialog.jsx`
    // renders its "remove from project" entry `aria-disabled` unless the
    // session RESOLVES to a project, and the store's `None` arm is not a
    // "clear" but an explicit, irreversible opt-out of auto-grouping — so
    // running it on a session that is already ungrouped pins a state the user
    // never chose and neither surface can undo. The CLI had no such gate.
    if project_id.is_none() && resolved_project_id(&store, &sessions, session_id).is_none() {
        return Err(CliError::failed(format!(
            "projects move: session {session_id} is not in a project, so there is nothing to \
             move it out of; the desktop app disables this action for the same reason\n\
             {MOVE_UNGROUP_NOTE}"
        )));
    }
    // The GUI's add_workspace_root lane needs the ACP pool to resolve the
    // session's workspace record; see the module header for the disclosed
    // headless deviation.
    let outcome = store
        .move_session_to_project(session_id, project_id, None)
        .map_err(|error| project_error("move", error))?;
    // Same no-placeholder rule as `project_item`: a degraded `json!({})` would
    // answer `project_id`/`added_root` with `null` under exit 0.
    let mut value = serde_json::to_value(&outcome)
        .map_err(|error| CliError::failed(format!("projects move: {error}")))?;
    value["session_id"] = serde_json::json!(session_id);
    let human = match project_id {
        Some(project_id) => format!("moved {session_id} into {project_id}"),
        None => format!("moved {session_id} out of its project"),
    };
    Ok(success(render(output, human, &value)))
}

// ─────────────────────────────── rebind ────────────────────────────────

/// Mirror of the GUI `rebind_workspace_root`'s `from` rule: empty, relative,
/// and filesystem-root paths are all rejected by one message. An empty prefix
/// matches every record under folded-key matching (a full rewrite), a root
/// `from` relocates everything, and a relative `from` diverges the storage
/// lanes (the projects lane absolutizes it through ancestor resolution while
/// the codex lane folds it raw) — none of these is a rebind.
fn validate_rebind_from(from: &Path) -> Result<(), CliError> {
    if from.as_os_str().is_empty() || !from.is_absolute() || from.parent().is_none() {
        return Err(CliError::usage(format!(
            "projects rebind: from must be an absolute, non-root directory, got {}",
            from.display()
        )));
    }
    Ok(())
}

/// Mirror of the GUI `rebind_workspace_root`'s `to` rule: a filesystem root
/// (Unix `/`, Windows drive root — no parent) would translate every binding
/// onto the root, a mass relocation rather than a rebind.
fn validate_rebind_to(to: &Path) -> Result<(), CliError> {
    if to.parent().is_none() {
        return Err(CliError::usage(
            "projects rebind: the destination cannot be a filesystem root (REBIND_TO_ROOT)",
        ));
    }
    Ok(())
}

/// The typed overlap refusal (`REBIND_ROOTS_CONFLICT` copy stated once): the
/// plan pre-flight and the roots commit both map `RebindRootsError::Overlap`
/// onto the same message, and the two sites must not drift.
fn rebind_roots_conflict(context: impl std::fmt::Display) -> CliError {
    CliError::failed(format!(
        "projects rebind: rebinding would produce overlapping project roots \
         (REBIND_ROOTS_CONFLICT): {context:#}"
    ))
}

/// Mirror of the GUI's `reject_nested_rebind_target` (equality is handled by
/// the caller first): a target inside the old directory deepens on every
/// rerun (/a/x → /a/x/new/x → …), breaking idempotency. Round-38 review:
/// this now feeds the SAME folded identity keys through the SAME
/// component-boundary predicate the GUI's command layer uses
/// (`platform::path_identity_is_same_or_nested`, re-exported for the CLI),
/// instead of a raw `Path::starts_with` copy. The raw compare was
/// whole-component but not case-folded, so on Windows a case-mismatched
/// typed `from` — whose missing tail keeps the user's casing through
/// `resolve_through_existing_ancestor` while `to` canonicalizes — slipped
/// past both raw arms and performed the deepening rebind the GUI refuses.
fn rebind_target_is_same_or_nested(to_display: &Path, from: &Path) -> bool {
    let to_key = pinvou3_lib::platform::filesystem_path_identity_key(&to_display.to_string_lossy());
    let from_key = pinvou3_lib::platform::filesystem_path_identity_key(&from.to_string_lossy());
    pinvou3_lib::platform::path_identity_is_same_or_nested(&to_key, &from_key)
        || pinvou3_lib::platform::path_identity_is_same_or_nested(&from_key, &to_key)
}

/// The folded path-identity comparison shared by the no-op-rename
/// short-circuit, the metadata-replay classifier and the to-lane admit
/// scan: two paths are the same workspace when the case/separator-folded
/// identity keys — with the trailing `/` trimmed on BOTH sides, the GUI's
/// round-14 SF-2 trim — agree. The trim runs AFTER the key fold, and that
/// order is load-bearing (round-53 review P2): the fold has already turned
/// every Windows separator into `/` (so one trim covers both spellings
/// there), while on Unix a trailing `\` is a legal filename character the
/// fold must preserve — trimming the raw separators first would erase it
/// and fold the distinct directory `proj\` onto `proj`.
fn folded_workspace_differs(a: &Path, b: &Path) -> bool {
    pinvou3_lib::platform::filesystem_path_identity_key(&a.to_string_lossy()).trim_end_matches('/')
        != pinvou3_lib::platform::filesystem_path_identity_key(&b.to_string_lossy())
            .trim_end_matches('/')
}

/// Mirror of `rebind_workspace_root` (storage half, review #463/#464 lineage):
/// after a project directory physically moved, translate every binding under
/// the `from` prefix onto `to` — project roots, the codex lane
/// (`session-agents.json` index + code-session sidecars), plain-chat
/// `workspace-binding.json` sidecars (+ the legacy global table), and the
/// SavedSession metadata — through exactly the store methods the GUI command
/// calls, with the same write order (session lanes first, project roots
/// LAST, so an interrupted run still shows the old root and a rerun
/// converges; every step is idempotent).
///
/// Deviations, all disclosed: the desktop-process half (active-turn fence,
/// post-migration busy recheck, idle-gated runtime eviction) needs the app's
/// runtime pools and is skipped — the success report's stderr note says so; the
/// GUI's stranded-index detection/repair (`detect_stranded_index_records`,
/// the divergence-repair-persist-failed shape that matches NEITHER prefix
/// scan of any rerun) has no CLI counterpart, so that one class reports an
/// honest-but-empty rerun here — the every-run stderr note pointing at a
/// desktop rerun is the repair route; the
/// confirmation is `--yes`, required unconditionally, which subsumes the
/// GUI's confirm-existing escalation; and the metadata replay is driven by
/// the lanes' outcomes plus a post-rewrite to-lane retry pass instead of a
/// pre-rewrite snapshot (see the module header). Per-session failures never
/// abort the run: like the GUI, they are reported (`failed_session_ids`) and
/// a rerun converges them; only a store call failing outright exits 1.
///
/// Round-45 review: the post-lane codex fence reads the on-disk index
/// fresh. ACP binds persist index-only, so the disk is the only shared
/// truth a second process has: a session the GUI binds under `from` after
/// this run's lane reload is invisible to the lane's in-memory instance,
/// and the fence would keep reporting `0 failed` for exactly the class it
/// exists to catch. The GUI's own fence reads its live in-process pool; a
/// second process only has the disk. Extracted so the freshness contract
/// is testable without driving a full rebind.
fn fence_stragglers_from_disk(from_display: &Path, final_stale: &mut Vec<String>) {
    // Round-51 review: `load()`, not `load_or_empty()` — the empty-fallback's
    // failure arm prints the app-styled `[pinvou3-app] … starting empty`
    // recovery line into CLI output. On the (near-unreachable — the codex
    // lane refuses a corrupt index before this fence runs) error path the
    // fence says so in a CLI-styled note and skips its scan instead; the
    // healthy path keeps the full store scan semantics verbatim.
    let fence_agents = match SessionAgentStore::load() {
        Ok(store) => store,
        Err(error) => {
            crate::note!(
                "warning: projects rebind: the ACP session index is unreadable ({error:#}); \
                 the straggler fence skipped its scan"
            );
            return;
        }
    };
    for (session_id, _) in fence_agents.sessions_under_workspace(from_display) {
        push_unique(final_stale, session_id);
    }
}

/// Order-preserving deduplicated push for the rebind's accumulating id
/// lists: append only NEW ids, keeping first-seen order — the contains-guard
/// the fences and lane merges hand-rolled, stated once.
fn push_unique(out: &mut Vec<String>, id: String) {
    if !out.contains(&id) {
        out.push(id);
    }
}

/// CLI-styled refusal for an unreadable/corrupt code-session agent index
/// (`session-agents.json`), shared by the strict pre-lane load and the codex
/// lane's own error arm (the index can turn corrupt between the two reads).
/// The store's own error is an app-side zh anyhow chain (`解析 … 失败`);
/// echoing it through `{error:#}` surfaced Chinese the user must act on
/// without being able to read, so the chain is deliberately not carried —
/// the copy names the file and the repair instead. Nothing has been moved
/// whenever this fires (the pre-lane load runs first; the lane's own
/// persist rolls its memory back on failure).
/// Round-40 M4: the GUI `replace_project_roots_and_expel` flow, mirrored
/// CLI-side with the SAME checked enumeration twins (`nothing was
/// moved — retry` on a read failure) and the store's own
/// `update_project_and_expel` — a root replacement must write the same
/// durable assignment map via either surface.
fn cli_replace_roots_and_expel(
    store: &ProjectStore,
    sessions: &pinvou3_lib::features::sessions::SessionStore,
    agents: &SessionAgentStore,
    project_id: &str,
    name: Option<String>,
    roots: Vec<PathBuf>,
) -> Result<Project, CliError> {
    let normalized =
        ProjectStore::normalize_roots(&roots).map_err(|error| project_error("update", error))?;
    let previous_roots = store.get(project_id).map(|project| project.roots);
    let removed = previous_roots
        .map(|previous| pinvou3_lib::features::projects::removed_roots(&previous, &normalized))
        .unwrap_or_default();
    let mut expel_candidates: Vec<(String, PathBuf)> = Vec::new();
    // Round-41 minor 6: the agents-store scan stays per-root (each call is
    // one read_dir + orphan sidecar stats — the GUI twin's cost note), but
    // the PLAIN lane single-walks ALL removed roots (the GUI's deliberate
    // shape; per-root re-walks cost 64 directory walks at the cap).
    for root in &removed {
        for (session_id, path) in agents
            .try_sessions_under_workspace(root)
            .map_err(|error| {
                CliError::failed(format!(
                    "projects update: the code-session directory became unreadable ({}); nothing was moved — retry",
                    error.kind()
                ))
            })?
        {
            if !pinvou3_lib::features::projects::workspace_covered_by_roots(&path, &normalized) {
                expel_candidates.push((session_id, path));
            }
        }
    }
    for (session_id, path) in sessions
        .try_workspace_bindings_under_any(&removed)
        .map_err(|error| {
            CliError::failed(format!(
                "projects update: the sessions directory became unreadable ({}); nothing was moved — retry",
                error.kind()
            ))
        })?
    {
        if !pinvou3_lib::features::projects::workspace_covered_by_roots(&path, &normalized) {
            expel_candidates.push((session_id, path));
        }
    }
    store
        .update_project_and_expel(project_id, name, normalized, &expel_candidates)
        .map_err(|error| project_error("update", error))
}

fn delete_index_unreadable() -> CliError {
    CliError::failed(
        "delete: the code-session agent index is unreadable; nothing was deleted — repair or remove session-agents.json, then retry",
    )
}

fn rebind_index_unreadable() -> CliError {
    CliError::failed(
        "rebind_workspace_root: the code-session agent index is unreadable; nothing was \
         moved — repair or remove session-agents.json, then retry",
    )
}

fn rebind(from: &Path, to: &Path, yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    // Argument-shape validation first (pure path checks, no store access —
    // the same order `move` uses for its session-id gate): a malformed
    // argument is reported even when --yes is also missing.
    validate_rebind_from(from)?;
    validate_rebind_to(to)?;
    // The rewrite is wholesale (old paths are gone from every store record
    // afterwards; retries only converge forward), so it carries the family's
    // confirmation gate before any store access — the same class as
    // `delete` and the ungrouping `move`.
    require_yes(yes)?;
    let store = open_store()?;
    let sessions = open_session_store()?;
    // Round-52 review: `load()`, not `load_or_empty()` — the empty
    // fallback prints the app-styled `[pinvou3-app] … starting empty`
    // recovery line into CLI output (with the store's zh chain attached),
    // and its empty map would sail into a codex lane that then refuses
    // anyway. Load strictly BEFORE any lane runs — nothing has been moved
    // — and refuse with the CLI-styled copy that names the repair; the
    // underlying zh chain is deliberately not echoed.
    let agents = match SessionAgentStore::load() {
        Ok(agents) => agents,
        Err(_) => {
            return Err(rebind_index_unreadable());
        }
    };
    // Rebind-side critical section (`begin_rebind`, the same token the GUI
    // command takes): root-accepting project writers hold `rebind_fence` and
    // refuse to commit while this is held, which is what makes the
    // multi-store rewrite exclusive against them. Held until return.
    let _rebind_gate = store
        .begin_rebind()
        .map_err(|error| project_error("rebind", error))?;
    // `to` must exist, be a directory, and enters the lanes in its canonical
    // display form (the GUI's REBIND_TO_UNUSABLE).
    let to_display = validate_codex_project_workspace(to).map_err(|error| {
        CliError::failed(format!(
            "projects rebind: the destination is not a usable project directory \
             (REBIND_TO_UNUSABLE): {error:#}"
        ))
    })?;
    // Input-contract normalization (`rebind_source_display`): `from` is
    // resolved ONCE so all three storage lanes match in one domain — an
    // alias spelling (macOS /var/x vs /private/var/x) must not half-migrate.
    let from_display = rebind_source_display(from);
    // Folded identity comparison (GUI 497-500, its round-20 minor 7): a
    // case-only or separator-only spelling of the same directory is the
    // same no-op rename, not a full case-rewriting rebind. Round-53 review
    // P2: the comparison runs through [`folded_workspace_differs`] — the
    // key fold FIRST, the trailing `/` trim after. The previous spelling
    // trimmed BOTH separators off the raw paths before keying: harmless on
    // Windows (where `\` is always a separator the key folds anyway) but on
    // Unix it erased a literal trailing backslash — a legal filename
    // character — so the distinct directory `proj\` collapsed onto its
    // sibling `proj` and the command returned an empty no-op success while
    // every store binding stayed at the vanished source (reproduced
    // end-to-end on Linux; the GUI's own comparison keys first and trims
    // only `/`, so it never had the bug).
    if !folded_workspace_differs(&from_display, &to_display) {
        // Same short-circuit as the store lanes and the GUI: a rename onto
        // itself is a no-op success, not an error.
        return rebind_report(output, Vec::new(), Vec::new(), Vec::new());
    }
    if rebind_target_is_same_or_nested(&to_display, &from_display) {
        return Err(CliError::failed(
            "projects rebind: the original and destination folders are \
             nested inside each other (REBIND_TO_NESTED)",
        ));
    }
    // Root pre-flight (REBIND_ROOTS_CONFLICT): the roots commit LAST, so an
    // overlap conflict must be rejected before any session binding moves.
    store
        .plan_rebind_roots(&from_display, &to_display)
        .map_err(|error| {
            // Only the overlap family wears the conflict copy — the same
            // typed partition the GUI's command layer consumes: the
            // classifier owns the prefix match, so a bail-wording change
            // fails the app-side pin instead of silently degrading this
            // copy. The pre-flight validates only and never persists, so
            // `Persist` keeps out of the conflict copy here like the GUI's
            // plan arm (the commit path owns REBIND_ROOTS_PERSIST).
            match error {
                RebindRootsError::Overlap(context) => rebind_roots_conflict(context),
                error => project_error("rebind", error),
            }
        })?;
    // Plain-chat lane, PLAN phase first (the #463 plan/apply split): the
    // legacy global table is translated here — fail-closed with the typed
    // REBIND_LEGACY_TABLE_* markers — BEFORE the codex lane below mutates.
    // The store's contract is that the abort copy "nothing was moved" is
    // literally true, which holds only while every earlier lane is still
    // untouched; running the fused batch after the codex lane made the
    // marker a falsehood (the codex sidecars had already moved). Only the
    // typed markers keep their own message prefix, like the GUI command;
    // untyped infrastructure failures get the family prefix.
    let plain_plan = sessions
        .plan_rebind_workspace_bindings(&from_display, &to_display)
        .map_err(|error| {
            let message = error.to_string();
            if message.starts_with("REBIND_") {
                CliError::failed(message)
            } else {
                project_error("rebind", error)
            }
        })?;
    // Codex lane: the store's own batch rewrites the helper index and the
    // authoritative code-session sidecars (off-index orphans included) and
    // reports both what moved and what is finally stale. Round-52 review:
    // the lane's error is the store's zh anyhow chain (its under-lock
    // reload refuses a corrupt index fail-closed); map it to the same
    // CLI-styled copy as the pre-lane load instead of echoing the chain.
    let prefix_outcome = agents
        .rebind_workspace_prefix(&from_display, &to_display)
        .map_err(|_error| rebind_index_unreadable())?;
    // Plain-chat lane, APPLY phase: the store's own batch moves the binding
    // sidecars and the in-memory cache. The legacy table already carries the
    // plan's translations, so a fault here heals forward at the next boot
    // (per-entry isolation; one failed write does not abort the round).
    let plain_rebind = sessions.apply_rebind_workspace_bindings(plain_plan);
    // Finally-stale sidecars of both lanes: no self-healing path remains in
    // this run, so they must be reported as failed for a rerun to converge
    // them via the on-disk prefix scan. (Moved: nothing else reads the
    // outcome's stale list.)
    let mut final_stale = prefix_outcome.sidecar_final_stale;
    for session_id in &plain_rebind.failed_session_ids {
        push_unique(&mut final_stale, session_id.clone());
    }
    // Plain-lane fence rescan, the GUI's `plain_lane_fence_rescan`: a binding
    // whose rewrite succeeded no longer matches `from`, and a failed rewrite
    // is already listed — so every binding still under `from` belongs to a
    // session created (or re-bound) while this run was in flight. The
    // to-lane retry pass below only scans the `to` side, so without this
    // fence the run would report `rebound N (0 failed)` while the straggler
    // survives at the old directory; reporting it failed makes the documented
    // "a rerun converges them" true instead of silent. (The contains-guard
    // keeps this a pure addition of NEW hits, exactly like the GUI.)
    for (session_id, _) in sessions.workspace_bindings_under(&from_display) {
        push_unique(&mut final_stale, session_id);
    }
    // Codex twin of that plain-lane fence (the GUI's review-#463 round-15
    // rescan): a codex session bound under `from` while this run was in
    // flight is matched by neither to-lane pass below nor any earlier codex
    // scan, so without this fence the run would report `rebound N
    // (0 failed)` while the index record still names the vanished directory.
    // Same contains-guard, same pure addition of NEW hits.
    // Round-45 review: the rescan must re-read the index FROM DISK. The
    // lane's `agents` instance was loaded before the codex lane took its
    // lock, and ACP binds persist index-only, so a session the GUI binds
    // under `from` after that reload is invisible to the stale instance —
    // the fence would keep reporting `0 failed` for exactly the class it
    // exists to catch. The GUI's own fence reads its live in-process pool;
    // a second process only has the disk.
    fence_stragglers_from_disk(&from_display, &mut final_stale);
    // SavedSession metadata replay over the union of what the two lanes
    // actually rewrote (the GUI's metadata_rebind_targets minus the
    // pre-rewrite snapshot — see the module header): every pre-existing
    // under-`from` binding either moved (rebound arm) or failed (failed
    // arm via final_stale).
    let mut metadata_targets = prefix_outcome.affected.clone();
    for entry in &plain_rebind.rebound {
        if !metadata_targets.iter().any(|(id, _)| id == &entry.0) {
            metadata_targets.push(entry.clone());
        }
    }
    // To-lane retry pass (the GUI's `admit_rebind_retry_candidate` scan,
    // run post-rewrite here since there is no pre-rewrite snapshot): a
    // binding already under `to` whose SavedSession metadata names another
    // workspace is an earlier run's unfinished half — its binding lanes
    // moved, its metadata write did not (the corrupt-JSON and transient
    // EACCES/ENOSPC cases the loop below classifies as retryable). On a
    // rerun both lane batches above return empty — nothing left to rewrite
    // — so without this pass the run would report `rebound 0 (0 failed)`
    // while the stale metadata survived, and the documented "a rerun
    // converges them" would silently fail for exactly that class. Unreadable
    // records are admitted too (the metadata loop classifies orphans);
    // already-synced sessions are not re-reported — nothing was translated
    // for them, so a failure entry would be a guaranteed no-op.
    let mut to_lane_admitted: HashSet<String> = HashSet::new();
    // The GUI's `code_lane_retry_ids` (its round-9 minor 2): every
    // agent-store to-lane hit at its already-translated path, kept for the
    // post-loop baseline recapture below — the metadata loop recaptures
    // only its own members, so an already-synced session whose earlier
    // run's capture failed or never ran is invisible to every arm above
    // (round-1 review M1, the audit A2's under-coverage clause).
    let mut code_lane_retry_ids: Vec<(String, PathBuf)> = Vec::new();
    for (session_id, bound_path) in agents.sessions_under_workspace(&to_display) {
        code_lane_retry_ids.push((session_id.clone(), bound_path.clone()));
        admit_to_lane_retry_candidate(
            session_id,
            bound_path,
            &sessions,
            &mut metadata_targets,
            &mut to_lane_admitted,
        );
    }
    // The scan is the lossy form, on purpose: this pass runs POST-rewrite,
    // where a hard abort could not claim "nothing was moved" anymore — the
    // GUI's own post-rewrite fence rescans lossy too (its checked form is
    // for the pre-move SNAPSHOT/PLAN phases). An unreadable sessions root
    // degrades to cache-only matches, disclosed on stderr; a rerun still
    // converges the missed admittees.
    for (session_id, bound_path) in sessions.workspace_bindings_under(&to_display) {
        admit_to_lane_retry_candidate(
            session_id,
            bound_path,
            &sessions,
            &mut metadata_targets,
            &mut to_lane_admitted,
        );
    }
    // Only code-lane sessions consume workspace baselines.
    let code_rebound_ids: HashSet<String> = prefix_outcome
        .affected
        .iter()
        .map(|(session_id, _)| session_id.clone())
        .collect();
    // The ghost classifier's moved-this-run term: the union of what BOTH
    // lanes actually rewrote this run (the GUI's `classify_absent_record_session`
    // input; a to-lane retry admit is in neither set when its earlier run
    // did the moving). A superset of `code_rebound_ids` — the codex half is
    // the same `affected` mapping — so it is derived from it instead of
    // rebuilt.
    let moved_this_run: HashSet<String> = code_rebound_ids
        .iter()
        .cloned()
        .chain(
            plain_rebind
                .rebound
                .iter()
                .map(|(session_id, _)| session_id.clone()),
        )
        .collect();
    let mut rebound_session_ids = Vec::new();
    let mut failed_session_ids = Vec::new();
    for (session_id, bound_path) in &metadata_targets {
        // The lanes hand back already-translated paths; the to-prefix arm of
        // rebind_target_path passes them through unchanged. The metadata
        // target itself always maps through the run-global pair.
        let Some(new_path) =
            SessionAgentStore::rebind_target_path(bound_path, &from_display, &to_display)
        else {
            continue;
        };
        let finally_stale = final_stale.iter().any(|sid| sid == session_id);
        // An orphan (session JSON gone) has no metadata to write; a corrupt
        // JSON is NOT an orphan — set_workspace's load failure lands in
        // failed and is retryable. The classification is the GUI's
        // `classify_absent_record_session`: no surviving binding artifacts
        // → Skip (nothing to claim), a stale sidecar wins over moved →
        // Failed (something WAS attempted; a rerun must re-report it), a
        // moved-this-run orphan with surviving artifacts → Rebound, and an
        // orphan an EARLIER run stranded under `to` → Skip (counting it
        // rebound would claim work this run did not do).
        if sessions.durable_session_record_is_absent(session_id) {
            if !sessions.workspace_binding_artifacts_exist(session_id) {
                continue;
            }
            if finally_stale {
                failed_session_ids.push(session_id.clone());
            } else if moved_this_run.contains(session_id) {
                rebound_session_ids.push(session_id.clone());
            }
            continue;
        }
        // GUI parity for the storage halves of `rebind_workspace_root`
        // (`app/commands/projects.rs`), which run BEFORE the metadata write
        // so a failure here keeps the metadata stale — the to-lane scan
        // re-admits the session on a rerun and retries, where a converged
        // metadata would strand the stale paths forever:
        // 1. `rebase_workspace_artifact_paths` rewrites the session's
        //    deliverable/artifact storage paths into the new root (skipping
        //    this leaves un-openable absolute paths into the vanished root).
        // 2. `translate_acp_state_workspace` rewrites the ACP state file's
        //    `workspace.path` — boot recovery reads that field BEFORE the
        //    workspace baseline, so an untranslated state file resurrects
        //    the vanished root if the agent index is later lost.
        // Both are pure storage, `pub` feature-layer APIs; the only rebind
        // half genuinely skipped here is the desktop runtime work (the pool
        // restart), as the module header discloses.
        //
        // Round-37 review BLOCKER (the GUI's round-26 MAJOR-1 shape done
        // GUI-faithfully): the stale-metadata detection must run against
        // the session's PRE-translation binding. The lanes hand back the
        // already-translated binding, so comparing `pre_sync` against
        // `bound_path` classifies every healthy subpath session as behind;
        // and the per-session map must target the session's own translated
        // binding (`new_path`), not the destination root — otherwise a
        // session bound at `<from>/sub` has its storage halves flattened
        // onto `to` while the physical files sit at `to/sub`. The GUI
        // compares against its pre-rewrite snapshot; this command has no
        // snapshot, but the pre-translation binding is exactly the lane
        // path with the `to` prefix swapped back for `from`.
        let pre_sync_workspace = match sessions.load(session_id) {
            Ok(session) => Some(session.metadata.workspace),
            Err(error) => {
                note!(
                    "[projects] rebind pre-sync metadata load failed: {}",
                    error.root_cause()
                );
                None
            }
        };
        let pre_translation =
            SessionAgentStore::rebind_target_path(bound_path, &to_display, &from_display)
                .unwrap_or_else(|| bound_path.clone());
        let metadata_behind_binding = pre_sync_workspace
            .as_ref()
            .is_some_and(|pre_sync| folded_workspace_differs(pre_sync, &pre_translation));
        // The two halves translate with the session's PRE-sync metadata
        // workspace only when it actually lags the binding the scan
        // admitted (the stranded half-migration shape): run 1 can move the
        // binding lanes and still fail its storage/metadata passes, so run
        // 2 admits the session under a from that its stranded artifact and
        // acp-state paths predate — the run-global pair maps neither, both
        // halves persist nothing, and `set_workspace` would move the
        // metadata while the run claims Rebound over dead paths. Loaded
        // once here, before `set_workspace` overwrites it. A failed pre-sync
        // load (corrupt JSON) leaves the global map in charge — the same
        // fallback the GUI uses — and `set_workspace` below still fails
        // honestly on the same unreadable record.
        let per_session_from = match (&pre_sync_workspace, metadata_behind_binding) {
            (Some(pre_sync), true) => Some(pre_sync.clone()),
            _ => None,
        };
        let translate = |path: &Path| {
            per_session_from
                .as_ref()
                .and_then(|storage_from| {
                    SessionAgentStore::rebind_target_path(path, storage_from, &new_path)
                })
                .or_else(|| SessionAgentStore::rebind_target_path(path, &from_display, &to_display))
        };
        if let Err(error) = sessions.rebase_workspace_artifact_paths(session_id, &translate) {
            // Same root-cause-only echo as set_workspace below (the chain
            // embeds store paths); the id reaches the user through the
            // failed list.
            note!(
                "[projects] rebind artifact-path rebase failed: {}",
                error.root_cause()
            );
            // The GUI's rebase error arm ghost-classifies before failing
            // (its round-24 MAJOR 1 / minor 8): a record this run's own
            // load no longer finds is a mid-run delete, not a failed
            // translate — a dead id must not be blanket-claimed as failed.
            if record_ghost_if_absent(
                &sessions,
                session_id,
                finally_stale,
                &moved_this_run,
                &mut rebound_session_ids,
                &mut failed_session_ids,
            ) {
                continue;
            }
            failed_session_ids.push(session_id.clone());
            continue;
        }
        // Post-write owner re-check (the GUI's round-24 MAJOR 1, mirroring
        // the plain lane's round-18 minor-7 check): the user-side delete
        // holds `scheduled_mutation` across the record removal, so it cannot
        // interleave inside this loop's load→save pairs — but a delete
        // landing between the rebase save's release and the next write must
        // not sail on into acp-state translation and set_workspace, either
        // of which would re-create the deleted record wholesale and turn
        // the ghost into a live-looking rebound.
        if record_ghost_if_absent(
            &sessions,
            session_id,
            finally_stale,
            &moved_this_run,
            &mut rebound_session_ids,
            &mut failed_session_ids,
        ) {
            continue;
        }
        if let Err(error) =
            pinvou3_lib::features::codex_acp::translate_acp_state_workspace(session_id, &translate)
        {
            note!(
                "[projects] rebind acp-state workspace translation failed: {}",
                error.root_cause()
            );
            failed_session_ids.push(session_id.clone());
            continue;
        }
        let mut synced_this_loop = false;
        match sessions.set_workspace(session_id, new_path.clone()) {
            Ok(()) => {
                synced_this_loop = true;
                // GUI parity (round-24): a retention delete landing between
                // this loop's pre-check and the just-released save lock must
                // not push a freshly dead id into the reported rebound list —
                // the GUI re-probes absence after both save arms for exactly
                // this race. Report accuracy only (a rerun's owner gates
                // exclude the dead id either way).
                if sessions.durable_session_record_is_absent(session_id) {
                    failed_session_ids.push(session_id.clone());
                } else if finally_stale {
                    // Indexed session whose sidecar failed both passes: the
                    // binding moved but the authoritative sidecar still holds
                    // the old path — honestly count it as failed.
                    failed_session_ids.push(session_id.clone());
                } else {
                    rebound_session_ids.push(session_id.clone());
                }
            }
            Err(error) => {
                // Only the root cause is echoed (the chain embeds session
                // ids in store paths — CodeQL cleartext-logging); the id
                // reaches the user through the report's failed list.
                note!(
                    "[projects] rebind set_workspace failed: {}",
                    error.root_cause()
                );
                // Round-40 review: the ghost re-probe below the Ok arm is
                // the GUI's round-24 parity for BOTH save arms
                // (app/commands/projects.rs re-probes absence in the error
                // arm too) — a retention delete landing between this loop's
                // pre-check and the failing save must not push a freshly
                // dead id into `failed_session_ids` any more than into the
                // rebound list. Report accuracy only (a rerun's owner gates
                // exclude the dead id either way).
                if sessions.durable_session_record_is_absent(session_id) {
                    continue;
                }
                failed_session_ids.push(session_id.clone());
            }
        }
        // Baseline recapture, code-lane only, best-effort: the git
        // fingerprint is derivable again, a failure never blocks the rebind.
        // The per-session arm joins the gate (GUI 1213-1228, its round-19
        // SF-2 / round-18 MAJOR-2): a session converged via the per-session
        // map keeps a baseline pointing into the vanished root until the
        // recapture re-derives it.
        //
        // Round-38 review MAJOR (the GUI's round-19 SF-2 arm 3, restored):
        // a TO-LANE admittee's pre-sync metadata names exactly the run's
        // `from`, so the reverse-mapped comparison above classifies it as
        // NOT behind its binding and its baseline was never recaptured —
        // while the GUI recaptures for exactly this shape (metadata behind
        // the binding from an earlier interrupted run, nothing recaptured
        // since). The code-session probe is the GUI's own
        // `code_project_workspace` (a plain-chat admittee in neither plain
        // set must not gain a codex baseline it never reads, round-21
        // SF-4), and `final_stale` covers the GUI's plain-lane failed set.
        // Arm 2 carries the same conjunct (the GUI's round-14 MINOR 1):
        // every legitimate arm-2 subject is a codex-lane session (the
        // strand repair runs on the agent store; an SF-2 admittee is behind
        // a CODE binding), while a plain chat whose metadata is behind its
        // binding also sets `metadata_behind_binding` — without the probe
        // it captured a codex-workspace-baseline.json the plain lane never
        // reads, the exact stray-file-plus-wasted-walk this gate exists to
        // prevent.
        //
        // Round-54 audit A2: the recapture itself is staleness-gated like
        // the GUI's drain (`baseline_is_current`): a baseline already
        // current for the new root IS the session-start reference, and
        // resetting it would wipe the changes-since-session-start view
        // (non-git) or flip currently-dirty files to preexisting (git) —
        // the unconditional recapture here did exactly that on a rerun
        // whose earlier pass had already recaptured before failing.
        let is_code_session = agents.code_project_workspace(session_id).is_some();
        if (code_rebound_ids.contains(session_id)
            || (metadata_behind_binding && is_code_session)
            || (to_lane_admitted.contains(session_id)
                && synced_this_loop
                && is_code_session
                && !plain_rebind
                    .rebound
                    .iter()
                    .any(|(sid, _)| sid == session_id)
                && !final_stale.contains(session_id)))
            && !pinvou3_lib::features::codex_acp::workspace::baseline_is_current(
                session_id, &new_path,
            )
            && let Err(error) =
                pinvou3_lib::features::codex_acp::workspace::capture_baseline(session_id, &new_path)
        {
            note!("[projects] rebind capture_baseline failed: {error:#}");
        }
    }
    // Round-1 review M1 (the audit A2's under-coverage clause, the GUI's
    // post-loop `code_lane_retry_ids` pass): the loop above recaptures only
    // its own members — a to-lane code session translated by an EARLIER run
    // whose metadata already synced (so the admission scan above did not
    // admit it) never enters the loop, and a baseline recapture that failed
    // or never ran back then stayed stale forever: `load_baseline`
    // self-invalidates for the new root, so `workspace_changes` degrades
    // every change to "unknown" for that session. Recapture those here —
    // the same agent-store population the GUI uses (the scan above,
    // sidecar-authoritative scope included), minus the metadata loop's
    // members, at their already-translated paths. The minus also keeps
    // orphans and corrupt records out exactly like the GUI (both sit in
    // metadata_targets via the to-lane admission): an orphan's durable
    // JSON is gone, so a baseline sidecar would classify nothing. Gated on
    // staleness like every other arm (round-54 A2), best-effort with the
    // same note!-only failure shape — and never reported rebound: nothing
    // was translated for these sessions THIS run.
    //
    // Round-2 review m4 note: the drain is deliberately serial, unlike the
    // GUI's JoinSet-bounded recapture concurrency — this is a one-shot CLI
    // command (no dialog to stall) and the staleness gate bounds the walk
    // to baselines that are genuinely stale or missing, so only a first
    // run over a large destination pays the full capture cost.
    let metadata_target_ids: HashSet<&str> = metadata_targets
        .iter()
        .map(|(session_id, _)| session_id.as_str())
        .collect();
    for (session_id, path) in &code_lane_retry_ids {
        if metadata_target_ids.contains(session_id.as_str()) {
            continue;
        }
        if pinvou3_lib::features::codex_acp::workspace::baseline_is_current(session_id, path) {
            continue;
        }
        if let Err(error) =
            pinvou3_lib::features::codex_acp::workspace::capture_baseline(session_id, path)
        {
            note!("[projects] rebind to-lane baseline recapture failed: {error:#}");
        }
    }
    // Store-side fence hits the outcome union never saw (a sidecar left
    // under `from` that neither lane's rebound set names): reported, never
    // silently dropped — otherwise a boot restore could resurrect the old
    // path while the run claims success.
    for session_id in &final_stale {
        if !metadata_targets.iter().any(|(id, _)| id == session_id) {
            push_unique(&mut failed_session_ids, session_id.clone());
        }
    }
    // Project roots LAST: the overlap invariant was pre-flighted above and is
    // revalidated under the store's write lock here.
    let affected_project_ids = store
        .rebind_roots(&from_display, &to_display)
        .map_err(|error| {
            // The session lanes have already moved by the time the roots
            // commit runs: before failing, name what DID land on stderr so
            // the report survives the abort (the GUI appends the same ids
            // to its marker; a bare exit 1 here would make a retry guess).
            if !rebound_session_ids.is_empty() || !failed_session_ids.is_empty() {
                note!(
                    "[projects] rebind: session lanes already landed before the roots \
                     commit failed — rebound: {:?}; failed: {:?}",
                    rebound_session_ids,
                    failed_session_ids
                );
            }
            match error {
                RebindRootsError::Overlap(context) => rebind_roots_conflict(context),
                // The typed marker rides the message the same way the GUI's
                // command layer surfaces it (store.rs: the roots were
                // restored, only the persist failed).
                RebindRootsError::Persist(context) => CliError::failed(format!(
                    "projects rebind: REBIND_ROOTS_PERSIST: {context:#}"
                )),
                RebindRootsError::Other(context) => project_error("rebind", context),
            }
        })?;
    rebind_report(
        output,
        rebound_session_ids,
        failed_session_ids,
        affected_project_ids,
    )
}

/// The loop-head ghost classification (the GUI's
/// `classify_absent_record_session`, round-24 MAJOR 1) behind a combined
/// absence probe: `false` when the durable record is still on disk, `true`
/// when it was absent and the classified outcome is routed into the report
/// lists — no surviving binding artifacts, or a ghost an earlier run
/// stranded, reports nothing (Skip); a stale sidecar wins over moved and
/// reports failed (a rerun retries it); a ghost this run moved reports
/// rebound. The rebase error arm and the post-rebase re-check share this so
/// their call sites cannot drift from the loop head's inline copy.
fn record_ghost_if_absent(
    sessions: &SessionStore,
    session_id: &str,
    finally_stale: bool,
    moved_this_run: &HashSet<String>,
    rebound_session_ids: &mut Vec<String>,
    failed_session_ids: &mut Vec<String>,
) -> bool {
    if !sessions.durable_session_record_is_absent(session_id) {
        return false;
    }
    if !sessions.workspace_binding_artifacts_exist(session_id) {
        return true;
    }
    if finally_stale {
        failed_session_ids.push(session_id.to_string());
    } else if moved_this_run.contains(session_id) {
        rebound_session_ids.push(session_id.to_string());
    }
    true
}

/// One to-lane candidate of the GUI's `admit_rebind_retry_candidate` scan
/// (its eviction-candidate half needs the desktop runtime pools and stays a
/// disclosed deviation): a session whose metadata cannot be read, or whose
/// recorded workspace does not match its binding, joins the metadata replay;
/// an already-synced session is skipped. Deduplication keeps the lane
/// outcomes' entries authoritative — a session the lanes already rewrote is
/// never reclassified by this pass.
fn admit_to_lane_retry_candidate(
    session_id: String,
    bound_path: PathBuf,
    sessions: &SessionStore,
    metadata_targets: &mut Vec<(String, PathBuf)>,
    to_lane_admitted: &mut HashSet<String>,
) {
    if metadata_targets.iter().any(|(id, _)| *id == session_id) {
        return;
    }
    let needs_metadata_sync = match sessions.load(&session_id) {
        Ok(session) => {
            // Same folded identity comparison as the GUI's to-lane scan
            // (`filesystem_path_identity_key` + the trailing-separator trim
            // the GUI applies to both sides, its round-14 SF-2): a Windows
            // case/separator spelling drift between metadata and binding
            // must not re-admit a healthy session for a whole-record
            // rewrite plus a false "rebound" report entry. The comparison
            // lives on [`folded_workspace_differs`], shared with the
            // metadata-replay classifier; the other Windows deviations this
            // module documents (`path_is_under_root`,
            // `rebind_target_is_same_or_nested`) follow the same fold.
            folded_workspace_differs(&session.metadata.workspace, &bound_path)
        }
        Err(_) => true,
    };
    if needs_metadata_sync {
        to_lane_admitted.insert(session_id.clone());
        metadata_targets.push((session_id, bound_path));
    }
}

/// Report shape: the store-reachable subset of the GUI's
/// `RebindWorkspaceReport` (no `post_busy_session_ids` — that field is
/// produced by the desktop runtime pools this command does not see). A
/// partial run still exits 0 with the failure list visible in both
/// renderings, the GUI's report-and-continue semantics.
fn rebind_report(
    output: OutputMode,
    rebound_session_ids: Vec<String>,
    failed_session_ids: Vec<String>,
    affected_project_ids: Vec<String>,
) -> Result<CliOutcome, CliError> {
    // Scope disclosure, every successful run and both output modes: stderr
    // only, so a `--output json` consumer's stdout parse is unaffected. The
    // writer-interleaving clause names the one window the fence cannot close:
    // `begin_rebind` fences root-accepting project writers in THIS process
    // only, so a live desktop app's own project writes can interleave with
    // this run — each side's write is atomic, and a rerun converges any
    // interleaved half, which is the remedy the note points at.
    note!(
        "note: `projects rebind` migrates stored bindings only; a live desktop app is not \
         fenced against this process — the rebind fence is process-local, so the app's \
         root-accepting project writes can interleave with this run (each write is atomic; \
         a rerun converges any interleaved half), its in-memory bindings keep resolving \
         the old directory until it restarts, and its active turns against the old \
         directory are not reclaimed from here — close the app or re-run the rebind from \
         the desktop for that half"
    );
    let mut human = format!(
        "rebound {} session(s) ({} failed), updated roots of {} project(s)",
        rebound_session_ids.len(),
        failed_session_ids.len(),
        affected_project_ids.len(),
    );
    if !failed_session_ids.is_empty() {
        human.push_str("; failed sessions (a rerun retries them): ");
        human.push_str(&failed_session_ids.join(", "));
    }
    let value = serde_json::json!({
        "rebound_session_ids": rebound_session_ids,
        "failed_session_ids": failed_session_ids,
        "affected_project_ids": affected_project_ids,
    });
    Ok(success(render(output, human, &value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinvou3_lib::features::codex_acp::{AgentBackend, CodexWorkspaceKind};

    /// Round-45 review: the codex fence must see bindings persisted to disk
    /// after an earlier in-process load — a GUI bind landing between the
    /// lane's reload and the fence is exactly the straggler the fence
    /// exists to report, and ACP binds persist index-only, so only a fresh
    /// disk read can see it.
    #[test]
    fn codex_fence_sees_bindings_persisted_after_an_earlier_load() {
        // Lock first, fixture second: the fixture's Drop restores the
        // previous PINVOU3_HOME while the lock is still held.
        let _env_lock = crate::support::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let root = crate::support::test_support::TempHome::new("projects-fence");
        let from = root.join("from-dir");
        std::fs::create_dir_all(&from).expect("create from dir");

        // An instance loaded before the bind exists — the lane's stale view.
        let stale = SessionAgentStore::empty_without_loading();
        let mut final_stale: Vec<String> = Vec::new();
        fence_stragglers_from_disk(&from, &mut final_stale);
        assert!(
            final_stale.is_empty(),
            "no bindings exist yet: {final_stale:?}"
        );

        // The concurrent GUI writer binds a session under `from` on disk.
        // The fence's owner gate stats the session's SavedSession record
        // (`<home>/sessions/<id>.json`, never parsed on this path), so the
        // fixture plants a minimal one — exactly the file a real session
        // boot would have left behind.
        let sessions_root = root.join("sessions");
        std::fs::create_dir_all(&sessions_root).expect("create sessions root");
        std::fs::write(sessions_root.join("fence-session.json"), "{}")
            .expect("plant the owner record");
        let writer = SessionAgentStore::load_or_empty();
        writer
            .set_acp_workspace(
                "fence-session",
                AgentBackend::CodexAcp,
                CodexWorkspaceKind::Project,
                Some(from.clone()),
                Vec::new(),
            )
            .expect("bind the session under from");

        // The stale instance still sees nothing under `from` — the bug
        // shape the fence used to have.
        assert!(
            stale.sessions_under_workspace(&from).is_empty(),
            "the pre-bind instance must not see the on-disk binding"
        );
        // The disk-backed fence does, which is what makes the documented
        // "a rerun converges them" reachable for this class.
        fence_stragglers_from_disk(&from, &mut final_stale);
        assert_eq!(final_stale, vec!["fence-session".to_owned()]);
    }

    fn project_fixture(name: &str, roots: Vec<PathBuf>) -> Project {
        let now = chrono::Utc::now();
        Project {
            id: "prj-fixture".to_owned(),
            name: name.to_owned(),
            roots,
            position: 0,
            created_at: now,
            updated_at: now,
            origin: None,
            last_primary_root: None,
        }
    }

    /// The human `projects list` row is a four-column tab-separated record
    /// and `projects_contract.rs` asserts that shape. A name or a root path
    /// carrying a tab, a newline or an ESC must not be able to break it:
    /// the store keeps such a name verbatim (it only trims the ends), so
    /// without the column collapse a single project would render as two rows
    /// with five columns between them, and the ESC would reach the terminal.
    #[test]
    fn list_row_keeps_four_columns_when_the_name_and_roots_carry_control_characters() {
        let row = project_row(
            &project_fixture(
                "Alpha\tBeta\nGamma\x1b[31m",
                vec![PathBuf::from("/tmp/one\ttwo"), PathBuf::from("/tmp/three")],
            ),
            2,
        );
        assert_eq!(
            row.lines().count(),
            1,
            "the row must stay one line: {row:?}"
        );
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(columns.len(), 4, "the row must keep four columns: {row:?}");
        assert_eq!(columns[0], "prj-fixture");
        assert_eq!(columns[1], "Alpha Beta Gamma [31m");
        assert_eq!(columns[2], "2");
        assert_eq!(columns[3], "/tmp/one two, /tmp/three");
        assert!(
            !row.contains('\x1b'),
            "ESC must not reach the terminal: {row:?}"
        );
    }

    /// The collapse is a rendering choice, not a data change: a name without
    /// control characters must render byte-for-byte, and a project with no
    /// roots must keep the "-" placeholder rather than an empty cell.
    #[test]
    fn list_row_leaves_ordinary_names_and_empty_roots_untouched() {
        let row = project_row(&project_fixture("Alpha", Vec::new()), 0);
        assert_eq!(row, "prj-fixture\tAlpha\t0\t-");
    }

    /// Tier-2 containment must match on whole components, the way the
    /// frontend's hand-written boundary check does. A shallower root that is
    /// only a string prefix of the workspace ("/srv/app" vs "/srv/appdata")
    /// must NOT capture it, or the ungroup gate would believe a session is
    /// grouped when the GUI shows it ungrouped.
    #[test]
    fn tier_two_containment_matches_components_not_string_prefixes() {
        let workspace = PathBuf::from("/srv/appdata/repo");
        assert!(path_is_under_root(&workspace, Path::new("/srv/appdata")));
        assert!(path_is_under_root(
            &workspace,
            Path::new("/srv/appdata/repo")
        ));
        assert!(path_is_under_root(&workspace, Path::new("/srv/appdata/")));
        assert!(!path_is_under_root(&workspace, Path::new("/srv/app")));
        assert!(!path_is_under_root(
            &workspace,
            Path::new("/srv/appdata/repo/sub")
        ));
        // A blank root degenerates to "every absolute path" in the frontend's
        // string comparison; one hand-edited empty root must not swallow every
        // session here.
        assert!(!path_is_under_root(&workspace, Path::new("")));
    }

    /// Round-38 review: the nesting rejection must be component-boundary
    /// exact (`/a/bc` is not nested in `/a/b`) and trailing-separator
    /// neutral (`/a/b/` is the same directory as `/a/b`) on every platform;
    /// the case-folded half of the identity keys is Windows-only by
    /// construction (the adapter folds where the OS folds) and lives in the
    /// platform-gated test below so a CI leg actually executes it.
    #[test]
    fn rebind_nesting_rejection_is_component_exact_and_slash_neutral() {
        assert!(rebind_target_is_same_or_nested(
            Path::new("/a/b/new"),
            Path::new("/a/b")
        ));
        assert!(rebind_target_is_same_or_nested(
            Path::new("/a/b"),
            Path::new("/a/b/new")
        ));
        // The subpath-geometry shape the whole gate exists for.
        assert!(!rebind_target_is_same_or_nested(
            Path::new("/a/bc"),
            Path::new("/a/b")
        ));
        // Trailing separators are noise on either side.
        assert!(rebind_target_is_same_or_nested(
            Path::new("/a/b/new"),
            Path::new("/a/b/")
        ));
        assert!(!rebind_target_is_same_or_nested(
            Path::new("/a/bc/"),
            Path::new("/a/b")
        ));
        // Disjoint roots never nest.
        assert!(!rebind_target_is_same_or_nested(
            Path::new("/x/y"),
            Path::new("/a/b")
        ));
    }

    /// Round-46 review: the Windows case-fold half of the nesting gate used
    /// to be an inner `#[cfg(windows)]` block inside the test above, which
    /// compiles out on the Linux leg and executes on no CI leg (the Windows
    /// regression step runs only its named filters). Standalone
    /// platform-gated test plus a filter on the Windows regression step so
    /// the assertion actually runs where the OS folds case.
    #[cfg(windows)]
    #[test]
    fn rebind_nesting_rejection_folds_case_where_the_os_folds() {
        // Folded (and therefore rejected) where the OS folds case,
        // verbatim (and therefore allowed past THIS predicate — the folded
        // equality short-circuit upstream still catches the
        // exact-respawned shape) where it does not.
        assert!(rebind_target_is_same_or_nested(
            Path::new("C:\\Data\\Proj\\new"),
            Path::new("c:\\data\\proj")
        ));
    }

    /// Round-53 review P2 (cfg(unix): a trailing `\` is a legal filename
    /// character only there): moving a directory literally named `proj\`
    /// onto its distinct sibling `proj` must REBIND. The no-op comparison
    /// used to trim both separators off the raw paths before keying, which
    /// made the two spellings compare equal and return an empty no-op
    /// success while every store binding stayed at the vanished source —
    /// reproduced end-to-end on Linux before the fix. Driven through the
    /// real stores (a created SavedSession plus a codex lane binding), so
    /// the lane rewrites behind the report are pinned, not just a
    /// predicate.
    #[cfg(unix)]
    #[test]
    fn rebind_translates_a_literal_trailing_backslash_directory_name() {
        let _env_lock = crate::support::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = crate::support::test_support::TempHome::new("projects-backslash");
        // Rebind matches in the canonicalized domain (`rebind_source_display`
        // resolves through existing ancestors), so the fixture must seed the
        // stores with a canonical root: on macOS `temp_dir()` hands out
        // `/var/folders/...` while canonicalization yields
        // `/private/var/folders/...`, and a raw-path binding would live in
        // another domain than the rebind key — an alias artifact of the
        // fixture, not the backslash behavior this test pins.
        let root = std::fs::canonicalize(&*home).expect("canonicalize temp home");
        let from = root.join("proj\\");
        std::fs::create_dir_all(&from).expect("create the backslash directory");
        let sessions = SessionStore::boot().expect("boot the session store");
        let saved = sessions
            .create_new("probe-model".to_owned(), None, from.clone())
            .expect("create the bound session");
        let session_id = saved.metadata.id;
        SessionAgentStore::load_or_empty()
            .set_acp_workspace(
                &session_id,
                AgentBackend::CodexAcp,
                CodexWorkspaceKind::Project,
                Some(from.clone()),
                Vec::new(),
            )
            .expect("bind the session to the backslash directory");
        let to = root.join("proj");
        std::fs::rename(&from, &to).expect("the user's physical move");

        let outcome = rebind(&from, &to, true, OutputMode::Json).expect("the rebind runs");
        let report: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("a JSON report");
        assert_eq!(
            report["rebound_session_ids"],
            serde_json::json!([session_id]),
            "the rebind must move the binding, not report an empty no-op: {report}"
        );
        assert_eq!(
            report["failed_session_ids"],
            serde_json::json!([]),
            "no lane may fail for this shape: {report}"
        );
        // The durable truth behind the report: the codex index record sits
        // under the destination (and nowhere under the vanished source), and
        // the SavedSession metadata was synced to it.
        let reloaded = SessionAgentStore::load().expect("reload the codex index");
        assert!(
            reloaded
                .sessions_under_workspace(&to)
                .iter()
                .any(|(id, path)| id == &session_id && path == &to),
            "the index record must sit under the destination"
        );
        assert!(
            reloaded.sessions_under_workspace(&from).is_empty(),
            "no record may remain under the vanished backslash spelling"
        );
        assert_eq!(
            sessions
                .load(&session_id)
                .expect("reload the session")
                .metadata
                .workspace,
            to,
            "the SavedSession metadata must be synced to the destination"
        );
    }

    /// Round-53 review: the Windows half of the no-op fold — the helper the
    /// rebind short-circuit now shares must keep collapsing case and BOTH
    /// trailing separator spellings where the OS treats them as aliases. A
    /// trailing `\` reaches the trim already folded to `/` by the identity
    /// key, which is exactly the ordering the round-53 fix pinned; a trim
    /// moved back before the fold would still pass these (on Windows both
    /// separators fold away) but the Unix regression above is what fails
    /// it, on the Linux leg. Executes on the Windows regression leg via its
    /// run_filtered filter; the gate-policy suite pins that line.
    #[cfg(windows)]
    #[test]
    fn rebind_noop_fold_still_collapses_windows_alias_spellings() {
        assert!(!folded_workspace_differs(
            Path::new("C:\\Data\\Proj\\"),
            Path::new("c:\\data\\proj")
        ));
        assert!(!folded_workspace_differs(
            Path::new("C:\\Data\\Proj"),
            Path::new("c:/data/proj/")
        ));
        assert!(!folded_workspace_differs(
            Path::new("C:\\Data\\Proj\\"),
            Path::new("C:\\Data\\Proj/")
        ));
        assert!(folded_workspace_differs(
            Path::new("C:\\Data\\Proj"),
            Path::new("C:\\Data\\Other")
        ));
    }
}
