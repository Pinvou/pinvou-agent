//! Contract tests for the `sessions` and `artifacts` families (GUI-parity
//! project). Parse-level coverage runs against the typed command tree;
//! execute-level coverage only touches pure-storage paths: every test runs
//! against a throwaway `PINVOU3_HOME` — normally booting `SessionStore`
//! directly in the test process (the same standalone constructor the CLI
//! uses); the one exception (the corrupt-index stderr test) spawns the real
//! binary against the same throwaway home. No engine, network, model, or
//! display is involved anywhere in this file, so no `#[ignore]` opt-in
//! tests are needed.

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use pinvou_cli::{ExitCode, OutputMode, parse_args};
use pinvou3_lib::features::sessions::SessionStore;

use common::{
    EnvGuard, HomeGuard, Isolation, create_session_fixture, env_lock, execute_error, expect_failed,
    parsed_debug, run, run_json, run_ok, unique_root, usage_error,
};

/// Rewrites the persisted `SavedSession` JSON in place (the CLI reads
/// transcripts from the same store file).
fn mutate_session_record(id: &str, mutate: impl FnOnce(&mut serde_json::Value)) {
    let home = PathBuf::from(std::env::var_os("PINVOU3_HOME").unwrap());
    let path = home.join("sessions").join(format!("{id}.json"));
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    mutate(&mut value);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
}

/// Seeds a two-message transcript.
fn seed_transcript(id: &str, user_text: &str, assistant_text: &str) {
    mutate_session_record(id, |value| {
        value["messages"] = serde_json::json!([
            {"role": "user", "content": [{"type": "text", "text": user_text}]},
            {"role": "assistant", "content": [{"type": "text", "text": assistant_text}]},
        ]);
    });
}

/// Rewrites one seeded message's `role` in place. `role` is a plain `String`
/// on `SavedSession`, so a transcript can carry anything there — including the
/// terminal escapes the body sanitizer exists to stop.
fn set_message_role(id: &str, index: usize, role: &str) {
    mutate_session_record(id, |value| {
        value["messages"][index]["role"] = serde_json::json!(role);
    });
}

/// Seeds one markdown artifact under `sessions_root/<id>/workspace` and
/// tracks it on the session through the store (the same feature-layer call
/// the GUI `save_session_artifacts` command makes). Returns the canonicalized
/// path: the CLI canonicalizes stored artifact paths (session containment
/// check), so expectations must use the canonical form (on macOS $TMPDIR
/// canonicalizes to /private/var/...).
fn seed_tracked_artifact(home: &HomeGuard, id: &str, file_name: &str, content: &str) -> PathBuf {
    let workspace_dir = home.workspace_of(id);
    std::fs::create_dir_all(&workspace_dir).unwrap();
    let artifact = workspace_dir.join(file_name);
    std::fs::write(&artifact, content).unwrap();
    let artifact = std::fs::canonicalize(&artifact).unwrap();
    let store = SessionStore::boot().expect("boot session store");
    store
        .update_artifacts(id, vec![artifact.to_string_lossy().to_string()])
        .expect("track artifact");
    drop(store);
    artifact
}

// ── parse-level coverage ────────────────────────────────────────────────────

#[test]
fn every_sessions_subcommand_parses_and_unknown_flags_exit_two() {
    let _env_guard = env_lock();
    let valid: Vec<Vec<&str>> = vec![
        vec!["pinvou", "sessions", "list"],
        vec!["pinvou", "sessions", "list", "--archived"],
        vec!["pinvou", "sessions", "list", "--limit", "5"],
        vec!["pinvou", "sessions", "show", "s-1"],
        vec!["pinvou", "sessions", "show", "s-1", "--last", "2", "--full"],
        vec!["pinvou", "sessions", "rename", "s-1", "new", "title"],
        vec!["pinvou", "sessions", "pin", "s-1"],
        vec!["pinvou", "sessions", "unpin", "s-1"],
        vec!["pinvou", "sessions", "archive", "s-1"],
        vec!["pinvou", "sessions", "restore", "s-1"],
        vec!["pinvou", "sessions", "delete", "s-1", "--yes"],
        vec!["pinvou", "sessions", "delete", "s-1"],
        vec!["pinvou", "sessions", "export", "s-1"],
        vec!["pinvou", "sessions", "export", "s-1", "--format", "json"],
        vec!["pinvou", "sessions", "export", "s-1", "--output", "out.md"],
        vec!["pinvou", "sessions", "timeline", "s-1"],
        vec!["pinvou", "sessions", "subagents", "s-1"],
        vec!["pinvou", "sessions", "folder", "s-1"],
    ];
    for arguments in &valid {
        // The Sessions command tree is dispatched exclusively through the
        // Sessions variant; the shared harness assertion freezes the family
        // prefix and the subcommand token's capitalized variant in the
        // derived Debug form (the type is not nameable from integration
        // tests).
        common::assert_family_parse("Sessions(", arguments);
    }

    let invalid: Vec<Vec<&str>> = vec![
        vec!["pinvou", "sessions"],
        vec!["pinvou", "sessions", "bogus"],
        vec!["pinvou", "sessions", "list", "--bogus"],
        vec!["pinvou", "sessions", "list", "--limit", "0"],
        vec!["pinvou", "sessions", "list", "--limit", "-1"],
        vec!["pinvou", "sessions", "list", "--archived", "--archived"],
        vec!["pinvou", "sessions", "show"],
        vec!["pinvou", "sessions", "show", "s-1", "--nope"],
        vec!["pinvou", "sessions", "rename", "s-1"],
        vec!["pinvou", "sessions", "pin"],
        vec!["pinvou", "sessions", "pin", "s-1", "--extra"],
        vec!["pinvou", "sessions", "delete", "s-1", "--nope"],
        vec!["pinvou", "sessions", "export", "s-1", "--format", "html"],
        vec!["pinvou", "sessions", "export", "s-1", "--format"],
        vec!["pinvou", "sessions", "timeline"],
        vec!["pinvou", "sessions", "timeline", "s-1", "--full"],
    ];
    for arguments in &invalid {
        usage_error(arguments);
    }
}

#[test]
fn every_artifacts_subcommand_parses_and_unknown_flags_exit_two() {
    let _env_guard = env_lock();
    let valid: Vec<Vec<&str>> = vec![
        vec!["pinvou", "artifacts", "list"],
        vec!["pinvou", "artifacts", "list", "--session", "s-1"],
        vec!["pinvou", "artifacts", "read", "s-1", "artifacts/a.md"],
        vec![
            "pinvou",
            "artifacts",
            "write",
            "s-1",
            "artifacts/a.md",
            "--file",
            "in.md",
        ],
        vec![
            "pinvou",
            "artifacts",
            "write",
            "s-1",
            "artifacts/a.md",
            "--stdin",
        ],
    ];
    for arguments in &valid {
        let debug = parsed_debug(arguments);
        assert!(debug.starts_with("Artifacts("), "{arguments:?} -> {debug}");
    }

    let invalid: Vec<Vec<&str>> = vec![
        vec!["pinvou", "artifacts"],
        vec!["pinvou", "artifacts", "bogus"],
        vec!["pinvou", "artifacts", "list", "--nope"],
        vec!["pinvou", "artifacts", "list", "--session"],
        vec!["pinvou", "artifacts", "read"],
        vec!["pinvou", "artifacts", "read", "s-1"],
        vec!["pinvou", "artifacts", "read", "s-1", "a.md", "--extra"],
        vec![
            "pinvou",
            "artifacts",
            "write",
            "s-1",
            "a.md",
            "extra.md",
            "--file",
            "in.md",
        ],
        vec!["pinvou", "artifacts", "write", "s-1"],
        vec!["pinvou", "artifacts", "write", "s-1", "a.md"],
        vec![
            "pinvou",
            "artifacts",
            "write",
            "s-1",
            "a.md",
            "--file",
            "a.md",
            "--stdin",
        ],
        vec!["pinvou", "artifacts", "write", "s-1", "a.md", "--file"],
        vec!["pinvou", "artifacts", "write", "s-1", "a.md", "--bogus"],
    ];
    for arguments in &invalid {
        usage_error(arguments);
    }
}

#[test]
fn sessions_delete_without_yes_is_a_usage_error() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "delete-needs-yes", Isolation::ProductHome);
    let id = create_session_fixture();
    let error = execute_error(&["pinvou", "sessions", "delete", &id]);
    assert_eq!(error.exit_code(), ExitCode::Usage);
    assert!(error.to_string().contains("--yes"));
    // The session must still exist.
    assert!(home.session_record(&id).is_file());
}

/// Round-18 review finding, red-first: `sessions rename <id> see --output
/// json now` used to strip the `--output json` pair out of the MIDDLE of the
/// title (the global scan removed it from anywhere in argv) and store
/// "see now" with exit 0. After the parse_args fix the pair is ordinary
/// family input inside the title, and rename must refuse it as a
/// flag-shaped title: exit 2 and the store untouched. The trailing pair
/// with no garbage after it stays a legal output-mode position.
#[test]
fn rename_trailing_garbage_after_output_json_is_refused_and_leaves_the_store_unchanged() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "rename-output-garbage", Isolation::ProductHome);
    let id = create_session_fixture();
    // A known title first, so "the store is unchanged" is observable.
    run_json(&["pinvou", "sessions", "rename", &id, "original", "title"]);

    // The pair followed by more title words must be refused at PARSE time
    // (a usage error, exit 2), before any store access.
    let message = usage_error(&[
        "pinvou", "sessions", "rename", &id, "see", "--output", "json", "now",
    ]);
    assert!(
        message.contains("cannot accept a title containing"),
        "the refusal must name the title-pair rule: {message}"
    );

    // Store unchanged: the persisted title survives the refused rename.
    let value = run_json(&["pinvou", "sessions", "show", &id]);
    assert_eq!(value["title"], "original title");
    assert!(home.session_record(&id).is_file());

    // The same pair at the END of the line (legal position) keeps working:
    // mode applied, title made of the words before it.
    let value = run_json(&["pinvou", "sessions", "rename", &id, "plain", "title"]);
    assert_eq!(value["action"], "renamed");
    assert_eq!(value["title"], "plain title");
    let value = run_json(&["pinvou", "sessions", "show", &id]);
    assert_eq!(value["title"], "plain title");
}

// ── execute-level coverage (pure storage, temp PINVOU3_HOME) ───────────────

#[test]
fn sessions_list_on_empty_store_returns_empty_output() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "list-empty", Isolation::ProductHome);
    assert_eq!(run_ok(&["pinvou", "sessions", "list"]), "");

    assert_eq!(
        run_ok(&["pinvou", "--output", "json", "sessions", "list"]),
        r#"{"sessions":[]}"#
    );
}

/// Stored titles are verbatim and legitimately contain control characters
/// (the GUI's attachment marker embeds "\n\n"): the human TSV row must
/// collapse them so the row stays one line per session, while JSON keeps
/// the real title.
#[test]
fn sessions_list_collapses_control_characters_in_human_titles() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "list-control-chars", Isolation::ProductHome);
    let id = create_session_fixture();
    let raw_title = "line1\nline2\tcol\x07end";
    run_json(&["pinvou", "sessions", "rename", &id, raw_title]);

    let human = run_ok(&["pinvou", "sessions", "list"]);
    // The row is one line: the title's embedded newline must not split it.
    assert_eq!(human.lines().count(), 1);
    assert!(
        !human.contains('\x07'),
        "the bell control character must be collapsed: {human:?}"
    );
    assert!(
        human.contains("line1 line2 col end"),
        "control characters collapse to spaces: {human:?}"
    );
    assert!(
        home.session_record(&id).is_file(),
        "the collapse is a rendering choice; the stored title is untouched"
    );

    let listed = run_json(&["pinvou", "--output", "json", "sessions", "list"]);
    assert_eq!(listed["sessions"][0]["title"], serde_json::json!(raw_title));
}

#[test]
fn sessions_metadata_round_trip_updates_list_and_state() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "round-trip", Isolation::ProductHome);
    let id = create_session_fixture();
    seed_transcript(&id, "hello", "hi there");

    // rename
    let value = run_json(&["pinvou", "sessions", "rename", &id, "new", "title"]);
    assert_eq!(value["action"], "renamed");
    assert_eq!(value["title"], "new title");
    let value = run_json(&["pinvou", "sessions", "show", &id]);
    assert_eq!(value["title"], "new title");
    assert_eq!(value["kind"], "chat");
    assert_eq!(value["message_count"], 2);

    // pin / unpin
    let value = run_json(&["pinvou", "sessions", "pin", &id]);
    assert_eq!(value["action"], "pinned");
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"][0]["pinned"], true);
    run_json(&["pinvou", "sessions", "unpin", &id]);
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"][0]["pinned"], false);

    // archive hides from the default list and shows under --archived
    run_json(&["pinvou", "sessions", "archive", &id]);
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 0);
    let archived = run_json(&["pinvou", "sessions", "list", "--archived"]);
    assert_eq!(archived["sessions"][0]["id"], id);
    assert_eq!(archived["sessions"][0]["archived"], true);

    // restore brings it back
    run_json(&["pinvou", "sessions", "restore", &id]);
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"][0]["id"], id);
    assert_eq!(listed["sessions"][0]["archived"], false);

    // human list renders one stable column-ish line
    let outcome = run(&["pinvou", "sessions", "list"]).expect("human list");
    let line = outcome.stdout.lines().next().unwrap_or_default();
    let columns: Vec<&str> = line.split('\t').collect();
    assert_eq!(columns[0], id);
    assert_eq!(columns[2], "-");
    assert_eq!(columns[3], "chat");

    // delete --yes removes the session from the store
    let value = run_json(&["pinvou", "sessions", "delete", &id, "--yes"]);
    assert_eq!(value["action"], "deleted");
    assert!(!home.session_record(&id).exists());
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 0);
}

/// Round-28 review: the delete cascade's second half — the
/// `session-agents.json` record removal — had no contract test, so a
/// regression deleting `agents.remove(id)` (which resurrects a ghost
/// `sessions/<id>/code-session.json` via the desktop app's boot backfill)
/// would pass the whole suite. Pins the removal.
#[test]
fn sessions_delete_removes_the_session_agent_index_record() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "delete-cascade", Isolation::ProductHome);
    let id = create_session_fixture();

    // Seed the auxiliary index the app's boot backfill consults. A record
    // with no fields is a valid entry (every field defaults).
    let agents_path = home.path().join("session-agents.json");
    std::fs::write(
        &agents_path,
        serde_json::json!({ "version": 2, "sessions": { id.clone(): {} } }).to_string(),
    )
    .unwrap();

    let value = run_json(&["pinvou", "sessions", "delete", &id, "--yes"]);
    assert_eq!(value["action"], "deleted");
    let agents: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&agents_path).unwrap()).unwrap();
    assert!(
        agents["sessions"].get(&id).is_none(),
        "the index record must be gone, or a desktop-app boot rebuilds a ghost directory"
    );
}

/// Round-50 review: the delete gate probed existence with a full `load`, so
/// a corrupt record JSON exited 1 exactly when deletion is most needed —
/// while the GUI deletes the file without parsing it (the store cascade
/// removes `<id>.json` and `<id>/` and never reads the record). The gate now
/// probes the record file's presence
/// (`durable_session_record_is_absent`, the same fail-closed probe the
/// projects rebind orphan classification uses), so a corrupt record is
/// deletable while an unknown id still exits 1 with the load gate's message.
/// `show` and the other `require_existing` callers keep the strict load: a
/// corrupt record must keep refusing everything that needs to read it.
#[test]
fn sessions_delete_reaches_a_corrupt_record_but_show_still_refuses_it() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "delete-corrupt-record", Isolation::ProductHome);
    let id = create_session_fixture();

    // Corrupt the record the way a crashed writer or a restored backup
    // would, and plant a session directory with the code-session sidecar so
    // the delete cascade has durable state to sweep.
    let record = home.session_record(&id);
    std::fs::write(&record, "not-json-at-all").unwrap();
    let session_dir = home.sessions_root().join(&id);
    std::fs::create_dir_all(home.workspace_of(&id)).unwrap();
    std::fs::write(session_dir.join("code-session.json"), "{}").unwrap();

    // show keeps the strict load: the parse error surfaces (exit 1) through
    // the same load_session context as before, and the record is untouched.
    let error = expect_failed(&["pinvou", "sessions", "show", &id]);
    let message = error.to_string();
    assert!(
        message.contains(&format!("sessions show({id})"))
            && message.contains(&format!("load_session({id})")),
        "show must fail on the record load, not a lookup shortcut: {message}"
    );
    assert!(
        std::fs::read_to_string(&record).unwrap() == "not-json-at-all",
        "a refused show must not rewrite the corrupt record"
    );

    // delete --yes reaches the corrupt record: exit 0, and the record plus
    // the session directory (sidecars included) are swept.
    let value = run_json(&["pinvou", "sessions", "delete", &id, "--yes"]);
    assert_eq!(value["action"], "deleted");
    assert!(
        !record.exists(),
        "the corrupt record must be removed by the delete"
    );
    assert!(
        !session_dir.exists(),
        "the session directory cascade must still run for a corrupt record"
    );

    // Unknown ids keep the existing gate: exit 1 with the load-based
    // message, never a "deleted" answer.
    let error = expect_failed(&["pinvou", "sessions", "delete", "missing-session", "--yes"]);
    assert!(
        error
            .to_string()
            .contains("sessions delete(missing-session)"),
        "the unknown-id refusal must carry the usual store_error shape: {error}"
    );
    assert!(
        !home.session_record("missing-session").exists(),
        "the refused delete must not have created anything"
    );
}

#[test]
fn sessions_delete_refuses_a_corrupt_index_instead_of_persisting_an_empty_table() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "delete-corrupt-index", Isolation::ProductHome);
    let id = create_session_fixture();

    // Round-40 review: this process is a second writer of the index, so a
    // file it cannot parse must REFUSE the record cleanup instead of the
    // boot-owner bless-and-replace — whose empty-table persist dropped
    // every other record. The corrupt file is left in place for repair.
    let agents_path = home.path().join("session-agents.json");
    std::fs::write(&agents_path, "{not json").unwrap();

    let error = execute_error(&["pinvou", "sessions", "delete", &id, "--yes"]);
    assert!(
        error.to_string().contains("session-agents.json"),
        "the refusal must name the store: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(&agents_path).unwrap(),
        "{not json",
        "the corrupt index must be left for repair, not replaced"
    );

    // Round-45 review: the delete only needs the index's PATH, so it must
    // not load the corrupt file — the app-side `load_or_empty` prints a
    // "starting empty" stderr line on exactly this corruption, which
    // polluted the refusal output the user has to act on. The in-process
    // harness cannot capture that stderr, so this runs the real binary
    // (inheriting the fixture home) against a fresh session (the refusal
    // above still deleted the first one at the store level).
    let subprocess_id = create_session_fixture();
    // Re-corrupt the index in case the fixture creation touched it.
    std::fs::write(&agents_path, "{not json").unwrap();
    let spawned = std::process::Command::new(env!("CARGO_BIN_EXE_pinvou"))
        .args(["sessions", "delete", &subprocess_id, "--yes"])
        .output()
        .expect("spawn the pinvou binary");
    assert_eq!(
        spawned.status.code(),
        Some(1),
        "the corrupt index must still refuse: {}",
        String::from_utf8_lossy(&spawned.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&spawned.stdout),
        String::from_utf8_lossy(&spawned.stderr)
    );
    assert!(
        !combined.contains("starting empty"),
        "path-sourcing the index must not print the app-side boot recovery line: {combined}"
    );
    assert!(
        combined.contains("session-agents.json"),
        "the refusal must still name the store: {combined}"
    );
}

/// Round-49 review: the delete cascade's third half — the `projects.json`
/// assignment prune (`ProjectStore::forget_session`, the best-effort mirror
/// of the desktop's `session_deleted_hook`) — had no contract test, so a
/// regression dropping it left the dead id in `projects list` forever in a
/// CLI-only workflow. Seeds the assignment through the app-side
/// `ProjectStore` (the same store the GUI commands drive), deletes the
/// session through the real CLI, and asserts the assignment is gone from
/// `projects list`.
#[test]
fn sessions_delete_prunes_the_projects_assignment() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "delete-projects-prune", Isolation::ProductHome);
    let id = create_session_fixture();

    // Seed a projects.json assignment through the app-side store the GUI
    // commands drive (the same standalone constructor the CLI's projects
    // family uses), then prove the seed took before the delete runs.
    let projects = pinvou3_lib::features::projects::ProjectStore::boot();
    let project = projects
        .create_project("PruneTarget".to_owned(), Vec::new())
        .expect("create project");
    projects
        .move_session_to_project(&id, Some(&project.id), None)
        .expect("assign the session");
    drop(projects);
    let listed = run_json(&["pinvou", "projects", "list"]);
    assert_eq!(
        listed["assignments"][id.as_str()],
        project.id,
        "the seeded assignment must be visible before the delete"
    );

    let value = run_json(&["pinvou", "sessions", "delete", &id, "--yes"]);
    assert_eq!(value["action"], "deleted");
    let listed = run_json(&["pinvou", "projects", "list"]);
    assert!(
        listed["assignments"].get(id.as_str()).is_none(),
        "the dead id must be pruned from the assignments map: {listed}"
    );
}

#[test]
fn sessions_show_limits_and_exports_transcript() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "show-export", Isolation::ProductHome);
    let id = create_session_fixture();
    seed_transcript(&id, "hello", "hi there");

    // --last 1 windows the rendered messages; message_count stays the
    // session total (GUI semantics) with the window size reported separately
    let value = run_json(&["pinvou", "sessions", "show", &id, "--last", "1"]);
    assert_eq!(value["message_count"], 2);
    assert_eq!(value["shown_message_count"], 1);
    assert_eq!(value["messages"][0]["role"], "assistant");
    assert_eq!(value["messages"][0]["text"], "hi there");

    // The human header mirrors the JSON fields: session total plus the
    // windowed count, not the windowed count as the total.
    let outcome =
        run(&["pinvou", "sessions", "show", &id, "--last", "1"]).expect("human show with --last");
    assert!(
        outcome.stdout.contains("messages: 2 (showing 1)"),
        "human show with --last reported the wrong message counts"
    );
    let outcome = run(&["pinvou", "sessions", "show", &id]).expect("human show");
    assert!(
        outcome.stdout.contains("messages: 2 (showing 2)"),
        "human show reported the wrong message counts"
    );

    // markdown export is a human-readable transcript with role headers
    let outcome = run(&["pinvou", "sessions", "export", &id]).expect("markdown export");
    assert!(outcome.stdout.contains("## user"));
    assert!(outcome.stdout.contains("## assistant"));
    assert!(outcome.stdout.contains("hello"));
    assert!(outcome.stdout.contains("hi there"));

    // json export carries the SavedSession content
    let value = run_json(&["pinvou", "sessions", "export", &id, "--format", "json"]);
    let saved: serde_json::Value =
        serde_json::from_str(value["content"].as_str().unwrap()).unwrap();
    assert_eq!(saved["metadata"]["id"], id);
    assert_eq!(saved["messages"][0]["role"], "user");

    // --output writes the export to a file instead of stdout
    let destination = unique_root("pinvou-cli-export").with_extension("md");
    let value = run_json(&[
        "pinvou",
        "sessions",
        "export",
        &id,
        "--output",
        destination.to_str().unwrap(),
    ]);
    assert_eq!(value["format"], "markdown");
    assert_eq!(value["output"], destination.display().to_string());
    let written = std::fs::read_to_string(&destination).unwrap();
    assert!(written.contains("## user"));
    assert!(written.contains("hello"));

    // An existing destination is refused, not overwritten: the transcript
    // store itself is plain files, so a silent overwrite could destroy a
    // stored session with exit 0.
    let error = expect_failed(&[
        "pinvou",
        "sessions",
        "export",
        &id,
        "--output",
        destination.to_str().unwrap(),
    ]);
    assert!(
        error.to_string().contains("refusing to overwrite"),
        "the existing-destination export must be refused by the overwrite guard \
         (round-36 review: the full error Display is not interpolated here — a \
         CliError Display can carry oauth login material, and formatting it \
         into the panic payload trips the cleartext-logging scanner)"
    );
    // The first export's content survived the refusal untouched.
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), written);
    std::fs::remove_file(&destination).unwrap();

    // exporting an unknown session fails at host level (exit 1)
    expect_failed(&["pinvou", "sessions", "export", "missing-session"]);
}

#[test]
fn sessions_timeline_reads_timing_events_and_tolerates_missing_file() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "timeline", Isolation::ProductHome);
    let id = create_session_fixture();

    // No timing sidecar yet: empty output, no error.
    let outcome = run(&["pinvou", "sessions", "timeline", &id]).expect("empty timeline");
    assert_eq!(outcome.stdout, "");

    let session_dir = home.sessions_root().join(&id);
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(
        session_dir.join("timing_events.jsonl"),
        format!(
            "{{\"event\":\"user_start\",\"session_id\":\"{id}\",\"turn_id\":\"t2\",\"timestamp\":2000,\"ts\":\"t2-start\"}}\n\
             {{\"event\":\"assistant_done\",\"session_id\":\"{id}\",\"turn_id\":\"t2\",\"timestamp\":3000,\"ts\":\"t2-done\",\"status\":\"ok\"}}\n\
             {{\"event\":\"user_start\",\"session_id\":\"{id}\",\"turn_id\":\"t1\",\"timestamp\":1000,\"ts\":\"t1-start\"}}\n\
             {{\"event\":\"model_recovery\",\"session_id\":\"{id}\",\"turn_id\":\"t2\",\"timestamp\":2400,\"ts\":\"1970-01-01T00:00:02.400Z\",\"model_recovery\":{{\"state\":\"waiting\",\"attempt\":2,\"max_attempts\":20,\"operation_id\":\"fixture-operation\",\"turn_id\":\"fixture-turn\",\"next_retry_at_ms\":4800}}}}\n\
             {{\"event\":\"model_recovery_terminal\",\"session_id\":\"{id}\",\"turn_id\":\"agent:worker\",\"timestamp\":2500,\"ts\":\"1970-01-01T00:00:02.500Z\",\"agent_id\":\"worker\",\"status\":\"cancelled\"}}\n\
             {{\"event\":\"future_event\",\"session_id\":\"{id}\",\"turn_id\":\"t2\",\"timestamp\":2700,\"ts\":\"1970-01-01T00:00:02.700Z\"}}\n\
             not-json-at-all\n"
        ),
    )
    .unwrap();

    // Known events come back ascending, while malformed and unknown records are skipped.
    let value = run_json(&["pinvou", "sessions", "timeline", &id]);
    let events = value["events"].as_array().unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(events[0]["turn_id"], "t1");
    assert_eq!(events[2]["event"], "model_recovery");
    assert_eq!(events[2]["model_recovery"]["attempt"], 2);
    assert_eq!(
        events[2]["model_recovery"]["operation_id"],
        "fixture-operation"
    );
    assert_eq!(events[3]["event"], "model_recovery_terminal");
    assert_eq!(events[3]["agent_id"], "worker");
    assert_eq!(events[4]["event"], "assistant_done");
    assert_eq!(events[4]["status"], "ok");

    let outcome = run(&["pinvou", "sessions", "timeline", &id]).expect("human timeline");
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[0].contains("t1-start"));
    assert!(lines[3].contains("model_recovery_terminal"));
}

/// The sidecar layer's `set_pinned` / `set_hidden` USED to return `()`:
/// they caught a failed persist, rolled the in-memory cache back to the
/// durable state and only reported on stderr (they now propagate the
/// persist failure, which the CLI's post-write verification below also
/// depends on). Without that verification the CLI printed "pinned <id>"
/// and exited 0 with nothing written, so a script on a read-only
/// `~/.pinvou3` recorded a pin (or an archive) that no later run can see.
/// Round-34 P2-6 reproduction: at the cap, `sessions restore` of the OLDEST
/// archived record must DECLINE (keeping the archive) instead of leaving the
/// restored record as the oldest counted one. The pre-fix sequence let the
/// restore succeed and the NEXT command's store-open boot sweep deleted the
/// conversation before `sessions show` ever read it.
#[test]
fn restore_of_the_oldest_archived_record_declines_at_the_cap_and_keeps_the_archive() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "restore-oldest-cap", Isolation::ProductHome);

    // The protagonist: created first and stamped deterministically oldest,
    // then archived.
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    mutate_session_record(&protagonist, |value| {
        value["metadata"]["created_at"] = serde_json::json!("2020-01-01T00:00:00Z");
        value["metadata"]["updated_at"] = serde_json::json!("2020-01-01T00:00:00Z");
    });
    let value = run_json(&["pinvou", "sessions", "archive", &protagonist]);
    assert_eq!(value["action"], "archived");

    // 500 unpinned filler records put the counted population at exactly the
    // cap; the archived protagonist is exempt from the count.
    let filler = SessionStore::boot().expect("boot the filler store");
    for _ in 0..500 {
        filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
    }
    drop(filler);

    // The restore must DECLINE: at the cap the restored record is the oldest
    // counted record and the next store-open sweep would delete it.
    let error = expect_failed(&["pinvou", "sessions", "restore", &protagonist]);
    let message = error.to_string();
    assert!(
        message.contains("the archive is kept"),
        "the refusal must state that the archive is kept: {message}"
    );

    // The archive survived: the record is still on disk and still exempt.
    assert!(
        home.session_record(&protagonist).exists(),
        "the declined restore must keep the record"
    );
    let hidden = std::fs::read_to_string(home.sessions_root().join("_hidden_sessions.json"))
        .expect("the hidden registry must stay readable");
    assert!(
        hidden.contains(&protagonist),
        "the declined restore must keep the archive exemption"
    );

    // The pre-fix failure mode — the NEXT command's boot sweep deleting the
    // conversation before the first read — cannot happen: `show` still
    // serves the archived record.
    run_json(&["pinvou", "sessions", "show", &protagonist]);
    assert!(
        home.session_record(&protagonist).exists(),
        "the archived record must survive the follow-up show"
    );
}

/// The safe arm of the restore-capacity gate: restoring an archived record
/// whose age is not the oldest proceeds, resolves the capacity immediately
/// (the sweep's victim is some other counted record), and keeps the restored
/// record readable by the follow-up `show`.
#[test]
fn restore_of_a_fresh_archived_record_succeeds_and_resolves_the_capacity() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "restore-fresh-cap", Isolation::ProductHome);

    // 500 unpinned filler records first: the counted population sits exactly
    // at the cap, and every filler is older than the protagonist below.
    let filler = SessionStore::boot().expect("boot the filler store");
    for _ in 0..500 {
        filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
    }
    drop(filler);

    // The protagonist: created last (newest updated_at), then archived.
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    let value = run_json(&["pinvou", "sessions", "archive", &protagonist]);
    assert_eq!(value["action"], "archived");

    // Restoring the NEWEST archived record at the cap is safe: the sweep's
    // victim is provably some other counted record.
    let value = run_json(&["pinvou", "sessions", "restore", &protagonist]);
    assert_eq!(value["action"], "restored");
    assert!(
        home.session_record(&protagonist).exists(),
        "the restored record must survive its own reconciliation"
    );
    run_json(&["pinvou", "sessions", "show", &protagonist]);
    assert!(home.session_record(&protagonist).exists());
}

/// Make the write genuinely impossible and require a non-zero exit plus a
/// message that names the sidecar.
#[cfg(unix)]
#[test]
fn sessions_pin_and_archive_fail_when_the_sidecar_cannot_be_persisted() {
    use std::os::unix::fs::PermissionsExt as _;

    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "sidecar-readonly", Isolation::ProductHome);
    let id = create_session_fixture();

    // The pinned/hidden registries live next to the transcripts, so a
    // read-only sessions directory is exactly the production failure: the
    // transcript still LOADS (reads are unaffected), only the sidecar write
    // is refused.
    let sessions_root = home.sessions_root();
    let original = std::fs::metadata(&sessions_root).unwrap().permissions();
    std::fs::set_permissions(&sessions_root, std::fs::Permissions::from_mode(0o555)).unwrap();

    // Running as root (or on a filesystem that ignores mode bits) bypasses
    // DAC: the writes below would succeed and the expect_err would fail
    // spuriously — restore and skip, like the knowledge/code siblings.
    let probe = sessions_root.join(".dac-probe");
    if std::fs::write(&probe, b"probe").is_ok() {
        std::fs::remove_file(&probe).ok();
        std::fs::set_permissions(&sessions_root, original).unwrap();
        return;
    }

    let pin = run(&["pinvou", "sessions", "pin", &id]);
    let archive = run(&["pinvou", "sessions", "archive", &id]);

    // Restore before asserting: a failing assertion must not leave an
    // unremovable directory behind for HomeGuard's Drop.
    std::fs::set_permissions(&sessions_root, original).unwrap();

    let pin = pin.expect_err("pin must not report success when nothing was written");
    assert_eq!(pin.exit_code(), ExitCode::Failed);
    assert!(
        pin.to_string().contains("pinned-sessions"),
        "the failure must name the sidecar that did not persist: {pin}"
    );
    let archive = archive.expect_err("archive must not report success when nothing was written");
    assert_eq!(archive.exit_code(), ExitCode::Failed);
    assert!(
        archive.to_string().contains("hidden-sessions"),
        "the failure must name the sidecar that did not persist: {archive}"
    );

    // Nothing was written, and the honest report matches: the session is
    // still unpinned and still visible in the default listing.
    let listed = run_json(&["pinvou", "sessions", "list"]);
    assert_eq!(listed["sessions"][0]["id"], id);
    assert_eq!(listed["sessions"][0]["pinned"], false);
    assert_eq!(listed["sessions"][0]["archived"], false);
}

/// A transcript is model-authored text printed straight to a terminal. In
/// human mode the ESC-driven sequences must not survive (they move the
/// cursor, repaint, rewrite the window title) and neither must CR, which
/// redraws the current line over earlier output. The transcript's own
/// newlines and tabs must survive, because they ARE the output the caller
/// asked for. JSON mode keeps the verbatim bytes.
///
/// The message ROLE is the same surface: it is a plain `String` on the
/// deserialized session, not an enum, so a transcript can put an OSC sequence
/// in the `[n] <role>` header of `sessions show` just as easily as in the body
/// below it. Unlike the body it is a single-line header cell, so it also loses
/// its newlines and tabs — a role that spans lines would push the body out of
/// its own header.
#[test]
fn sessions_show_and_export_strip_terminal_escapes_but_keep_transcript_layout() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "transcript-escapes", Isolation::ProductHome);
    let id = create_session_fixture();
    let hostile = "line1\n\tindented\x1b[2J\x1b]0;pwned\x07 tail\roverwrite";
    seed_transcript(&id, "hello", hostile);
    let hostile_role = "assistant\x1b]0;pwned\x07\tspoof\nsecond";
    set_message_role(&id, 1, hostile_role);

    for arguments in [
        vec!["pinvou", "sessions", "show", &id],
        vec!["pinvou", "sessions", "export", &id],
    ] {
        let outcome = run(&arguments).unwrap_or_else(|error| {
            panic!(
                "expected a successful run, got exit class {:?} (round-36 \
                 review: neither the CliError Display nor the argv is \
                 interpolated into this payload — usage/transcript argv can \
                 carry session ids, a cleartext-logging scanner shape)",
                error.exit_code()
            )
        });
        assert!(
            !outcome.stdout.contains('\x1b'),
            "{arguments:?} leaked ESC to the terminal: {:?}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains('\r') && !outcome.stdout.contains('\x07'),
            "{arguments:?} leaked CR/BEL to the terminal: {:?}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("line1\n\tindented"),
            "{arguments:?} destroyed the transcript layout: {:?}",
            outcome.stdout
        );
    }

    // The role header is collapsed as a COLUMN, not as a block: the escape is
    // gone and so are the tab and the newline, so the header stays one line.
    // Each control character becomes its own space (the collapse substitutes
    // one-for-one, it does not squeeze runs), so BEL and TAB leave two.
    let outcome = run(&["pinvou", "sessions", "show", &id]).expect("show must succeed");
    assert!(
        outcome
            .stdout
            .contains("[2] assistant ]0;pwned  spoof second\n"),
        "the role header must be collapsed onto one line: {:?}",
        outcome.stdout
    );

    // JSON mode was never the problem (serde_json escapes everything below
    // 0x20) and must keep reporting the stored bytes.
    let value = run_json(&["pinvou", "--output", "json", "sessions", "show", &id]);
    assert_eq!(value["messages"][1]["text"], serde_json::json!(hostile));
    assert_eq!(
        value["messages"][1]["role"],
        serde_json::json!(hostile_role)
    );
}

/// `sessions export --output` writes the whole conversation — system prompt,
/// every turn, tool calls and their results. A default-umask file (~0644)
/// would hand that to every local user on the machine, so the destination is
/// created 0600 like `code providers export` does.
#[cfg(unix)]
#[test]
fn sessions_export_output_file_is_owner_readable_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "export-mode", Isolation::ProductHome);
    let id = create_session_fixture();
    seed_transcript(&id, "hello", "hi there");

    let destination = unique_root("pinvou-cli-export-mode").with_extension("md");
    run_json(&[
        "pinvou",
        "sessions",
        "export",
        &id,
        "--output",
        destination.to_str().unwrap(),
    ]);
    let mode = std::fs::metadata(&destination)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let _ = std::fs::remove_file(&destination);
    assert_eq!(
        mode, 0o600,
        "an exported transcript must not be group/world readable (got {mode:o})"
    );
}

/// `sessions subagents` renders a four-column tab-separated row whose last
/// two cells are untrusted: `objective` is verbatim from the model's own
/// `agent` tool call and `error` is whatever the failing worker reported. A
/// tab would invent a fifth column and a newline would turn one subagent
/// into two rows, silently breaking every consumer that cuts on `\t`.
///
/// The state cell (column 1) is pinned here too. The foundation defines
/// `failed = done && status != Completed`, so one arm covers every terminal
/// non-success and prints the foundation's own status name — this fixture is
/// a `failed` worker WITH a transcript, which is the only shape that reaches
/// that arm (no transcript short-circuits to "queued" first).
#[test]
fn sessions_subagents_human_row_survives_control_characters_in_model_text() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "subagents-columns", Isolation::ProductHome);
    let id = create_session_fixture();

    // The worker ledger the multiagent transcript listing reads, seeded at
    // the same path the engine writes it to under the session ledger root
    // (`sessions_root/<id>/workspace` for a plain chat session).
    let ledger = home.workspace_of(&id);
    let state_dir = ledger.join(".codewhale").join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(
        state_dir.join("subagents.v1.json"),
        serde_json::json!({
            "schema_version": 1,
            "agents": [],
            "workers": [{
                "spec": {
                    "worker_id": "w-1",
                    "objective": "audit\tthe\nrepo\x1b[31m",
                    "agent_type": "general",
                    "model": "test-model",
                    "workspace": ledger.display().to_string(),
                    "context_mode": "fresh",
                    "fork_context": false,
                    "tool_profile": "inherited",
                    "max_steps": 8,
                    "spawn_depth": 0,
                    "max_spawn_depth": 2,
                },
                "status": "failed",
                "created_at_ms": 1_700_000_000_000_u64,
                "updated_at_ms": 1_700_000_001_000_u64,
                "error": "boom\tdetail\nsecond line",
            }],
        })
        .to_string(),
    )
    .unwrap();
    // The transcript half of the listing: `list` keys the side table off the
    // header line, not off the file name, so a readable header is enough to
    // make `has_transcript` true — which is what lets the row reach the
    // terminal-status arm instead of short-circuiting to "queued".
    let transcripts_dir = state_dir.join("subagent-transcripts");
    std::fs::create_dir_all(&transcripts_dir).unwrap();
    std::fs::write(
        transcripts_dir.join("w-1.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({ "kind": "subagent_transcript_header", "agent_id": "w-1" })
        ),
    )
    .unwrap();

    let outcome = run(&["pinvou", "sessions", "subagents", &id]).expect("subagents must succeed");
    assert_eq!(
        outcome.stdout.lines().count(),
        1,
        "one worker must render as exactly one row: {:?}",
        outcome.stdout
    );
    let columns: Vec<&str> = outcome.stdout.split('\t').collect();
    assert_eq!(
        columns.len(),
        4,
        "the subagents row layout changed: {:?}",
        outcome.stdout
    );
    assert_eq!(columns[0], "w-1");
    assert_eq!(
        columns[1], "failed",
        "a terminal non-success prints the foundation's own status name"
    );
    assert_eq!(columns[2], "audit the repo [31m");
    assert_eq!(columns[3], "boom detail second line");
    assert!(
        !outcome.stdout.contains('\x1b'),
        "ESC must not reach the terminal: {:?}",
        outcome.stdout
    );

    // JSON keeps the verbatim strings: the collapse is a rendering choice.
    let value = run_json(&["pinvou", "--output", "json", "sessions", "subagents", &id]);
    assert_eq!(
        value["subagents"][0]["objective"],
        serde_json::json!("audit\tthe\nrepo\x1b[31m")
    );
}

#[test]
fn sessions_subagents_lists_read_only_and_folder_prints_session_path() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "subagents-folder", Isolation::ProductHome);
    let id = create_session_fixture();

    // A fresh session has dispatched no subagents: empty read-only listing.
    let outcome = run(&["pinvou", "sessions", "subagents", &id]).expect("empty subagents");
    assert_eq!(outcome.stdout, "");
    let value = run_json(&["pinvou", "sessions", "subagents", &id]);
    assert_eq!(value["subagents"].as_array().unwrap().len(), 0);

    let value = run_json(&["pinvou", "sessions", "folder", &id]);
    let expected = home.sessions_root().join(&id);
    assert_eq!(value["path"], expected.display().to_string());
    let outcome = run(&["pinvou", "sessions", "folder", &id]).expect("human folder");
    assert_eq!(outcome.stdout, expected.display().to_string());
}

/// `sessions folder` prints a path assembled from the sandbox home and the
/// session id, and the home comes from `PINVOU3_HOME` — a hostile-but-POSIX-
/// legal directory name (a tab is enough) would otherwise reach the terminal
/// raw through the human line. The path goes through the same column
/// collapse as every other user-controlled cell in this family (list's
/// id/title, export's destination); JSON keeps the verbatim path.
#[test]
fn sessions_folder_human_path_collapses_control_characters_from_the_home_name() {
    let _env_guard = env_lock();
    // The label lands in the sandbox root's directory name, so the tab here
    // puts a real control byte into the resolved session path.
    let home = HomeGuard::new("sessions", "folder\tpoison", Isolation::ProductHome);
    let id = create_session_fixture();

    let expected = home.sessions_root().join(&id);
    assert!(
        expected.display().to_string().contains('\t'),
        "fixture must have planted a tab in the resolved path: {:?}",
        expected
    );

    let outcome = run(&["pinvou", "sessions", "folder", &id]).expect("human folder");
    assert_eq!(outcome.exit_code, ExitCode::Success);
    assert!(
        !outcome.stdout.contains('\t'),
        "the human path must be collapsed: {:?}",
        outcome.stdout
    );
    assert_eq!(
        outcome.stdout,
        expected.display().to_string().replace('\t', " "),
        "the collapse substitutes a space, like every sibling cell"
    );

    // JSON keeps the verbatim path: the collapse is a rendering choice.
    let value = run_json(&["pinvou", "sessions", "folder", &id]);
    assert_eq!(value["path"], expected.display().to_string());
}

#[test]
fn artifacts_list_read_write_round_trip_with_fixture_session() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "artifacts-round-trip", Isolation::ProductHome);
    let id = create_session_fixture();

    // Track the artifact on the session (same feature-layer call the GUI
    // `save_session_artifacts` command makes), then index it cross-session.
    // Relative artifact paths resolve against the session ledger workspace
    // (`sessions_root/<id>/workspace`), the same base the GUI uses.
    let report = seed_tracked_artifact(&home, &id, "report.md", "# Report\n\nfirst version\n");

    // The list row's full field shape (name/ext/category/path, the
    // skipped_sessions disclosure, the read/write payload fields and the
    // human read) is pinned byte-for-byte by artifacts_contract.rs
    // (`artifacts_list_read_write_happy_paths_pin_the_json_contract`) over
    // the same in-process dispatch; only the routing fields the aux-skip
    // assertion below needs are re-checked here.
    let value = run_json(&["pinvou", "artifacts", "list"]);
    let rows = value["artifacts"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_id"], id);

    // Filtered index by --session.
    let value = run_json(&["pinvou", "artifacts", "list", "--session", &id]);
    assert_eq!(value["artifacts"].as_array().unwrap().len(), 1);
    let value = run_json(&["pinvou", "artifacts", "list", "--session", "other"]);
    assert_eq!(value["artifacts"].as_array().unwrap().len(), 0);

    // An aux side-chat session's deliverable stays inside the aux boundary,
    // same as the GUI index this command mirrors (its upstream skips aux
    // stems before parsing): an aux transcript tracking a deliverable must
    // not surface its paths outside the aux session.
    let aux_store = SessionStore::boot().expect("boot session store for aux");
    let aux = aux_store
        .create_new("test-model".to_owned(), None, std::env::temp_dir())
        .expect("create aux session");
    aux_store
        .update_artifacts(&aux.metadata.id, vec![report.to_string_lossy().to_string()])
        .expect("track artifact on aux session");
    drop(aux_store);
    let aux_from = home.session_record(&aux.metadata.id);
    let aux_to = home
        .sessions_root()
        .join(format!("aux-{}.json", aux.metadata.id));
    std::fs::rename(&aux_from, &aux_to).expect("rename aux record to the aux- stem");

    let value = run_json(&["pinvou", "artifacts", "list"]);
    let rows = value["artifacts"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "an aux-session deliverable must not surface in the index: {rows:?}"
    );
    assert_eq!(rows[0]["session_id"], id);

    // write --file overwrites the markdown artifact in place; the read and
    // write payload shapes are pinned by artifacts_contract.rs, so the
    // read-back below is this test's observable.
    let source = unique_root("pinvou-cli-artifact-source").with_extension("md");
    std::fs::write(&source, "# Report\n\nsecond version\n").unwrap();
    run_json(&[
        "pinvou",
        "artifacts",
        "write",
        &id,
        "report.md",
        "--file",
        source.to_str().unwrap(),
    ]);
    std::fs::remove_file(&source).unwrap();
    let outcome =
        run(&["pinvou", "artifacts", "read", &id, "report.md"]).expect("read after write");
    assert_eq!(outcome.stdout, "# Report\n\nsecond version\n");
}

/// `artifacts list` renders a six-column tab-separated row whose untrusted
/// cells come from the record's `storage_path` (the index derives `name`,
/// `ext`, and the whole `path` cell from it) and from the record's
/// `metadata/id` JSON field (`session_id`) — none of which pass the argv
/// validation a `--session` argument gets. A POSIX filename may legally
/// contain `\t`, `\n`, or ESC, and a hand-edited or restored-from-backup
/// record is enough to put either into the row: a tab would invent a seventh
/// column, a newline would turn one deliverable into two rows, and ESC must
/// not reach the terminal — the same contract the `sessions list` tests pin
/// for their titles. The collapse is a rendering choice: JSON keeps the
/// verbatim bytes and the stored bytes are untouched.
#[test]
fn artifacts_list_human_row_survives_control_characters_in_record_fields() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "artifacts-columns", Isolation::ProductHome);
    let id = create_session_fixture();

    // The artifact file exists on disk under a hostile (but POSIX-legal)
    // filename, and is tracked through the store (the same feature-layer
    // call the GUI `save_session_artifacts` command makes). Every cell of
    // the row is derived from this name: name, ext, path, and via metadata
    // even session_id stays the well-formed id here.
    let hostile = seed_tracked_artifact(
        &home,
        &id,
        "poison\trow\njump\x1b]0;pwned\x07.md",
        "# Report\n\nfirst version\n",
    );

    let outcome = run(&["pinvou", "artifacts", "list"]).expect("artifacts list must succeed");
    // One artifact renders as exactly one line, whatever its filename says.
    assert_eq!(
        outcome.stdout.lines().count(),
        1,
        "one artifact must render as exactly one row: {:?}",
        outcome.stdout
    );
    let columns: Vec<&str> = outcome.stdout.split('\t').collect();
    assert_eq!(
        columns.len(),
        6,
        "the artifacts row layout changed: {:?}",
        outcome.stdout
    );
    // name, ext, category, size, session_id, path — in column order.
    assert_eq!(columns[0], "poison row jump ]0;pwned .md");
    assert_eq!(columns[1], "md");
    assert_eq!(columns[2], "doc");
    assert_eq!(columns[3], "# Report\n\nfirst version\n".len().to_string());
    assert_eq!(columns[4], id);
    // The path cell: the canonical path minus its four control characters —
    // the same substitution the renderer applies (dir part has none).
    let expected_path = ["\t", "\n", "\x1b", "\x07"]
        .into_iter()
        .fold(hostile.display().to_string(), |acc: String, byte| {
            acc.replace(byte, " ")
        });
    assert_eq!(columns[5], expected_path);

    // None of the row-breaking bytes may survive in the rendered cells. The
    // file name on disk still carries them verbatim — its raw bytes are
    // `poison\trow\njump\x1b]0;pwned\x07.md`, pinned byte-for-byte by the
    // JSON assert below (the collapse is not a data change) — only the
    // rendered line is clean. A tab or newline inside a cell
    // would show up as a seventh column or a second line, both already pinned
    // above — what the count assertions cannot express is ESC, checked here.
    assert!(
        !outcome.stdout.contains('\x1b'),
        "ESC must not reach the terminal: {:?}",
        outcome.stdout
    );

    // JSON keeps the verbatim record bytes: the collapse is a per-render
    // choice, not a data change.
    let value = run_json(&["pinvou", "artifacts", "list"]);
    assert_eq!(
        value["artifacts"][0]["name"],
        serde_json::json!("poison\trow\njump\x1b]0;pwned\x07.md")
    );
    assert_eq!(
        value["artifacts"][0]["path"],
        serde_json::json!(hostile.display().to_string())
    );
}

/// The `session_id` cell is read out of the record's `metadata/id` JSON
/// field rather than the filename, so a hand-edited record can poison it
/// independently of every other cell. This pins that the collapse covers
/// it too, and that JSON keeps the verbatim value.
#[test]
fn artifacts_list_collapses_a_hostile_metadata_id() {
    let _env_guard = env_lock();
    let home = HomeGuard::new(
        "sessions",
        "artifacts-columns-meta-id",
        Isolation::ProductHome,
    );
    let id = create_session_fixture();

    // Hostile record: the artifact filename carries tab+newline+ESC (covered
    // by the sibling test above); this one poisons only metadata/id.
    seed_tracked_artifact(&home, &id, "report.md", "# Report\n");

    mutate_session_record(&id, |value| {
        value["metadata"]["id"] = serde_json::json!("poison\tid\nnewrow\x1b[2J");
    });

    // JSON mode reports /metadata/id verbatim.
    let json = run_json(&["pinvou", "artifacts", "list"]);
    assert_eq!(
        json["artifacts"][0]["session_id"],
        serde_json::json!("poison\tid\nnewrow\x1b[2J")
    );
    // Human mode collapses it onto the one line.
    let outcome = run(&["pinvou", "artifacts", "list"]).expect("artifacts list must succeed");
    assert_eq!(
        outcome.stdout.lines().count(),
        1,
        "one row: {:?}",
        outcome.stdout
    );
    let columns: Vec<&str> = outcome.stdout.split('\t').collect();
    assert_eq!(columns.len(), 6, "row layout: {:?}", outcome.stdout);
    assert_eq!(columns[4], "poison id newrow [2J");
    // The one-row/6-column assertions above already pin that no cell can
    // contain a tab or a newline; what they cannot express is ESC.
    assert!(
        !outcome.stdout.contains('\x1b'),
        "ESC must not reach the terminal: {:?}",
        outcome.stdout
    );
}

#[test]
fn artifacts_write_rejects_non_markdown_suffix() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "artifacts-md-only", Isolation::ProductHome);
    let id = create_session_fixture();

    let workspace_dir = home.workspace_of(&id);
    std::fs::create_dir_all(&workspace_dir).unwrap();
    std::fs::write(workspace_dir.join("notes.txt"), "plain").unwrap();

    let error = expect_failed(&["pinvou", "artifacts", "write", &id, "notes.txt", "--stdin"]);
    assert!(
        error
            .to_string()
            .contains("only_markdown_artifacts_can_be_edited")
    );
    // The target file is untouched.
    assert_eq!(
        std::fs::read_to_string(workspace_dir.join("notes.txt")).unwrap(),
        "plain"
    );
}

#[test]
fn artifacts_read_rejects_escape_outside_the_session() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "artifacts-containment", Isolation::ProductHome);
    let id = create_session_fixture();

    // A session id is required to exist and the resolved path must stay
    // inside sessions_root/<id>/{artifacts,workspace}.
    expect_failed(&["pinvou", "artifacts", "read", &id, "../../etc/passwd"]);

    let error = expect_failed(&["pinvou", "artifacts", "read", &id, "artifacts/missing.md"]);
    assert!(error.to_string().starts_with("artifact_not_found"));

    // Session ids are restricted to [A-Za-z0-9_-] before any path join.
    let error = execute_error(&["pinvou", "artifacts", "read", "../escape", "a.md"]);
    assert_eq!(error.exit_code(), ExitCode::Usage);
}

/// The session-storage containment is stricter than the GUI's read command,
/// but it says nothing about *what* the file is. An agent can create `.env` or
/// `.ssh/id_rsa` inside its own workspace, and the GUI path policy
/// (`platform::path_policy::check_sensitive_components`) refuses exactly those
/// names — the CLI must too, in both directions, or it becomes the way to lift
/// a credential the other surface will not touch.
///
/// Round-8 review: the resolved-target lane (`resolve_session_artifact`) has
/// component chain — exact components, `.`-component PREFIX
/// (`.env.production`), `env`-component SUFFIX (`production.env`), and the
/// directory-scoped TAILS (`.config/gh/hosts.yml`) — one inline gate leg each.
/// The full-gate pins (check_sensitive_path) cannot see these: deleting any
/// single leg of the inline chain keeps them green. Each leg here is pinned
/// through the real parse_args+execute dispatch, with a benign sibling that
/// must keep reading (component anchoring, not substring matching).
#[test]
fn artifacts_refuses_credential_components_inside_the_session_workspace() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "artifacts-sensitive", Isolation::ProductHome);
    let id = create_session_fixture();

    let workspace_dir = home.workspace_of(&id);
    std::fs::create_dir_all(workspace_dir.join(".ssh")).unwrap();
    std::fs::write(workspace_dir.join(".ssh").join("id_rsa"), "PRIVATE KEY").unwrap();
    std::fs::write(workspace_dir.join(".env"), "TOKEN=secret\n").unwrap();
    // Round-10 review MAJOR: `.env.local` is a family member of the
    // component prefix (`.env.`); the prefix leg is wired only in
    // `resolve_session_artifact`'s `.or_else`, and the upstream unit pins
    // cannot reach this consumer — driving the real parse_args+execute
    // dispatch (in-process, not the CARGO_BIN_EXE binary; wording corrected
    // in round-11 review) turns red if the prefix leg is removed.
    std::fs::write(workspace_dir.join(".env.local"), "TOKEN=local\n").unwrap();
    // An ordinary deliverable whose name merely contains a blacklisted string
    // must keep working: the policy is about path components, not substrings.
    std::fs::write(workspace_dir.join("environment.md"), "# notes\n").unwrap();
    // Round-11 review minor: the directory-scoped suffix family (generically
    // named credential files) takes effect in the CLI mirror from the same
    // source; the read direction pins `.m2/settings.xml`, the write
    // direction pins `.env.local`.
    std::fs::create_dir_all(workspace_dir.join(".m2")).unwrap();
    std::fs::write(workspace_dir.join(".m2").join("settings.xml"), "<server/>").unwrap();
    // Round-14 review M2: the `*.env` suffix leg is likewise wired only in
    // `resolve_session_artifact`'s `.or_else` (the upstream mirror unit pin
    // drives check_sensitive_path and cannot reach this consumer) — same
    // convention as the round-10 prefix leg's `.env.local`: driven through
    // the real dispatch, and red if the suffix leg is removed.
    std::fs::create_dir_all(workspace_dir.join("deploy")).unwrap();
    std::fs::write(
        workspace_dir.join("deploy").join("production.env"),
        "TOKEN=prod\n",
    )
    .unwrap();
    // Round-8: the prefix, suffix, and tail legs of the resolved-target gate.
    std::fs::write(workspace_dir.join(".env.production"), "TOKEN=secret\n").unwrap();
    std::fs::write(workspace_dir.join("production.env"), "TOKEN=secret\n").unwrap();
    std::fs::create_dir_all(workspace_dir.join(".config").join("gh")).unwrap();
    std::fs::write(
        workspace_dir.join(".config").join("gh").join("hosts.yml"),
        "github.com:\n    oauth_token: ghp_x\n",
    )
    .unwrap();
    // Ordinary deliverables whose names merely contain or extend a
    // blacklisted string must keep working: the policy is about path
    // components, not substrings.
    std::fs::write(workspace_dir.join("env.production"), "# notes\n").unwrap();
    std::fs::write(workspace_dir.join("hosts.yml.bak"), "# notes\n").unwrap();

    for relative in [
        ".ssh/id_rsa",
        ".env",
        ".env.local",
        ".m2/settings.xml",
        ".env.production",
        "production.env",
        ".config/gh/hosts.yml",
        "deploy/production.env",
    ] {
        let error = expect_failed(&["pinvou", "artifacts", "read", &id, relative]);
        assert!(
            error
                .to_string()
                .starts_with("artifact_crosses_sensitive_component: "),
            "{relative}: {error}"
        );
    }
    // Writes take the same refusal, and before the markdown-suffix check: the
    // files are untouched. Round-11 review minor: the write direction goes
    // through the same prefix/suffix-family legs (the write refusals for
    // .env.local and .m2/settings.xml happen upstream of
    // resolve_session_artifact; the files are untouched). Round-15 review
    // F2: the assertion used to be a bare expect_failed — after the
    // sensitive gate is deleted, the markdown suffix check still refuses
    // these non-.md targets, so the pin stayed fully green (decorative; the
    // real order is gate first, markdown check second). Asserting the
    // refusal code makes gate deletion turn red; `expect_failed` returns a
    // CliError whose message carries a stable code. Round-17 review
    // (residual close-out): `.env` itself has no suffix, so with the gate
    // deleted the markdown check refuses it with a different stable code —
    // a bare expect_failed pin stays fully green under gate deletion; once
    // the same loop asserts the refusal code, deleting the gate for any of
    // the three write directions turns red.
    // The write direction goes through the same prefix/suffix/tail legs of
    // the gate, in the same loop as the round-8 legs: refusal happens on
    // `resolve_session_artifact`, before any content write, and the
    // assertion carries the same cleartext-logging rationale (round-32
    // review). Round-3 review: the round-32 legs are folded into this loop
    // instead of three hand-inlined copies of it.
    for target in [
        ".env",
        ".env.local",
        ".m2/settings.xml",
        ".env.production",
        "production.env",
        ".config/gh/hosts.yml",
    ] {
        let error = expect_failed(&["pinvou", "artifacts", "write", &id, target, "--stdin"]);
        // Round-16 review (NIT): the same starts_with prefix assertion as the
        // read-direction pin — the code is the stable prefix of the message,
        // a prefix assertion is slightly stronger than contains and keeps
        // both sides consistent. Round-25 review check: the `: ` separator
        // in the assertion pins the full code token, so drift that merely
        // extends the code (e.g. a `_v2` suffix) no longer passes the
        // prefix assertion.
        assert!(
            error
                .to_string()
                .starts_with("artifact_crosses_sensitive_component: "),
            "write to {target} must be refused by the sensitive gate, not the \
             markdown suffix check (round-32 review: the full error Display is \
             not interpolated here — a CliError Display can carry oauth login \
             material, and formatting it into the panic payload trips the \
             cleartext-logging scanner)"
        );
    }
    // The gate runs upstream of any content write, so every probed file is
    // untouched (the round-8 legs above and the round-32 legs alike).
    for (relative, expected) in [
        (PathBuf::from(".env"), "TOKEN=secret\n"),
        (PathBuf::from(".env.local"), "TOKEN=local\n"),
        (PathBuf::from(".env.production"), "TOKEN=secret\n"),
        (PathBuf::from("production.env"), "TOKEN=secret\n"),
        (
            PathBuf::from(".config").join("gh").join("hosts.yml"),
            "github.com:\n    oauth_token: ghp_x\n",
        ),
        (PathBuf::from(".m2").join("settings.xml"), "<server/>"),
    ] {
        assert_eq!(
            std::fs::read_to_string(workspace_dir.join(relative)).unwrap(),
            expected
        );
    }

    let outcome =
        run(&["pinvou", "artifacts", "read", &id, "environment.md"]).expect("benign name reads");
    assert_eq!(outcome.stdout, "# notes\n");
    // Benign siblings for the new legs: anchored components only. If the
    // match ever degrades from component anchoring to substring containment,
    // these probes turn red via the prefix family (`.env.` mid-name), a
    // doubled suffix, and the renamed-directory tail anchor respectively.
    std::fs::write(workspace_dir.join("x.env.md"), "# notes\n").unwrap();
    std::fs::write(workspace_dir.join("production.env.bak"), "# notes\n").unwrap();
    std::fs::create_dir_all(workspace_dir.join("a.config").join("gh")).unwrap();
    std::fs::write(
        workspace_dir.join("a.config").join("gh").join("hosts.yml"),
        "# notes\n",
    )
    .unwrap();
    for benign in [
        "env.production",
        "hosts.yml.bak",
        "x.env.md",
        "production.env.bak",
        "a.config/gh/hosts.yml",
    ] {
        let outcome = run(&["pinvou", "artifacts", "read", &id, benign]).unwrap_or_else(|_| {
            panic!(
                "{benign} must read (the full error Display is not interpolated \
                 into the panic payload — cleartext-logging convention, as in \
                 the write loop above)"
            )
        });
        assert_eq!(outcome.stdout, "# notes\n");
    }
}

/// Scheduled-run sessions ledger OUTSIDE `sessions_root()` — their
/// workspace lives under `~/.pinvou3/scheduled/<task>/workspace`. Reads
/// must resolve through the session profile's ledger root (the GUI read
/// path reads these fine); writes stay sessions-root confined.
#[test]
fn artifacts_read_reaches_scheduled_run_workspace_artifacts() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "artifacts-sched", Isolation::ProductHome);
    let session_id = "sched-artifactfix1";
    let task_workspace = home
        .path()
        .join("scheduled")
        .join("artifact-task")
        .join("workspace");
    std::fs::create_dir_all(task_workspace.join("artifacts")).unwrap();
    let artifact = task_workspace.join("artifacts").join("weekly.md");
    std::fs::write(&artifact, "# Weekly report\n\nrun output\n").unwrap();

    // The profile registry the GUI writes for every scheduled session; the
    // store boots from it and maps the sched session to its workspace.
    // The store's boot reconciliation prunes profiles whose session JSON is
    // gone, so the transcript file must exist for the profile to survive.
    std::fs::create_dir_all(home.sessions_root()).unwrap();
    std::fs::write(home.session_record(session_id), "{}").unwrap();

    let profiles = home.path().join("scheduled-runs");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("session-profiles.json"),
        serde_json::json!({
            "schema_version": 1,
            "sessions": {
                session_id: {
                    "task_id": "artifact-task",
                    "model": "test-model",
                    "workspace": task_workspace.display().to_string(),
                    "mode": "agent",
                    "allow_shell": true,
                    "trust_mode": true,
                    "auto_approve": true,
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let value = run_json(&[
        "pinvou",
        "artifacts",
        "read",
        session_id,
        "artifacts/weekly.md",
    ]);
    assert_eq!(value["content"], "# Weekly report\n\nrun output\n");

    // Writing back stays refused: the deliverable lives outside
    // sessions_root, exactly like the GUI's write confinement.
    expect_failed(&[
        "pinvou",
        "artifacts",
        "write",
        session_id,
        "artifacts/weekly.md",
        "--stdin",
    ]);
}

#[test]
fn json_output_mode_flows_through_every_session_subcommand() {
    // Parse-level assertion only: no PINVOU3_HOME mutation needed here.
    for arguments in [
        vec!["pinvou", "sessions", "list"],
        vec!["pinvou", "sessions", "show", "s-1"],
        vec!["pinvou", "sessions", "timeline", "s-1"],
        vec!["pinvou", "sessions", "subagents", "s-1"],
        vec!["pinvou", "sessions", "folder", "s-1"],
        vec!["pinvou", "artifacts", "list"],
    ] {
        let mut owned = arguments.clone();
        owned.push("--output");
        owned.push("json");
        let parsed = parse_args(owned).unwrap();
        assert_eq!(parsed.output(), OutputMode::Json, "{arguments:?}");
    }
}

#[test]
fn relative_pinvou3_home_is_rejected_before_any_store_access() {
    let _env_guard = env_lock();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Panic-safe restore: the guard captures the previous value before the
    // test overrides it, mirroring HomeGuard's Drop, so a failing assertion
    // cannot leak the relative PINVOU3_HOME into other tests.
    let relative = format!("pinvou-cli-rel-home-{}-{nonce}", std::process::id());
    let _restore = EnvGuard::set(&[("PINVOU3_HOME", Some(relative.as_str()))]);
    // A relative PINVOU3_HOME violates the CLI sandbox contract; the shared
    // resolver (support::sandbox_home) must refuse it instead of resolving
    // store paths against the current working directory. The store may
    // create directories under the (relative) root before the refusal, so
    // clean up afterwards (best-effort: a leftover temp directory is
    // harmless, the restored environment is not).
    let error = expect_failed(&["pinvou", "sessions", "folder", "abc"]);
    assert!(error.to_string().contains("absolute"));
    let _ = std::fs::remove_dir_all(&relative);
}

/// Round-36 review minor: flag-shaped tokens pass the session-id alphabet
/// (`-` is a legal character), so a forgotten id parsed as a session named
/// after the flag — `sessions delete --yes` answered "pass --yes to
/// confirm" for the flag just passed, and `sessions show --last` became an
/// exit-1 store lookup. The id guard names the real mistake as usage.
#[test]
fn flag_shaped_token_in_the_id_slot_is_a_usage_error() {
    for arguments in [
        ["pinvou", "sessions", "delete", "--yes"],
        ["pinvou", "sessions", "show", "--last"],
    ] {
        let message = usage_error(&arguments);
        assert!(
            message.contains("flag-shaped"),
            "the refusal must name the flag-shaped token: {message}"
        );
    }
}

/// Round-36 review minor (GUI rename/pin/archive parity): the metadata
/// lanes accepted aux-session ids the GUI refuses — a pinned/archived/retitled
/// aux id is a ghost entry no list can ever clear, because aux sessions are
/// invisible in every list.
#[test]
fn metadata_lanes_refuse_aux_session_ids_like_the_gui() {
    let _env_guard = env_lock();
    let _home = HomeGuard::new("sessions", "aux-refusal", Isolation::ProductHome);
    let aux_id = format!("aux-{}", create_session_fixture());

    for arguments in [
        vec!["pinvou", "sessions", "pin", &aux_id],
        vec!["pinvou", "sessions", "unpin", &aux_id],
        vec!["pinvou", "sessions", "archive", &aux_id],
        vec!["pinvou", "sessions", "restore", &aux_id],
        vec!["pinvou", "sessions", "rename", &aux_id, "new", "title"],
    ] {
        let error = execute_error(&arguments);
        assert_eq!(error.exit_code(), ExitCode::Failed, "{arguments:?}");
        assert!(
            error.to_string().contains("auxiliary conversations"),
            "the metadata lane must refuse the aux-session id with the \
             auxiliary-conversations guard (round-36 review: neither the \
             CliError Display nor the argv is interpolated into this payload \
             — session-id-bearing argv in a panic payload is a \
             cleartext-logging scanner shape)"
        );
    }
}

/// FCL8-2 interim drift pin: the CLI's timeline event whitelist
/// (`is_timeline_event`'s `EVENTS`, a disclosed hand mirror — the foundation
/// parser is unreachable only by module visibility, tracked as #484's app
/// half) must equal the foundation `timing::parse_timeline_line` set, which
/// is the base events plus the benchmark observation events the CLI build
/// enables. A foundation-side event addition the mirror misses, or a CLI
/// event the foundation dropped, turns this red instead of silently
/// shrinking/ghosting `pinvou sessions timeline` output. Set-scanned from
/// both sources (the same technique backend_contract.rs uses); the app half
/// replaces this with an import once the parser is re-exported.
#[test]
fn timeline_event_whitelist_equals_the_foundation_set() {
    const CLI_SESSIONS_RS: &str = include_str!("../src/sessions.rs");
    const FOUNDATION_TIMING_RS: &str =
        include_str!("../../../../pinvou3-app/src-tauri/src/features/assistant/timing.rs");

    let cli_list =
        quoted_region(CLI_SESSIONS_RS, "const EVENTS:", "];").expect("CLI EVENTS table shape");
    let cli_events: BTreeSet<&str> = string_literals(cli_list);

    // The foundation admits base events plus (under the CLI's enabled
    // benchmark-hooks feature) observation events; both `matches!(event, …)`
    // lists are scanned and unioned.
    let mut foundation_events: BTreeSet<&str> = BTreeSet::new();
    for marker in [
        "let is_base_event = matches!(",
        "let is_observation_event = matches!(",
    ] {
        let region = matches_region(FOUNDATION_TIMING_RS, marker)
            .unwrap_or_else(|| panic!("foundation region missing: {marker}"));
        foundation_events.extend(string_literals(region));
    }

    assert!(
        !cli_events.is_empty() && !foundation_events.is_empty(),
        "both whitelists must be non-empty for the pin to mean anything"
    );
    assert_eq!(
        cli_events, foundation_events,
        "the CLI timeline whitelist drifted from foundation timing::parse_timeline_line"
    );
}

/// A CLI unpin must reconcile the shared retention budget before it returns.
///
/// The CLI process boots its own [`SessionStore`], so the throttle stamp its
/// unpin clears cannot inform a concurrently running desktop store (each
/// independently booted store keeps its own stamp). With the counted history
/// at the cap, the unpin puts the session back into the counted population
/// and the shared on-disk budget is over capacity the moment the pin write
/// lands — so the only correct time to sweep is inside this command.
///
/// The observation is an eviction, and the sequence keeps the CLI's own boot
/// sweep from shadowing it: filler records are created BEFORE the
/// protagonist, so the protagonist (created last, newest `updated_at`)
/// triggers the store's normal create-time reconcile to evict exactly one
/// filler (over the cap by one) and is then pinned while one more filler
/// refills the budget to exactly the cap. The unpin command's boot sweep
/// runs at exactly the cap — nothing to do — and the reconciliation after
/// its pin write must then evict exactly one more counted record.
#[test]
fn unpin_reconciles_the_shared_history_before_the_command_returns() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "unpin-reconcile", Isolation::ProductHome);

    // Fill the chat budget to exactly its cap with unpinned filler records
    // (MAX_SESSIONS_PER_KIND is 500 in store.rs). The 500th create lands at
    // exactly the cap, which evicts nothing.
    let filler = SessionStore::boot().expect("boot the filler store");
    let mut filler_ids = Vec::new();
    for _ in 0..500 {
        let session = filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
        filler_ids.push(session.metadata.id);
    }
    drop(filler);

    // The protagonist: created last, so its `updated_at` is the newest and
    // the create-time reconcile above this comment evicts exactly one
    // oldest filler (the counted history is over the cap by one here).
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    let value = run_json(&["pinvou", "sessions", "pin", &protagonist]);
    assert_eq!(value["action"], "pinned");

    // A second pinned record keeps the pin registry file in place across the
    // unpin: with the protagonist as the sole pin, the unpin deletes
    // `_pinned_sessions.json`, changes the store's filename-set token, and
    // the reconciliation's fresh metadata would not be isolated from that
    // incidental cache invalidation. The extra exemption is refilled below,
    // so the over-cap transition this test observes is unchanged.
    let second_pin = create_session_fixture();
    seed_transcript(&second_pin, "hello", "hi there");
    let value = run_json(&["pinvou", "sessions", "pin", &second_pin]);
    assert_eq!(value["action"], "pinned");

    let alive_before = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        alive_before, 499,
        "fixture setup: 500 filler minus the create-time eviction, protagonist pinned"
    );

    // Refill the budget to exactly the cap while the protagonist stays
    // pinned (exempt from the count).
    let refill = SessionStore::boot().expect("boot the refill store");
    refill
        .create_new("test-model".to_owned(), None, std::env::temp_dir())
        .expect("create the refill record");
    drop(refill);

    // Unpin: the counted history goes one over the cap. The command's boot
    // sweep runs at exactly the cap (nothing to do), so the eviction below
    // can only come from the reconciliation the unpin runs before returning.
    // Without it, nothing would sweep here at all.
    let value = run_json(&["pinvou", "sessions", "unpin", &protagonist]);
    assert_eq!(value["action"], "unpinned");

    assert!(
        home.session_record(&protagonist).exists(),
        "the freshly unpinned protagonist must survive the reconciliation"
    );
    let alive_after = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        alive_after,
        alive_before - 1,
        "the unpin's reconciliation must evict exactly one counted record before returning"
    );
}

/// Archiving a pinned session must PRESERVE the record through the command's
/// own reconciliation: archived records are exempt from both the cap and the
/// eviction (the archive surfaces promise the conversation stays saved and
/// restorable), so leaving the pin set for the hidden set never re-enters
/// the counted population and the shared budget needs no eviction. The
/// pre-exemption-era shape (the archive's reconciliation evicting a counted
/// record) contradicted that promise and is aligned here (PR #1025 review
/// round-34, reviewer's sessions_contract alignment note).
#[test]
fn archive_preserves_the_archived_record_and_needs_no_eviction() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "archive-reconcile", Isolation::ProductHome);

    // Fill the chat budget to exactly its cap with unpinned filler records
    // (MAX_SESSIONS_PER_KIND is 500 in store.rs).
    let filler = SessionStore::boot().expect("boot the filler store");
    let mut filler_ids = Vec::new();
    for _ in 0..500 {
        let session = filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
        filler_ids.push(session.metadata.id);
    }
    drop(filler);

    // The protagonist: created last (newest `updated_at`); its create-time
    // reconcile lands over the cap by one and evicts exactly one oldest
    // filler.
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    let value = run_json(&["pinvou", "sessions", "pin", &protagonist]);
    assert_eq!(value["action"], "pinned");

    let refill = SessionStore::boot().expect("boot the refill store");
    refill
        .create_new("test-model".to_owned(), None, std::env::temp_dir())
        .expect("create the refill record");
    drop(refill);
    let alive_before = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        alive_before, 499,
        "fixture setup: 500 filler minus the create-time eviction"
    );

    // Archive: the pin-clear lands (verified by the half-landed guard), the
    // protagonist joins the hidden (archived) set, and the archive's own
    // reconciliation must NOT evict anything — archived records occupy
    // neither the cap nor the eviction order. The record must survive.
    let value = run_json(&["pinvou", "sessions", "archive", &protagonist]);
    assert_eq!(value["action"], "archived");
    assert!(
        value["retention_evicted"].is_null(),
        "the archive must not report an eviction: archived records are exempt"
    );

    assert!(
        home.session_record(&protagonist).exists(),
        "archiving hides the record; it must not be deleted by the reconciliation"
    );
    let alive = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        alive, alive_before,
        "the archive's reconciliation must not evict any counted record: the \
         archived protagonist is exempt from the cap"
    );
}

/// A FAILED archive must keep the durable pin protection and reconcile
/// NOTHING (round-34 P1-3).
///
/// `set_hidden` persists the hidden protection BEFORE clearing the pin, so a
/// failure confined to the hidden registry leaves the session fully exempt —
/// the pin is intact on disk — and the CLI must neither reconcile retention
/// nor delete anything: the refusal is a clean retryable sidecar error over
/// an intact conversation. The pre-P1-3 shape (pin cleared first, error-path
/// reconciliation then evicting a counted record) is exactly the deletion of
/// a still-visible conversation this contract now refuses. Driven through a
/// corrupted hidden registry that makes the hidden persist fail.
#[test]
fn a_failed_archive_keeps_the_pin_protection_and_reconciles_nothing() {
    let _env_guard = env_lock();
    let home = HomeGuard::new(
        "sessions",
        "archive-failed-reconcile",
        Isolation::ProductHome,
    );

    // Fill the chat budget to exactly its cap with unpinned filler records.
    let filler = SessionStore::boot().expect("boot the filler store");
    let mut filler_ids = Vec::new();
    for _ in 0..500 {
        let session = filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
        filler_ids.push(session.metadata.id);
    }
    drop(filler);

    // The protagonist: created last (newest `updated_at`), pinned while one
    // filler record refills the budget to exactly the cap.
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    let value = run_json(&["pinvou", "sessions", "pin", &protagonist]);
    assert_eq!(value["action"], "pinned");
    let refill = SessionStore::boot().expect("boot the refill store");
    refill
        .create_new("test-model".to_owned(), None, std::env::temp_dir())
        .expect("create the refill record");
    drop(refill);
    let alive_before = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();

    // Corrupt the hidden registry: the hidden persist fails to parse (the
    // bytes are quarantined) and the command reports failure BEFORE any pin
    // side effect.
    let hidden_registry = home.sessions_root().join("_hidden_sessions.json");
    std::fs::write(&hidden_registry, b"{ not json").unwrap();

    let error = expect_failed(&["pinvou", "sessions", "archive", &protagonist]);

    // The pin protection survived (persisted before the pin removal was
    // attempted): the durable registry still holds the protagonist.
    let pins = std::fs::read_to_string(home.sessions_root().join("_pinned_sessions.json"))
        .expect("the pin registry must stay readable");
    assert!(
        pins.contains(&protagonist),
        "a failed archive must keep the durable pin (protection before unpin, P1-3)"
    );
    // The message is the retryable sidecar refusal, not an eviction report.
    let message = error.to_string();
    assert!(
        message.contains("did not persist"),
        "the stock sidecar refusal must surface"
    );
    assert!(
        !message.contains("retention removed the session"),
        "the error must not claim an eviction: nothing was deleted"
    );

    // Nothing was reconciled away: the protagonist and every counted record
    // that existed before the failed archive are still on disk.
    assert!(
        home.session_record(&protagonist).exists(),
        "a failed archive must not delete the protagonist record"
    );
    let alive_after = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        alive_after, alive_before,
        "the error path must not reconcile: no counted record may be evicted by \
         a failed archive"
    );
    let listed = run_json(&["pinvou", "sessions", "list"]);
    let visible: Vec<&serde_json::Value> = listed["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .filter(|row| row["id"] == serde_json::json!(protagonist))
        .collect();
    assert_eq!(
        visible.len(),
        1,
        "the failed archive left the session visible (hidden persist failed)"
    );
}

/// Archiving the OLDEST pinned session at the cap must PRESERVE it: the
/// archive surfaces promise the conversation stays saved and restorable, and
/// archived records are exempt from both the cap and the eviction, so the
/// just-archived oldest record is never the sweep's victim. The outcome is a
/// plain `archived` (no `retention_evicted`), the record stays on disk, and
/// every counted filler is untouched (PR #1025 review round-34 alignment;
/// pre-exemption-era shape removed by the reviewer's sessions_contract note).
#[test]
fn archiving_the_oldest_pinned_session_at_the_cap_preserves_it() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "archive-oldest-evicted", Isolation::ProductHome);

    // The protagonist: created FIRST, so it is the oldest record.
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    // Make the protagonist deterministically the oldest record: the fixture
    // creations below land inside one clock tick, and without this stamp any
    // over-cap eviction would pick its victim from that tie group at random.
    mutate_session_record(&protagonist, |value| {
        value["metadata"]["created_at"] = serde_json::json!("2020-01-01T00:00:00Z");
        value["metadata"]["updated_at"] = serde_json::json!("2020-01-01T00:00:00Z");
    });
    let value = run_json(&["pinvou", "sessions", "pin", &protagonist]);
    assert_eq!(value["action"], "pinned");

    // 500 unpinned filler records bring the counted history to exactly the
    // cap (500); the pinned protagonist is exempt from the count.
    let filler = SessionStore::boot().expect("boot the filler store");
    let mut filler_ids = Vec::new();
    for _ in 0..500 {
        let session = filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
        filler_ids.push(session.metadata.id);
    }
    drop(filler);

    // Archive the oldest pinned session at the cap: its pin clears, it joins
    // the hidden (archived) set, and the archive's own reconciliation must
    // NOT evict it — the archived record occupies neither the cap nor the
    // eviction order.
    let value = run_json(&["pinvou", "sessions", "archive", &protagonist]);
    assert_eq!(value["action"], "archived");
    assert!(
        value["retention_evicted"].is_null(),
        "the archive must not report an eviction: the archived record is exempt"
    );
    assert!(
        home.session_record(&protagonist).exists(),
        "the archived protagonist must survive its own reconciliation: the \
         archive promise keeps it restorable"
    );

    // Every filler record survives untouched.
    let survivors = filler_ids
        .iter()
        .filter(|id| home.session_record(id).exists())
        .count();
    assert_eq!(
        survivors, 500,
        "the fillers must be untouched: nothing takes any reduction"
    );
}

/// A FAILED archive of the OLDEST pinned session at the cap must PRESERVE
/// the record and stay retryable: the hidden persist fails before the pin
/// clear (protection first, round-34 P1-3), so no exemption is lost, no
/// reconciliation runs, and the honest error is the stock retryable sidecar
/// refusal — never an eviction report over a record that is in fact intact.
#[test]
fn a_failed_archive_of_the_oldest_session_preserves_it() {
    let _env_guard = env_lock();
    let home = HomeGuard::new("sessions", "archive-failed-oldest", Isolation::ProductHome);

    // The protagonist: created FIRST and stamped deterministically oldest
    // (the fixture creations below land inside one clock tick).
    let protagonist = create_session_fixture();
    seed_transcript(&protagonist, "hello", "hi there");
    mutate_session_record(&protagonist, |value| {
        value["metadata"]["created_at"] = serde_json::json!("2020-01-01T00:00:00Z");
        value["metadata"]["updated_at"] = serde_json::json!("2020-01-01T00:00:00Z");
    });
    let value = run_json(&["pinvou", "sessions", "pin", &protagonist]);
    assert_eq!(value["action"], "pinned");

    // 500 unpinned filler records bring the counted history to exactly the
    // cap; the pinned protagonist is exempt.
    let filler = SessionStore::boot().expect("boot the filler store");
    let mut filler_ids = Vec::new();
    for _ in 0..500 {
        let session = filler
            .create_new("test-model".to_owned(), None, std::env::temp_dir())
            .expect("create filler record");
        filler_ids.push(session.metadata.id);
    }
    drop(filler);

    // Corrupt the hidden registry: the hidden persist fails to parse (the
    // bytes are quarantined) and the command reports failure. Round-34 P1-3:
    // the failure lands BEFORE any pin side effect, so the record is never
    // evicted — the refusal must be the retryable sidecar error over an
    // intact conversation, not an eviction report.
    let hidden_registry = home.sessions_root().join("_hidden_sessions.json");
    std::fs::write(&hidden_registry, b"{ not json").unwrap();

    let error = expect_failed(&["pinvou", "sessions", "archive", &protagonist]);

    // The protagonist survived: no exemption was lost (the durable pin is
    // intact) and no reconciliation ran, so the oldest record stays on disk.
    assert!(
        home.session_record(&protagonist).exists(),
        "a failed archive must preserve the oldest record (protection before \
         unpin, no reconciliation on the error path)"
    );
    // The pin protection survived the failed archive.
    let pins = std::fs::read_to_string(home.sessions_root().join("_pinned_sessions.json"))
        .expect("the pin registry must stay readable");
    assert!(
        pins.contains(&protagonist),
        "a failed archive must keep the durable pin (P1-3)"
    );
    // The assertion messages stay path-free: the raw error text embeds the
    // sandbox home location, and echoing it here would write that path into
    // the test log (CodeQL flags exactly that). The boolean results carry the
    // diagnosis; the probes below identify which leg failed without ever
    // copying the message itself.
    let message = error.to_string();
    let reports_eviction = message.contains("retention removed the session");
    let retryable = message.contains("retry");
    let keeps_root_cause = message.contains("did not persist");
    assert!(
        !reports_eviction,
        "the error must not report an eviction: nothing was deleted \
         (leg: reports_eviction)"
    );
    assert!(
        retryable,
        "the record is intact, so the error must stay retryable (leg: retryable)"
    );
    assert!(
        keeps_root_cause,
        "the original hidden-registry root cause must stay in the message (leg: keeps_root_cause)"
    );
}

/// The text between `marker` and the first `);` after it (a
/// `matches!(…)`-style region).
fn matches_region<'a>(source: &'a str, marker: &str) -> Option<&'a str> {
    let start = source.find(marker)? + marker.len();
    let end = start + source[start..].find(");")?;
    Some(&source[start..end])
}

/// The text between two exact literals (a const-array region).
fn quoted_region<'a>(source: &'a str, start_marker: &str, end_marker: &str) -> Option<&'a str> {
    let start = source.find(start_marker)? + start_marker.len();
    let end = start + source[start..].find(end_marker)?;
    Some(&source[start..end])
}

/// Every `"…"` string literal in the region (whitelist tables contain only
/// plain string literals, so a lazy scan is exact here).
fn string_literals(region: &str) -> BTreeSet<&str> {
    region
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|part| !part.is_empty())
        .collect()
}
