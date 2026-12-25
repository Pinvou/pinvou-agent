# Pinvou CLI (`pinvou`)

The `pinvou` binary is the headless counterpart of the Pinvou Agent desktop app
(`pinvou3-app`). It exposes the product's business capabilities as scriptable
subcommands so the same data under `~/.pinvou3/` (relocatable via
`PINVOU3_HOME`, which must be an absolute path) can be driven from a terminal,
CI, or another program. It does not replace the GUI: anything that is
inherently visual (windows, QR-code *rendering* — the wecom connector still
writes a `qr.png` the CLI points at, voice capture, the embedded browser,
artifact previews) stays in the desktop app and is deliberately absent here —
as is computer use entirely (its consent and confirmation flow needs a
window; the headless host refuses to construct the tool outright, so an
agent turn run from here can never drive the machine's GUI).

Build:

```bash
cargo build --manifest-path pinvou-cli/Cargo.toml --bin pinvou
```

## Conventions

- `--output human|json` (global flag): `human` prints short labeled lines;
  `json` prints a single-line JSON object. It carries the same facts, but a few
  commands deliberately differ in shape: `benchmark report` prints the whole
  markdown report in `human` and `{run_id, report_path}` in `json`, `benchmark
  list` adds machine-only fields, and `settings get` without a key is always the
  JSON prefs document. The flag
  is claimed only at the two ends of the line, where a global flag can
  legally sit: a leading run at the very front of argv (before the family
  token — `pinvou --output json sessions list`) and the trailing pair at the
  very end of the line (where every existing `... --output json` invocation
  puts it). Everything between them stays ordinary family input: a
  subcommand that takes its own `--output PATH` (the lanes that share the
  collision: `sessions export`, `plugins export`, `plugins recycle export`,
  `code providers export`, `files ingest`, and the legacy `benchmark
  submission gaia --output` alias) accepts any other value as
  that flag's argument — so `code providers export --agent claude
  --output json`, where the value names a destination file, would instead
  print the provider JSON WITH PLAINTEXT KEYS to stdout (without `--agent`
  the command still exits 2 on the missing required flag, so the hazard
  needs the complete command) — and a parser with no
  `--output` refuses the pair as an unknown flag instead of silently
  collapsing the tokens around it. Provider `add`/`update`/`switch` rewrite the agent's config through the same writers the GUI uses — the TOML files `~/.codex/config.toml` and `~/.kimi-code/config.toml` (a TOML rewrite drops user comments in that file — the value-preserving rewrite has no comment model) and the JSON file `~/.claude/settings.json` (JSON has no comments to lose) — and hand-edited comments in the TOML files will not survive a provider switch. A file literally named `json` or `human`
  at the end of the line must still be spelled `./json`.
- `pinvou --version` (or `pinvou version`) prints the CLI version. `pinvou
  --help` / `-h` prints the top-level usage on **stdout** and exits `0` (under
  `--output json` it is wrapped as `{"usage": ...}`); it accepts no further
  arguments, so `pinvou --help benchmark` is a usage error. There is no
  per-family `--help`: an invalid invocation prints the usage line for that
  family on stderr and exits 2, which is the same text in the diagnostic role.
- A panic that escapes every layer above exits `101` with one clean
  `pinvou: internal error (panic ...) ...` line on stderr — that is always a
  bug to report, never a diagnosable command failure. The windowless product
  host contains its own bootstrap/event-loop panics into ordinary exit-1
  failures (every host lane: `monitor`, `knowledge`, `voice`, `agent run`,
  benchmarks, the organize lanes), and `RUST_BACKTRACE=1` captures the trace
  for the report.
- Exit codes: `0` success, `1` host/runtime failure, `2` usage error. Exit
  2 covers malformed invocations — unknown flags, missing values,
  mutually-exclusive flag combinations — AND a set of content findings the
  shared helpers classify the same way, while the rest of content-dependent
  failures are exit 1. It is NOT a uniform "argv-decidable only" rule; the
  current code draws the line per family, and scripts that need to branch
  should check per command rather than assume one rule:
  - exit 1 (host/content class) in the shared helpers (`support.rs`):
    unreadable/missing/over-cap/non-UTF-8 files (`read_text_file_capped`),
    unset or empty secret env vars, empty or over-cap `--api-key-stdin`
    reads, and other resource-content failures surfaced by family helpers
    (spawn failures, failed writes, store opens).
  - exit 2 (usage class) in the shared helpers: missing
    `--yes` (`require_yes`), invalid session-id charset, non-UTF-8 argv
    (rejected wholesale before dispatch, naming the 0-based argv slot — the program slot `argv[0]` is exempt and lossy-converted so a byte path there cannot lock the user out), and a few remaining
    content findings that ARE classified as usage in the current code: empty
    `--content` in `memory`, empty prompt/body in `scheduled`, and
    `voice postprocess --mode edit` with an empty draft
    file (dictation/task silently drop an empty draft), where every other
    input-content error in those same files is exit 1. (`personas` is the
    deliberate exit-1 exception: an empty persona body read from
    `--file`/`--stdin` is content-classified — whether the body is empty
    depends on the resource the command was pointed at, not the argv —
    so scripts must not branch on exit 2 for it.) Plus
    state-dependent model-store
    findings in the `models` family: removing the last remaining model
    (`models.rs` `remove`), `probe-local` against an active model whose
    STORED base URL is non-loopback, and `add`/`edit` invoked with empty
    `--name`/`--model`/`--base-url` or blank metadata values. Treat "exit 2
  consistently" as a per-family fact to re-verify, not a contract; the
  snake_case code prefixes below are the durable identifiers. A closed
  pipe (`pinvou ... | head`) suppresses the write panic but keeps the run's
  own verdict, so the above survives piping. The one deliberate exception
  is `agent run`, which exits `0` whenever it produced a report — a
  `timeout` or `error` status lives in the report fields (see
  `docs/agent-task-cli.md`). Errors print a human-readable stderr message;
  many messages carry a stable snake_case code prefix (e.g.
  `product_backend_not_enabled`, `scheduled_task_not_found`), but the
  prefix is a convention rather than a structurally enforced contract —
  match on the documented per-command exit code, not message text.
- JSON output field naming: `snake_case` everywhere, with ONE documented
  exception class — commands that intentionally publish the GUI's wire DTOs
  (`scheduled` task/run objects, `code` provider/workspace objects,
  and the whole `knowledge` family — collections, index/import jobs, scan
  state, remote connections) reuse the webview's camelCase keys
  (`scheduleLabel`, `nextRunAt`, `jobId`, `collectionId`,
  `parseStatus`, …) so a script interpolating GUI state and CLI output sees
  one shape. The `code` family's SESSION objects are the border case and
  are snake_case (`created_at`, `agent_id`, `workspace_kind`, … — the
  underlying store DTO carries no serde renames), so a script must not
  assume camelCase across that family. Everything CLI-native is snake_case
  (`rebound_session_ids`, `type_counts`, `feedback_id`, …); no other family
  publishes camelCase keys.
- All commands operate on `$PINVOU3_HOME` (or `~/.pinvou3`), the same root the
  desktop app uses. Do not run CLI mutations against a data directory while the
  desktop app is mid-write on the same files.
- Secrets are never accepted as plaintext argv (shell history/process lists):
  credential flags are `--api-key-env VAR` or `--api-key-stdin` (`code login
  claude` also accepts the code via `--code-env VAR` / `--code-stdin`, and
  keeps a literal `--code C` for callers that already hold it in argv). The
  same name-only class covers `--token-env VAR` (benchmark `fetch gaia`) and
  `--secret KEY=ENV_VAR_NAME` (plugins tools install — the value must look
  like an env-var NAME, letters/digits/underscore not starting with a digit,
  so a pasted literal is refused at parse instead of riding argv until a
  missing-variable failure later). One
  connector flow also re-passes a short-lived value as argv: the feishu
  connect poll re-invokes the vendor CLI with the device code it was given
  (`--device-code`), mirroring the GUI's flow — single-use and short-lived,
  but visible in a process list while the poll runs. Two
  commands expose stored secrets, both explicitly: `models show <id>
  --reveal-key` (mirrors the GUI reveal action) prints the key, and `code
  providers export` writes/prints the provider JSON with plaintext API keys
  (warns on stderr; a file destination is created 0600 on unix through an
  exclusive create). Like every other export in the CLI, an existing
  destination is refused (exit 1), never truncated or overwritten; the
  refusal is not gated behind `--yes` — there is nothing to consent to,
  because the file is left byte-for-byte untouched. `--code-stdin` reads the
  authorization code only after the CLI has announced the login link on
  stderr (two-phase, matching the GUI's `submit_agent_login_code`), and it
  keeps the vendor child's stdin open for the whole login. On a terminal the
  lane prints a reminder that the code must be terminated with Ctrl-D (the
  read consumes stdin to end-of-input, not to the first newline); piped
  callers are unaffected — their write end closes.
- Destructive actions require an explicit `--yes` (family `delete`/`remove`
  commands, `purge`, `memory organize`, `deps install`, `connectors logout`,
  `code logout`, `code workspace checkout`, checkpoint `rewind`/`undo`,
  `voice asr-install`, plugins
  tools/skills `uninstall`, credential deletions in the `models` family
  (`models edit --clear-api-key`, `settings search set --clear`), the
  irreversible `projects move <session>` ungroup, and `projects rebind`;
  the usage error names the flag). `code providers update --delete-key` (deleting a stored provider
  key) requires `--yes` like the other destructive actions in that set. Concurrent CLI mutations
  are serialized through two cross-process locks: a per-session lock (checkpoint
  `rewind`/`undo`/`diff`, `workspace checkout`) and a per-execution-root lock
  (`rewind`/`undo`, `diff`, `checkout`) so two different sessions bound to the same
  project directory cannot interleave working-tree restores. Before the workspace restore, `code checkpoints rewind` also runs the same backup-admission precheck as the desktop orchestrator (per-record 8 MiB cap + projected 32 MiB map budget, reserving the full 64-char checkpoint-id bound — stricter-than-authoritative by design): a refusal exits 1 with `backup precheck failed, aborting before any change` before ANY disk state moves, so both surfaces share one rejection semantics. `checkpoints undo` does NOT run that backup-admission precheck — on both surfaces it takes the operation-level rewind admission flock and then the undoability precheck only, using the caller-holds-lock sidecar readers while admission is held (so a corrupt or oversized sidecar is surfaced and quarantined under the held lock instead of self-conflicting in `TryLockAndRecheck`).
  On both desktop and CLI, checkpoint `rewind` and `undo` acquire that
  cross-process operation-level rewind admission flock (`lock_rewind_admission`
  on `_rewound_turns.json.lock`) before the per-root lock, turn reservation,
  stale-snapshot reconciliation, and precheck, holding it across workspace
  restore and transcript truncate/restore; on both surfaces the order is
  admission → root lock, so an admission waiter never holds a per-root lock
  that would block rewind/undo of other sessions on that root. The
  per-session lock sits on different sides of the flock per surface: the
  desktop has no cross-process session lock (its guards are process-local),
  while the CLI takes the per-session mutation lock FIRST and only then parks
  on the admission flock — a CLI waiter therefore holds the session lock for
  up to the 180 s admission budget, so concurrent same-session CLI commands
  fail fast with `{action}_busy` (exit 1) instead of queueing behind the wait;
  this is deadlock-free because the waiter holds no per-root lock.
  `lock_rewind_admission` polls `try_lock` every 25 ms up
  to `REWIND_ADMISSION_LOCK_WAIT` (180 s) and fails closed with an explicit
  timeout error before any irreversible change. Two-tier lock budgets cover the
  two hold durations: the long 180 s admission lock for operation-level
  rewind/undo/delete (workspace-restore holds), and the short 10 s
  `REWIND_BACKUP_LOCK_WAIT` for sidecar whole-map RMW (`lock_rewound_turns_file`);
  purge/retention degrade non-blockingly via `try_lock`. Destructive
  `SessionStore::delete` also acquires that 180 s admission flock first
  (`delete_with_admission`, aborting before removing any file on failure; the
  pure `sched-*` refusal precedes the flock). Async delete paths offload the
  whole store delete to `tokio::task::spawn_blocking` so the 25 ms
  flock-polling sleep loop never parks a Tokio worker: the agent-task delete
  gate holds its per-session turn guard across the spawned delete task (headless
  lanes use the bounded admission wait instead), bind-failure rollback runs its
  `store.delete` inside `spawn_blocking`, and `SessionStore::create_new` (whose
  save-failure rollback calls `delete`) is offloaded by its async caller
  (`PoolCreator::create`). Checkpoint index
  read-modify-write is separately serialized per ledger by `index.json.lock`
  (`lock_checkpoint_index`, 10 s `CHECKPOINT_INDEX_LOCK_WAIT` at 25 ms poll)
  across load → mutate → save ONLY, with no git calls inside that lock and
  external ref/gc cleanup deferred outside both it and the rewind admission
  guard — including the slow eviction ref deletion/sweep/gc triggered by a
  restore's automatic PreRestore (`restore_checkpoint_preserving_deferred`
  returns a `CheckpointRefCleanup` finished after admission drop). Pure
  unlocked index reads (`load_index`) never quarantine-rename `index.json`; the
  index is moved aside only under `_index_lock` on a fresh RMW read
  (locked-only quarantine, failing closed without rebuilding if the quarantine
  rename fails), and the rewind sidecar is quarantined only under its
  cross-process lock (unlocked readers try-lock and re-read before any rename,
  leaving the file untouched on contention; admission holders use the
  caller-holds-lock path; an unquarantinable corrupt/oversized sidecar is
  surfaced as an error rather than silently dropped). Deferred ref cleanup
  (`CheckpointRefCleanup`) logs failed ref deletions instead of silently
  discarding them, hands still-pending ref deletions (no `gc`) to a detached
  thread from `Drop` if dropped before `finish()`, and runs the bounded
  fail-safe orphan sweep (`sweep_orphan_checkpoint_refs`, outside
  `_index_lock`, triggered after create-eviction and after
  scheduled-invalidation cleanups finish): it reads the committed index once
  through the capped/hardened private reader (32 MiB and row-cap enforced),
  builds the live set from that same parse, and aborts without deleting
  anything whenever the live set cannot be positively established
  (missing/corrupt/unreadable/over-cap index); only with a proven live set
  does it reclaim leaked `refs/checkpoints/c<seq>-<nanos>` refs older than 300 s
  absent from it — never touching `refs/checkpoints/head`, nested or
  non-standard names, or younger refs, and deleting via compare-and-swap on
  the listed object sha.
  Scheduled CLI
  mutations (`create`/`update`/`delete`/`run`/…) are serialized among themselves
  by a third lock (`locks/scheduled-store.lock`) — `scheduled run` holds it for
  the whole headless host run, so other mutating scheduled commands fail fast
  with `scheduled_store_busy` (exit 1) instead of sitting silent behind a
  minutes-long hold; retry after the run finishes. A GUI turn or GUI
  rewind takes none of these locks (the app's guards are process-local) — do not
  rewind while its GUI Code session may be mid-turn. Similarly, `agent run
  --session` does not lock the session against concurrent GUI use. Remaining
  shared stores (plugins `installed.json` and the memory JSONL files —
  round-41 review: `settings.json` and the rewind-backup map
  `_rewound_turns.json` have moved to the locked list below) have no
  cross-process lock in either surface: two racing writers each commit a
  whole-file snapshot, so the loser's change silently vanishes with exit 0.
  Avoid CLI mutations to these while the desktop app is running (and avoid
  two concurrent CLI writers). `settings.json` is locked (round-40 review
  M7, round-41 residual): every `models`/`settings` write goes through the
  app's load→mutate→atomic-rename `update_transaction` under an in-process
  mutex AND a cross-process `settings.json.lock` flock spanning
  load→mutate→save→reload, so the whole-document lost-update window is
  closed for transactions, and the load-time normalization persist takes the
  same lock on a bounded 2-second wait, re-validates under it (the persist
  writes only when the disk still holds the bytes this load started from —
  a transaction that committed entirely inside the read→lock window is
  detected and the persist SKIPS instead of reverting it), and SKIPS itself
  on contention (a stale whole-document writeback could revert a concurrent
  transaction; the next load re-runs it) — so no settings write path is left outside the
  flock. That blocking transaction flock has no timeout, though, and it is
  held across keychain work — a live-but-stopped holder
  (a CLI parked on a keychain authorization prompt holds it across
  credential work) stalls the other surface's settings writes until it dies
  or answers; the transaction now also REFUSES — instead of writing — when
  the load-time plaintext→keychain migration failed, so a broken credential
  store can no longer silently strip a legacy plaintext API key from the
  file (round-41 review M1; the GUI's own save path had this gate all
  along). `_rewound_turns.json` — the sole retention of truncated Code-turn
  conversations — is serialized cross-process by the same flock inode
  (`_rewound_turns.json.lock`, round-41 review M2; the CLI's
  `code checkpoints rewind/undo` is a second writer process), but its waits are
  now BOUNDED rather than blocking-without-timeout: both use 25 ms `try_lock`
  polling and fail closed with an explicit timeout error on expiry. Short
  sidecar whole-map RMW and the self-locking `truncate_to_user_turn` /
  `restore_rewound_turns` variants use `lock_rewound_turns_file` with
  `REWIND_BACKUP_LOCK_WAIT` (10 s); purge and retention paths instead degrade
  non-blockingly via `try_lock_rewound_turns_file` (skipping rather than
  queuing). Operation-level rewind/undo orchestration on both surfaces, and
  `SessionStore::delete`, use `lock_rewind_admission` with
  `REWIND_ADMISSION_LOCK_WAIT` (180 s) so workspace-restore holds fit inside
  the budget. The connector install lock remains a blocking-without-timeout
  case, with its own legitimate ~50-minute hold. `acp-providers.json` is locked
  instead: every registry mutator on both surfaces takes a `.json.lock`
  sibling (an OS file lock, released when the holder dies) around its
  reload→mutate→persist section, so the CLI's writes are pulled into the
  app's next provider operation instead of being rolled back minutes later
  by a stale in-memory table. The residuals there are named for what they
  are: a live-but-stopped lock holder keeps the other surface's mutators
  waiting up to 10 seconds (`SECTION_LOCK_TIMEOUT`), after which the waiter
  PROCEEDS WITHOUT exclusion and says so on stderr — a concurrent write on
  the other surface can then be lost (crashes and kills canNOT hold it — the
  OS releases the lock); the defaults store `acp-agent-defaults.json`
  runs the same discipline (and residual) for its in-process mutators
  (user config changes and the boot migration — no second process
  writes it); plus the
  same-instant rename race the other stores have, and a config-write vs
  store-current split between a mutator's `apply` and its `persist` when
  two surfaces switch concurrently (each store call is locked; the two
  together are not one transaction) — the next store mutator re-syncs the
  pair. `sessions rename` is the one to
  treat with real care: it rewrites the whole transcript JSON from a snapshot
  read moments earlier, so renaming a session the GUI is ACTIVELY streaming
  can drop the engine's newest messages — metadata mutations belong to idle
  sessions.
- Engine/model-backed operations (`memory organize`, `scheduled run`,
  `monitor status|snapshot`, `voice postprocess`, `knowledge remote *`) need a
  configured active model where they sample one — the same prerequisites as
  `pinvou agent run`. `memory organize`, `scheduled run` and `voice postprocess`
  boot the full windowless product host, which needs a display (or
  `xvfb-run`); `monitor status|snapshot` and the `knowledge remote *` reads run
  on a bare async host instead — no Tauri context, no session-store boot (so
  no retention sweep can fire from a status command) and no display, which
  makes them usable on headless Linux.
- Input caps beyond the 4 MiB ones called out in the family rows:
  `feedback submit --body-file` and `memory add --file` read at most 64 KiB
  (and `memory add --file` applies the credential-path refusal before
  reading — round-43 review: its content is rendered into the organize
  prompt verbatim),
  `voice postprocess --draft-file` reads at most 64 KiB, and
  `sessions timeline` / `code sessions timeline` refuse timing sidecars over
  32 MiB (over-cap is exit 1, like every `read_text_file_capped` failure;
  vendor output drains are bounded at 8 MiB per stream but keep reading past
  the cap so a chatty child cannot wedge on a full pipe). Vendor config
  READINESS reads (codex `config.toml`, kimi config + credentials,
  `mcp.json`) cap at 16 MiB — over-cap degrades like a parse failure
  (the `mcp.json` lane refuses) rather than loading the file. Scheduled
  history registries cap at 128 MiB on both surfaces (the CLI refuses
  writes against an unreadable registry; the GUI's read degrades to its
  default). `monitor status|snapshot` and `knowledge remote
  connections` answer offline without a model — where "without a model"
  means "nothing answers the default endpoint either": with no model
  configured the monitor still probes `http://127.0.0.1:8000/v1`, so an
  unrelated service listening there reads as the backend (GUI parity, not
  a zero state); `monitor` reports a clean zero state instead of an error.

## Command families

| Family | Commands | Notes |
|---|---|---|
| `pinvou agent run` | `--prompt-file [--workspace] [--timeout-secs] [--session ID] [--mode plan\|agent] [--model ID] [--attach PATH]...` | One product-equivalent agentic turn: unlimited tool-call rounds and a persisted session (GUI parity; `PINVOU3_AGENT_TASK_KEEP_SESSION=0` restores one-shot cleanup — with one deliberate exception: a session renamed away from the fresh-run placeholder title counts as adopted and survives even on the opt-out (it may hold user-facing output); delete it explicitly if you need guaranteed cleanup). See [agent-task-cli.md](agent-task-cli.md); the session/mode/model/attach flags extend it without changing its defaults or exit contract. One default DID move with this PR (round-41 review M7, disclosed): a headless run is now knowledge-capable — when the shared home has indexed knowledge or reachable remote connections, the run's tool surface includes `kb_search`/`kb_open_source` under the same `kb_tools_usable` gate the GUI uses (before this PR the headless gate was unsatisfiable and kb tools were denied on every headless run), and every run opens the knowledge database on the way up — and `--attach` applies the same credential-path refusal as `files ingest`/`feedback --attach` (`check_sensitive_path`, canonicalized), because the GUI's picker refuses credential paths before a chat send and this lane must not be the way around it — but `--prompt-file` itself was narrowed — it must now be a REGULAR file (symlinks are followed; FIFOs, character devices and `<(...)` process substitution are refused, because their read blocks before any cap or deadline can act — `/dev/stdin` counts as one of those shapes unless stdin itself is redirected from a regular file) of at most 4 MiB, and — round-46 review — it is subject to the same credential-path refusal as `--attach` (it is model context too; the canonical path is what is gated and read), both exit 1. |
| `pinvou benchmark` | `list`, `run smoke`, `run/fetch/verify/score/submission gaia`, `status`, `resume`, `report` | Evaluation harness; see [gaia-benchmark.md](gaia-benchmark.md). Disclosed language exception: this lane's human rows and the `report` markdown artifact carry the legacy zh-CN copy (pinned by the CLI's own contract tests) — the English-only convention below applies to the rest of the CLI. |
| `pinvou sessions` | `list [--archived] [--limit N]`, `show [--last N] [--full]`, `rename`, `pin`, `unpin`, `archive`, `restore`, `delete --yes`, `export [--format markdown\|json] [--output PATH]`, `timeline`, `subagents`, `folder` | Same `SessionStore` the GUI uses, including scheduled-run cascades. Any store-opening command (even reads like `list`) runs the shared retention sweep, which counts headless `agent run` sessions (`agentic_` ids) against their own 500-session budget, separate from the 500-session chat budget the GUI's chat sessions occupy — so a CLI store open can evict the oldest non-pinned GUI chat sessions (pins are exempt, on the durable pin file, including pins made in the GUI while the CLI process is live), and likewise evicts the oldest non-pinned headless runs when that bucket is over cap. Avoid `rename`/`pin`/`archive`/`restore`/`delete` while the desktop app is running, streaming or not — but scope the worry to what the store actually caches: the list cache pairs its generation counter with the sessions directory's entry-NAME set (not the directory's mtime, which the store deliberately rejected — two mutations landing inside one timestamp tick leave an mtime identical), so create/delete by the CLI DOES invalidate it — a CLI-deleted session does not resurface in a later GUI listing. What stays stale until the app restarts are the per-process maps: an in-place title rewrite does not move the directory mtime, so a CLI `rename` can resurface the old title on the GUI side until the app's next own store write or restart (the pin/hidden maps genuinely last until restart), and pin/hidden state (boot-time maps) resurfaces an un-pinned pin state the same way. The momentary loss is the ordinary read-modify-write race (last writer wins for a write that lands between the GUI's load and save), not a delayed write-back: `set_pinned` and `set_title` are id-level durable RMWs that preserve a CLI write that landed earlier. `delete` performs the GUI's full cascade: after the transcript directory it also drops the session's record from the `session-agents.json` index (without that second half the app's boot-time sidecar backfill re-created `sessions/<deleted-id>/code-session.json`, resurrecting a ghost directory for a session that no longer exists); the index file is only touched when it already exists, and a delete that committed but could not clear the record fails loudly rather than silently. The cascade also prunes the session's `projects.json` assignment (the GUI's `session_deleted_hook`), best-effort: a persist failure there is noted on stderr and never fails the delete, and the desktop boot's retain-sessions reconciles anything left (round-44 review: this prune was GUI-only, so a CLI-only delete left the dead id in `projects list` forever). `rename`'s parser refuses a title containing a mid-title `--output json`/`--output human` pair followed by more title words (exit 2, nothing stored — a pair at the very END of the line is how JSON output is requested, so a pair still visible inside the title cannot be that), and refuses a title that looks like a flag; such titles must be set from the desktop app. ACP/code sessions are listed too — the CLI has no live pool to filter them like the GUI does. Residual `eval_`-prefixed sessions are invisible to `list` (this build filters them like the benchmark lanes) while retention still counts them, so they can hold retention slots without appearing here. A delete that finds the index UNREADABLE now REFUSES the record cleanup (exit 1, the corruption announced) instead of the app's boot-owner bless-and-replace (round-40 review): a second-process delete has no authority over an index it cannot read, and persisting an empty table over it would drop every other record; the transcript is already gone either way, and the record is cleaned once the index is repaired.  One row-set caveat (round-41 review, disclosed): this CLI builds the app library with `benchmark-hooks`, so crash-leftover `eval_` records a GUI build would list are filtered from `sessions list` here (the store's own benchmark-prefix semantics); `show`/`delete` still address them by id. Round-50 review: `delete` probes existence the way the GUI does (registry-only, no record parse), so a session whose JSON record is corrupt — the state deletion is most needed for — is deletable like the desktop app; `show`/`timeline` keep the honest parse failure, and an unknown id still exits 1. |
| `pinvou models` / `pinvou settings` | `models list/add/edit/remove/use/show [--reveal-key]/test/probe-local [--url U [--model ID]] [--api-key-env V]/discover --base-url U [--api-key-env V] [--preset P] [--wire W] [--json]`; `settings get/set`, `settings search list/set [--clear [--yes]]/test` | `settings` is an alias routed to the same module. `models list`/`show` JSON uses the GUI DTO's field names (`context_window_tokens`, `max_output_tokens`, plus the CLI-writable `alias`/`provider_kind`/`vendor`/`endpoint_mode`/`vision_model_id`), so a script reads back what it wrote without a key map. Settings writes go through the GUI's own prefs transactions (migrations and locale policies included) and serialize cross-process on a `settings.json.lock` flock shared with the desktop app (round-40 review M7); the read-side normalization persist takes the same lock on a bounded wait and skips itself rather than writing stale (round-41 wave). The transaction REFUSES (`credential store unavailable; please reconfigure API Key`, exit 1, file untouched) when the load-time plaintext→keychain migration failed, so a broken keychain can no longer silently strip a legacy plaintext API key on any settings write (round-41 review M1); fix the credential store or select the file backend (`CODEWHALE_SECRET_BACKEND=file`) and retry. `settings get` without a key always prints the full settings JSON regardless of `--output human`. Even the read commands of this family (`models list`/`show`/`test`, `settings get`, `search list`/`test`) load settings through the persisting `UserPrefs::load`, so a read can rewrite `settings.json` as a side effect — including the plaintext-key migration that moves an old API key out of the file and into the OS keyring. `models remove` follows the app's ordering contract: the model is removed from settings first, then its keyring secret is deleted best-effort (the delete runs inside the same cross-process prefs flock, per the GUI's post-commit ordering — round-49 review) — a failed keyring delete only warns on stderr and the command still succeeds, so a broken keyring can leave an orphaned credential entry. `models edit <id>` mutates a stored model IN PLACE and never touches the id, which is the reason it exists: the previous `remove` + `add` round-trip minted a new id and orphaned every per-session model binding and scheduled-task model pin that named the old one. Its credential lanes mirror the GUI — no flag keeps the existing secret, `--api-key-env`/`--api-key-stdin` replace it inside the save transaction, `--clear-api-key` marks the record missing in the transaction and defers the keyring delete until after the commit — the delete runs only after a successful save, so the clear lane never leaves a configured model without a secret; clearing a model with no stored credential reference reports `credential: unchanged` (nothing was cleared — the same doctrine as `settings search set --clear`, round-42 review) instead of a success-shaped `cleared`; the orphan risk belongs to the REPLACE lane, where a failed save's best-effort rollback can itself fail and orphan the previous keyring entry — and because it deletes a stored credential it is gated behind `--yes` like the other destructive actions. `add` and `edit` share the same five GUI-form metadata flags (`--alias`, `--provider-kind`, `--vendor`, `--endpoint-mode`, `--vision-model-id`); `--provider-kind` is an allow-list (`official_api`/`custom`/`coding_plan`) and a blank metadata value is a usage error, because the prefs normalizer would discard either. `add`/`edit` also accept the payload knobs the JSON body carries (`--preset`, `--context-window`, `--max-output`, `--reasoning-effort`) plus `--set-active`, which re-points the durable active model — a state change, not a metadata edit, and undiscoverable from the metadata list alone. `probe-local` is deliberately stricter than the GUI's local-server probe: loopback addresses only (the GUI also accepts LAN/private hosts), a credential-read failure fails the probe, and redirects are not followed; `--model ID` is its spelling of the GUI's `model_id` — it names which SAVED model's stored credential the probe should present (mutually exclusive with `--api-key-env`, and only meaningful with `--url`). The two probe commands report a malformed STORED `base_url` over two different channels by design: `models test` renders it as a result payload on stdout (`{"ok":false,"code":"invalid_url",...}`, exit 1, `render_probe_outcome`'s shape) because every `models test` outcome is a probe result, while `models probe-local` reports it as a stderr `CliError` (exit 1, "invalid_url: …") because the URL guard classifies it as a host failure before any probe request can run; both agree on the `invalid_url` code and exit 1 even though the channel differs. When every signature probe is answered 401/403 the result is `kind: unknown_authenticated` with exit 1 — deliberately not one of the GUI's kind strings, because each of those asserts something about the server's identity and this case asserts that nothing was learned (the sequential mirror used to report `generic` here, the silently wrong answer). A probe round that could not COMPLETE (a probe thread panicked) answers `kind: probe_failed` with exit 1 on the same doctrine, instead of reading an incomplete round as `generic`. `settings search test <provider>` now issues a REAL request for all five providers (bing, tavily, bocha, metaso, baidu) using the request shapes the product's own search tool sends; the new `verified` field says what `ok` is a statement about — `live_probe` when a request was actually sent and its status classified, `credential_presence` when nothing was sent because no key is configured or the credential could not be read, `nothing` when the probe could not run at all. Previously four of the five returned `{"ok":true,"code":"configured"}` on mere credential presence, so a revoked key passed a command called `test`. `settings search set --provider P --clear` no longer switches the active provider as a side effect: clearing is a credential operation that deletes the stored key (requiring `--yes`), and only a caller actually selecting a provider moves search onto it. Bing is selectable but takes no credential: `settings search set --provider bing --api-key-env V` is refused with exit 2 ("provider bing does not use an api key"), matching the provider's keyless request shape. `models show --reveal-key` prints `api_key_source` (`credential_store` / `environment` / `none`, rendered ahead of the secret so the verbatim value stays the last line): an `environment`-override model has a working key the CLI deliberately does not echo, which the old single `(not stored)` placeholder reported as if there were no key at all. Round-50 review: `settings search test` joins the honest-miss rule — a stored key this process cannot read (unreachable OS keyring under the file-fallback valves) reports the `credential_unavailable` probe row instead of the false `no_api_key` the other lanes already refuse to fabricate. Round-40 additions: the documented keyring behavior above is the DEFAULT — an explicit `CODEWHALE_SECRET_BACKEND=file\|local\|json` (legacy alias `DEEPSEEK_SECRET_BACKEND`, honored only when the primary is unset/blank) routes every credential read/write to the file-backed store inside `CODEWHALE_HOME` instead — process-wide, not CLI-only: the desktop app honors the same variable, so launching the GUI from a shell that exports it re-points the app at the file store too (keys previously in the OS keyring read as missing until reconfigured), which is the hermetic choice for headless CI boxes without a keyring; and settings mutations (`models add/edit/remove/use`, `settings set`) serialize cross-process on a `settings.json.lock` flock shared with the desktop app, so a CLI write either lands after the app's in-flight write or waits milliseconds for it; combined with the M1 migration-failure refusal above, a settings write can no longer silently drop or silently destroy the other side's data. `models discover` probes an arbitrary endpoint's model list — the GUI's fetch-model-list ladder as a blocking mirror: OpenAI-compatible `{data}` and bare-array shapes with three context-field spellings (`max_model_len`/`context_length`/`context_window`, tightest wins; LM Studio's `max_context_length` is a capability ceiling, not a served window, and is refused exactly like the connection-test lane) and three output-limit forms, Anthropic native `/v1/models` (paginated `has_more`/`after_id` — a missing or non-boolean `has_more` ends the run TRUNCATED rather than silently complete, round-3 review minor; round-4 review M6 — `x-api-key` + `anthropic-version` on the official `api.anthropic.com` host only (ASCII case-insensitive), any other host takes the key as a standard bearer credential, and keyless sends no auth header in either arm — with the gateway affinity header riding all three ladders like the GUI), Gemini native `/v1beta/models` (`nextPageToken` pagination, `generateContent` filter — an entry WITHOUT the field is kept, round-3 review minor, so a gateway omitting it cannot filter the listing to zero rows), and a loopback/private-address short-circuit that classifies the server kind in the GUI's vocabulary — `lm_studio` (with the underscore), `tachyon` (the `/v1/models` `owned_by` probe, checked ahead of SGLang's loose `/get_server_info` signature, the GUI's own ordering), `ollama`, `vllm`, `sglang`, and the rest — and routes to the Ollama/LM Studio ladders (GGUF training windows still refused; only `/api/ps` effective `num_ctx` or `/api/show` `num_ctx` count). An LM Studio whose keyless native `/api/v0/models` round fails for ANY reason — a decided status (401/403 on an authenticated server included), an unusable or broken body, or a transport failure — re-runs the KEYED OpenAI-compatible local ladder exactly like the GUI (whose `lmstudio_discovered` gives up on any v0 failure and falls through to `ladder_openai_local`), so an authenticated LM Studio lists instead of reporting `auth_required` from the keyless v0 round (round-4 review M5). A bare local base (no `/v1` segment) whose `{base}/models` 404/405s retries `{base}/v1/models` once (round-3 review M4b, the GUI `ladder_openai_local` mirror); a detected Ollama whose `/api/tags` fails transiently is re-checked once and reports its REAL classification (`error`/`auth_required`) instead of a compat-ladder rerun that would pin a busy server as `unsupported` (round-3 review M4a, the GUI `ollama_native_failure` mirror); a recheck that comes back healthy AND non-empty retries the native listing once instead of collapsing to the compat ladder, so an `/api`-only deployment lists native facts (`/api/ps` windows, loaded state) after a transient blip exactly like the GUI, and a still-failing retry falls back without a second recheck (round-5 review m1, the GUI m1-6 retry arm). `--wire` names the protocol explicitly: `anthropic`/`openai`/`kimi`/`responses` are accepted (`responses` maps to the OpenAI-compatible family exactly like the GUI's wire mapping) and any other spelling is a usage error; when BOTH `--preset` and `--wire` are given, `--preset` wins (models.rs `resolve_discovery_protocol`); without either the protocol defaults to OpenAI-compatible. The result classifies as `listed`/`auth_required`/`unsupported`/`error` — exit 0 only for listed (an empty list is still listed), 1 for the other statuses, 2 for usage — and rows carry per-fact `endpoint` provenance (the CLI has no catalog fallback, so `SOURCE` is always `endpoint`). Listing caps are per lane, and a cap that cuts something off sets the `truncated` flag (exactly at the bound nothing is flagged): the OpenAI-compatible ladder caps at 2000 entries; the anthropic and gemini native ladders cap at 3 pages AND 2000 accumulated entries; the native Ollama and LM Studio listings have no row cap — their `truncated` flag discloses partial context FACTS (Ollama's 50-lookup/20s `/api/show` sweep), not dropped rows. A 2xx body broken mid-stream (a proxy/VPN cut) classifies as retryable `error` with transport `network` — the GUI ladder's BrokenBody terminal — never as `unsupported`, while a mid-body TIMEOUT carries transport `timeout` (round-3 review minor, the GUI `MidStreamTimeout` split); transport classes are `timeout`/`dns`/`connect`/`tls`/`network` with the `tls` arm walked over the error SOURCE chain (round-3 review minor — the top-level reqwest Display embeds the URL, so a URL containing "ssl" cannot bias the class, and a real certificate failure no longer falls to `network`); discovery and its local signature probes ride a NO-REDIRECT client (round-4 disclosure: `Policy::none()`, the same leak rationale as `models test`), so a loopback endpoint that answers its signature or discovery paths with redirects classifies differently than the GUI, whose local probes follow redirects — a 3xx here is a decided final status, never a hop carrying custom auth headers onward; classified errors never embed reqwest text, URLs, or keys; and the credential comes only from `--api-key-env V` (an env var NAME, validated at parse, read at spawn; the value is trimmed like every stored secret, so a CI-style trailing newline never reaches the wire, and a set-but-blank-after-trim variable is refused so a blank key cannot masquerade as keyless) — a literal `--api-key` flag is rejected at parse time with exit 2, keeping secrets off argv like every other credential lane in this family. |
| `pinvou memory` | `overview`, `profile get/set`, `list [--store]`, `add preference/work-context`, `update`, `delete --yes`, `archive`, `pending confirm/ignore/never`, `organize --yes`, `organize-history` | `organize` rewrites the stores under LLM decisions, so it is gated behind `--yes` like the other destructive actions; it needs the model host (the organize pass runs with global prefs and the ACTIVE model — the same fallback the GUI's fresh-bridge path uses — and there is no `--model-id` on this command), boots the session store on the way up (see Known limitations: the retention sweep can evict), and, like the GUI, refreshes `snapshot.md` afterwards (best-effort); that refresh rewrites the document without the runtime section exactly like `overview`, and the organize report now discloses it the same three ways — the stderr note, a human `Note:` line, and `snapshot_rewritten_without_runtime` in the JSON (round-41 review: organize used to stay silent where overview disclosed). `organize` also takes a cross-process fd lock (`$PINVOU3_HOME/locks/memory-organize.lock`) before booting the host, so a second concurrent CLI pass is refused with `memory_organize_busy` instead of letting two CLI passes interleave destructive apply steps from up-to-75-second-old snapshots. Cross-surface exclusion now holds too: the feature layer's `organize_memory_with_llm` — the funnel every surface goes through (GUI button, scheduled executor, this CLI host lane) — takes its own cross-process `.organize.lock` (user memory directory) around the whole pass, so a GUI-triggered organize fails with a busy error while a CLI organize runs and vice versa. The residual disclosed gap is the post-pass `snapshot.md` refresh: it runs after `organize_memory_with_llm` returns and therefore outside `.organize.lock`, so two passes' snapshot refreshes can still interleave even though the store mutations stay inside the lock on every surface. `overview` reads like a read-only summary but also rewrites the shared `snapshot.md`, and it does so with `runtime: None` — a one-shot CLI owns no active session — so the rewritten document loses the runtime section the desktop app wrote, until the app next refreshes it. The command says so on stderr and in its own output (`snapshot_rewritten_without_runtime`) rather than leaving it to be discovered. Adding to a preference/work-context topic replaces the previous item in that bucket; profile-shaped preference text is rejected up front with `memory_add_not_materialized` and touches nothing. `profile set` applies the same fail-before-write rule to identity labels (round-40 review): a `--call-name`/`--assistant-alias` the profile normalizer would silently empty (over twelve characters after the punctuation/particle strip, question-shaped, task-like) is refused with `memory_profile_label_rejected` and the stored value is untouched — previously the rejected label was persisted as an empty field with exit 0, wiping a stored name. `pending never --reason` discloses the 80-character reason cap the same way `add`/`update` disclose their caps (stderr note plus `truncated`/`submitted_characters`/`stored_characters` in the output). The same error refuses a dedupe-reused pending row that is not this add's own candidate: the enqueue's dedupe hands back an existing pending row matched on the kind plus a case-insensitive content key and keeps that row's own topic, so a same-text GUI candidate queued in another topic bucket would otherwise be confirmed from here — approving a candidate the user never reviewed and replacing that bucket's item; topic, kind and text are each compared before the confirm, and nothing is confirmed or written on mismatch. `list --store` JSON is always `{items, cleanup_warnings}` for every store, and the never store is a first-class store: what `pending never` recorded (pattern, reason) is listed by `list --store never` and under the aggregate listing's `never` key, instead of being visible only through `overview`. Content is capped at 120 characters per item for both stores: `add` routes through the shared pending queue, which normalizes candidates to 120 before either store's own limit (160 for work context) can apply. A longer input is reported — `add` warns on stderr and sets `truncated`, `submitted_characters` and `stored_characters` in its output — never silently truncated, and `update` applies the same disclosure for its per-store writer caps (preferences 120, work context 160, timed stores 180). Separately from the cap, the confirm-time sentence cleanup (`clean_candidate_sentence`, the same stage the GUI runs) strips 请记住-style leading prefixes and outer punctuation from work-context text before it is stored, so what lands in the store can be a shorter sentence than what was submitted — that normalization is not part of the cap disclosure and fires no `truncated` flag. Write-time refusals: `add`/`update` can reject content (`memory_add_failed: memory candidate looks sensitive or task-like`, never-list blocks, empty preference) — that write-time gate is why `list`/`overview` render store content VERBATIM with no read-time redaction. `add`/`update` — and the `pending confirm` read-back, which materializes a GUI-queued candidate — also refuse outright with `memory_marker_refused` when the content carries a `<pinvou_user_memory>` block marker (round-45 review: such text could forge or prematurely close the runtime memory block boundary — the organize validator and review sanitizer already dropped it, and the GUI's own add path does not gate this, so the CLI is stricter on the scriptable lane). `organize` refuses with `memory_organize_disabled` when the memory feature is disabled — the gate is the `memory_enabled` pref (round-41 review: the locale policy only force-disables it under non-zh-Hans, and it defaults false even under zh-Hans, so enable it with `pinvou settings set memory_enabled true` under a zh-Hans UI language). The gate is organize-only and that asymmetry is deliberate: `add`/`list`/`update`/`delete`/`pending` read and write the stores without consulting the locale policy — pure, reversible storage the disabled app ignores — so gating them would only break scripting on installs that merely do not want the LLM pass. Round-46 review additions: `memory pending confirm` can exit 1 AFTER the confirmation has already landed — `memory_pending_confirm_unverified` (the raw-id read-back could not prove materialization; check `memory list --store pending`) and `memory_pending_confirm_not_materialized` (named cause list) — and the block-marker gate is ASCII-case-insensitive (an uppercase `</PINVOU_USER_MEMORY>` variant is refused exactly like the lowercase one). |
| `pinvou scheduled` | `list`, `show [--limit N]`, `create`, `update`, `pause`, `resume`, `pin`, `unpin`, `delete --yes`, `run`, `runs [--limit N]`, `runs-all [--limit N]`, `mark-viewed`, `chat-prompt` | There is no daemon here: a task fires only when the desktop app's scheduler sweep runs, so a task created while the app is closed starts firing at the next app start. Run HISTORY is bounded only by the desktop's retention loop (`MAX_TERMINAL_RUNS_PER_AUTOMATION`, pruned by the app's sweep): the CLI's `run` appends terminal records and never prunes, so cron-driven headless use grows a task's `runs/` directory without bound — reads degrade linearly and any later GUI run prunes back to the cap. Round-41: without `--limit` the display lanes now default to the newest 200 records per task (`DEFAULT_RUNS_DISPLAY_LIMIT`; distinct from the desktop's 500-record `MAX_TERMINAL_RUNS_PER_AUTOMATION` retention cap) (`runs`/`runs-all` probe one record past the cap so the marker is exact, and refuse a `--limit` above 100000 at parse time (round-49); `show` keeps the uncapped parse — its `--limit` slices the already-read list, and its `truncated` marker is computed from that list), and both output channels carry a `truncated` field plus a human note naming it — pass a larger `--limit` for more. Round-46 review: this now includes `show`, whose rendered run list — human rows and the JSON `runs` array — is capped at the same default with a `truncated` field; the task summary facts (`hasUnreadRuns`, running state) are still computed from the full run list, because capping those would report false facts. Surfacing the foundation's prune through `pinvou3_lib` is the upstream-first follow-up (round-41 review: the growth also taxes every OTHER store-opening command, because each process's boot-time retention sweep rescans the sessions directory with one metadata read per record; skipping the sweep's `sched-` records needs the same foundation-side change, since the scan lives below the frozen `pinvou3_lib` surface). What a running app re-reads and what it holds in memory are different halves. Task DEFINITIONS are re-read from disk on every sweep (`AutomationManager::list_automations` does a fresh `read_dir`), so a CLI `create`/`update`/`delete`/`pause`/`resume` is seen by a live app at its next tick without a restart. The SIDECARS the CLI co-owns — task kind, model binding, pin/UI metadata, run read-state — are no longer read once and rewritten whole from a stale in-memory copy: every app-side mutator of those files now re-reads the file first whenever it changed on disk (a cheap `FileStamp` identity check — length, mtime, and on Unix the file's inode, so a foreign write that preserves the byte length is still noticed), so a running app MERGES a CLI `pin`/`unpin`/`mark-viewed`/kind/model-binding write into its own next write to that sidecar instead of overwriting it. The residual same-instant write race is now fail-loud rather than silent: a persist whose file moved since this handle's last read (the collision window between the reload and the rename) is REFUSED with an error naming the retry, so neither side's write is destroyed — the loser's caller rolls back, the retry's reload merges the winner, and only a genuine double-write to the identical instant still loses one (Windows keeps the disclosed len+mtime aliasing corner, where such a same-length same-tick write is undetectable; round-40: and Unix has the analogous residual the code documents — `write_atomic`'s rename frees the old inode and the next writer's temp file can receive it, so a same-length same-tick foreign write onto a reused inode is likewise invisible, plausible on FAT/exFAT or network mounts). Archived-run reads are stamp-gated too: a CLI `delete`'s archived runs show up in a running app's sidebar at its next read instead of at its next unrelated archive mutation. The GUI's own compaction of a sidecar id list (dropping viewed-run entries and similar per-task rows for tasks no longer listed) is fail-closed as well: an unlisted id is dropped only when the foundation confirms the task is really gone (`get_automation` NotFound); any read error keeps the entry for a later round. A CLI MUTATION refuses with `scheduled_store_unreadable` (exit 1) instead of writing when its read of that sidecar was unhealthy — the file was malformed (the CLI quarantines to `.invalid-<timestamp>` beside the original; the desktop quarantines to `.corrupt-<timestamp>.<nanos>` and drops a `.invalid-desktop` sentinel, and readers on both surfaces refuse on any of those siblings), is absent right after a quarantine (the desktop app may hold the only healthy copy in memory and would be overwritten by a default-based rewrite on its next persist), or is unreadable at rest — so a corrupt sidecar never silently rewrites the registry from its default and drops the other tasks' entries; repair the file (or remove the `.invalid-*`/`.corrupt-*` quarantine copies and the `.invalid-desktop` sentinel to start fresh) and retry, and read commands keep degrading to the default with a warning. The executor lookups still re-read on a MISS: a task whose kind this handle has never seen, and a task whose model binding it has never seen, both pay one disk read before answering, so a task the CLI created while the app was up runs as its real kind on its pinned model instead of as an unattended full-permission chat — a guarantee that covers the chat kind only: a `memory-organize` task's recorded `--model-id` is displayed but not applied by its run path (GUI parity; that kind executes with the active model on both surfaces). Cached kind hits now check for foreign edits as well as additions; production dispatch reads a fresh, readable kinds registry and the definition under the app mutex. The CLI has no scheduled-message create or retarget command. List/show expose its raw kind and `targetSession`; `run` returns `scheduled_message_run_requires_product_host` and directs the user to the app panel. Prompt replacement for `session_message` is limited to the app's shared 32,768 Unicode-character cap; an unknown kind or unreadable registry refuses replacement before writing the definition. CLI prompt files for other supported kinds keep the existing 4 MiB file limit. A CLI `--model-id` change is no longer held hostage to that cache: it rewrites the DEFINITION's model wire name as well (definitions are re-read every tick), so the executor never sees the old wire name with the new pin. The reverse also holds: a CLI `delete` cannot stop a run the app's scheduler already started. `run` executes `memory-organize` tasks headless; chat-kind runs need the desktop runtime, and a task whose kind sidecar holds an unsupported value is refused by BOTH surfaces — here with `scheduled_run_unsupported_kind` naming the app executor's own remedy (update the app or recreate the task). `update --kind/--mode` are rejected (creation-time properties; every run is forced to `yolo` like the GUI), `--model-id X` (on `create` and `update` alike) resolves the model pin and the definition's model wire name as ONE pair — X's own wire name, exactly the GUI's `model: selected.model, modelId: selected.id` — and an unknown id is refused (`model not found: X`, exit 1) before anything is persisted; an active create (and `update`/`resume` that change an active task's schedule or status) resolves the next run slot eagerly through the foundation, so a past `FREQ=ONCE;AT=` is refused (`no future run`); an `update` that touches neither schedule nor status (e.g. a rename) does not re-resolve or re-refuse instead of being silently paused by the first sweep, and `create --paused` still stages a past stamp like the GUI. `create`/`update --prompt-file` is subject to the same credential-path refusal as the other model-context lanes (it is model context too; the canonical path is what is gated and read). `run` reconciles stranded CLI queued records (no foundation task id) to a terminal failed record on the next run, and `delete` only refuses GUI-owned active runs — a CLI process killed mid-run cannot wedge a task. Created tasks default `auto_approve` to true (the GUI's new-task default) and read `allow_shell` from the environment/settings like the GUI. Every scheduled command that boots the session store (including reads) runs the same retention sweep as the `sessions` family — counting headless `agent run` sessions (`agentic_` ids) against their own separate 500-session budget — so it can evict the oldest non-pinned GUI chat sessions (and the oldest non-pinned headless runs when that bucket is over cap); scheduled-run sessions themselves are exempt from both budgets. Round-50 review: the delete receipt no longer carries a fabricated `deletedSessionIds: []` — nothing on either surface populates or consumes such a field, and a fact-shaped key asserting an event nobody performed invited scripts to branch on it. The fail-loud persist guard is TWO-SIDED (round-42 review fix): the CLI's own sidecar writes stamp-check the file before the atomic rename, so a GUI write landing inside a CLI write's window REFUSES the CLI write with `scheduled_store_busy` (exit 1 — "the registry … changed while this command was reading it"; rerun the command to merge against the fresh registry) instead of being renamed over, and vice versa. Round-50 review: the CLI's stamp now carries the same platform file-identity half as the app's `FileStamp` (length + mtime, plus `(dev, ino)` on Unix — an atomic rename replaces the inode, so a same-length foreign write preserving even the mtime is still noticed). The residual is the platforms without a portable identity (the disclosed length+mtime corner there), the same check→rename sliver on both sides (a foreign write lost inside it forces a merge re-read on the next touch instead of freezing the cache), plus the same-instant and Windows/Unix metadata-aliasing corners described above. Terminal run RECORDS written by CLI `run`s are not pruned by the CLI — the GUI's 500-terminal-run retention sweep lives in the desktop app — so a purely headless setup accumulates one record per invocation per task until a GUI run prunes it back; watch `runs`/`runs-all` output size in cron-only setups, and bound it with `runs --limit N` / `runs-all --limit N` — the limit is pushed down per task (each task's newest N are read before the global merge, which then keeps the newest N overall). One more disclosed window on the destructive path: a CLI `delete`'s run-directory removal cannot fence the app's scheduler tick (the fd-lock is CLI×CLI only), so a tick whose definition read predates the provisional pause but whose run persist lands inside the delete can lose that run record unarchived, or leave it an orphan of a deleted automation — the window is sub-second and gated on the app's tick; the desktop's own delete fences it with cancel-active-run plus reconcile. Round-46 review disclosure on CONCURRENT EXECUTION: `run` executes only `memory-organize` tasks, and the organize pass is cross-surface single-flighted (`memory organize`'s busy lock, round-37), so a GUI scheduler tick firing the same task while a CLI `run` is in flight cannot duplicate side effects — the loser fails fast with `memory_organize_busy` and records an honest failed run (a wasted record, not a second execution); chat-kind tasks are refused on this lane entirely. Round-47 disclosure on the AGGREGATE lanes' read cost: `list`, `show`'s summary facts, `delete`'s divergent-record scan and `run`'s stranded reconcile read EVERY historical run record per invocation on purpose — the facts are exists-queries over all history (an unread run from months ago, a zombie `running` row, a misattributed record anywhere), so capping the read would report false facts; on a large un-pruned `runs/` directory these commands scale with total records (the display lanes `runs`/`runs-all` stay capped). Bounding them honestly needs a summaries/exists API upstream in the foundation's `list_runs` — the registered follow-up. |
| `pinvou plugins` | `tools list [--installed-only]/install/uninstall/auth/oauth-*`, `skills list [--installed-only]/install/update/uninstall`, `import <PATH>`, `export [--output PATH]`, `meta`, `recycle list/restore/purge --yes`, `recycle export <id> [--output PATH]`, `readiness`, `enable/disable [--scope]`, `project-skills on\|off` | `import` replaces the GUI's native dialog. OAuth login declines headless (`oauth_login_unavailable_in_cli`): the interactive grant happens in the desktop app. `readiness` reads credential presence from the OS keyring (for `ima` on every run regardless of install state; for other bundles when installed), which can prompt for access on macOS, and it NEVER reports a `cli`-kind bundle (the connectors) as ready: such a row always carries `ready:false` with `probe:"unavailable_in_cli"` and, absent any registry-visible fault, `reason:"connection_unknown_in_cli"`. A connector's readiness IS its live connection state, which the desktop answers from a `*_status` probe this crate does not link, so `false` there means "not determined here", not "known broken" — `pinvou connectors status` is the authority. Every other row carries `probe:"registry"`, and an installed package whose assets are gone is demoted to `reason:"assets_missing"`. Three write-path deviations from the GUI, each printed at the point of action: `tools install` skips the desktop's post-install `validate_remote_connection` handshake AND the rollback that handshake guards, so the CLI leaves the tool installed even when a failed handshake would trigger a rollback attempt on desktop; `tools uninstall` does not delete stored remote OAuth tokens, so a reinstall of that tool is still authorized; and every mutating action whose GUI counterpart hot-refreshes — `enable`/`disable`, `tools install`/`uninstall`, `skills install`/`update`/`uninstall`, `import`, recycle restore, `project-skills` — sends no hot-refresh broadcast (the GUI's `refresh_live_sessions_skills` + `refresh_permission_rulesets` need the engine pool), so a running desktop app keeps its live engines on the state they started with until they respawn; each of those payloads carries `hot_refresh: "not_broadcast"` and the human output appends the same note. `--scope both` is two independent single-scope writes with no two-scope transaction behind them, so a failure on the second scope cannot roll the first one back — the error names which scopes already landed, and the success payload reports them as `scopes_applied`. Each scope's write is the GUI's own load-modify-save (`load_disabled_bundles_for` → `save_disabled_bundles_for`), verified against a fresh read-back of what the writer persisted, and a failed write fails loudly instead of reporting an unpersisted success (concurrency with a running desktop app: see Known limitations). The install/import DenyAll syncs and the uninstall scope cleanups carry the same fail-loud contract, and the uninstall lanes snapshot every scope-cleanup owner BEFORE any directory disappears, then remove through the exact-owner form — a deleted id's normalized lookup can be re-owned by a foreign pack's claim, and the un-snapshotted removal would erase that pack's consent rows. Export and recycle-export refuse to overwrite an existing destination. `tools install <id> --secret KEY=ENV_VAR_NAME` (repeatable, one per manifest config key) feeds the tool's declared config from environment variables — the argv carries only the variable NAME, never the value, the same contract as `--api-key-env`. Builtin plugins (the embedded catalog, e.g. `session-reader`) can never be disabled, hidden or uninstalled: `plugins disable <builtin>` and `tools uninstall <builtin>` exit 1 with the builtin rule and leave the persisted toggle state untouched (reading the scope may itself persist the GUI-shared plain→DenyAll migration marker, but no scope list or initialization is written). Round-40: `meta --description` joins the hot-refresh caveat (a description in play can rewrite SKILL.md; a running desktop app keeps its live engines until restart; name-only changes skip the caveat, matching the GUI). |
| `pinvou connectors` | `status [<CONNECTOR>]`, `ensure-cli <CONNECTOR>`, `enable/disable <CONNECTOR>`, `logout <CONNECTOR> --yes`, `apply-skills <CONNECTOR>`, `connect <CONNECTOR> [--timeout SECS]`, `ima status` / `connect --client-id-env V [--api-key-env V\|--api-key-stdin]` / `logout [--yes]` | Vendor-CLI lifecycle for feishu/wecom/dingtalk/tmeet plus the ima skill connector (secrets via env/stdin only, like everywhere else). Runtime failures carry stable `connectors_*` codes a script can match — `connectors_install_lock_unavailable`, `connectors_npm_install_failed`, `connectors_archive_checksum_mismatch`, `connectors_legacy_marker_clear_failed`, `connectors_ima_credential_store_unavailable` (round-45 review: the family previously emitted only human phrases, unlike every sibling family). Vendor CLIs resolve in the GUI's order (lock-table install path → managed bin dir → npm global prefixes → PATH), so CLI-installed and GUI-installed vendor CLIs are visible to each other; `status` is the live connection authority the `plugins readiness` rows defer to. `connect` announces the login/QR URL live as the vendor prints it, and wecom's `qr.png` is written to a scratch directory the CLI points at (QR *rendering* stays GUI-bound, see the intro). `ensure-cli` installs the lock-table-pinned archive through the GUI `download_verified` candidate chain (opt-in GitHub acceleration-prefix env → the lock table's reviewed `mirrorUrl` → the official URL; each candidate sha256-verified, and the error names the candidate class, never the URL) — the mirrors exist because the official endpoints are unreachable on the networks the lock table was reviewed for, so a single-URL fetch would fail permanently there; tmeet installs through npm with the GUI's own two-attempt chain (default registry, then one npmmirror retry — a first-attempt timeout counts as the failure that triggers the retry, exactly like the GUI, and a double failure aggregates both attempts' causes; both attempts append to the shared `cli-install.log` under marker lines) — note this lane (and the tmeet shim execution) requires a system `node`/`npm` on PATH, where the desktop wraps its bundled runtime; the failure names the remedy, and both install lanes serialize through the cross-process `locks/connector-install.lock`. Disclosed asymmetry (round-42 review): the legacy `connectors/<platform>/bin/` layout migration runs only on the desktop side (`migrate_legacy_cli_binaries` at GUI startup/connect) — a legacy-layout install used only through the CLI keeps reporting `already installed` and only converges to the versioned layout (gaining the license side-file) after one desktop boot/connect. Two headless deviations, disclosed in the command output rather than silently: materializing the skill directories unpacks the desktop app's embedded bundle, so the SHOW direction reports `skills_unpack: "app-only"` (the HIDE direction (on `logout`, and on `apply-skills`/`enable`/`disable` when the gate says hidden) removes the skill dirs itself WITHOUT a `--yes` gate — deletion is scoped to the connector's own companion skill dirs under the bundle store, is idempotent, and is recoverable via reconnect (the SHOW direction unpacks them again), matching the GUI's sync semantics; failures are reported, not swallowed), and the execpolicy ruleset hot-refresh after `connect`/`apply-skills` needs the GUI's engine pool, so it is reported as not run. Round-50 review: when the connected-probe ERRORS on enable/disable, the receipt reports `connected: null` (human: `connected: unknown (probe failed)`) instead of fabricating `connected: false` — an unknown is not a clean not-connected verdict — and all three install-lock failure arms (directory-create, open, and the acquire that already carried it) name `connectors_install_lock_unavailable`. Consent writes (`enable`/`disable`, the connect-channel ENABLE grant behind `connect`, the VERDICT-RESPECTING maintenance gate behind the `apply-skills` show branch, the DenyAll install sync after `ima connect`, and the `plugins` scope writes) serialize their read-modify-write sections through the SAME cross-process funnel as the desktop app's own writers (`file_lock.rs`) — the residual last-writer-wins shape of the two-section whole-list writers is in Known limitations — and a failed consent write fails the command with the GUI's consent-failure marker instead of reporting success with zero consent (the install/connection itself has landed; the error names the residual). `connect` and `apply-skills` JSON carry `consent_granted`: `true` = this run landed a fresh ENABLE grant; `false` = declined or no-op — a legacy `<id>_disabled` marker, a standing verdict the gates honor (a ledger-backed toggle-off on `connect`; any stored row on `apply-skills`' maintenance gate), or an already-recorded consent — follow up with `pinvou connectors status` to distinguish. `connect --timeout` bounds the login, not the post-login consent write: that write waits on the cross-process store lock, so a frozen desktop app can hold the command past the timeout after the login already landed. |
| `pinvou knowledge` | `scan`, `stats`, `type-counts`, `collections ...`, `documents ...`, `index ...`, `search [--ext EXT]`, `model status/download/cancel`, `mounts/mount/unmount`, `remote connections/probe/collections/search`, `host status` | `collections add-sources`, `index resume` and `index retry` block until their import job reaches a terminal phase (like `scan start`): a one-shot process exits right after printing, so a fire-and-forget import thread was reaped mid-work and its job stranded `running` on disk with no owner. Their exit code and header are phase-honest (`done` exits 0; `interrupted`, `cancelled` and `done_with_errors` exit 1 and name the remedy). The wait has a no-progress liveness bound (300 s by default, overridable with `PINVOU_KB_IMPORT_STALL_MILLIS`); the liveness signature combines the job-row `updated_at` heartbeat (the importer ticks it every 5000 raw, pre-prune enumerations (not countable walked entries — a pruned-heavy tree would otherwise never tick), so the walk itself counts as progress) with the per-item counters, which move only during ingestion. A walk longer than the bound therefore completes; what can still trip the bound is a genuinely wedged thread, or a quiet phase such as the embedding-model load on a very slow disk — raise the env override for that; on timeout the invocation INTERRUPTS its stalled job first, so it is left `interrupted` — immediately resumable with `index resume <job-id>`, no desktop-app boot required — and the report says so (if even the interrupt cannot land, the remedy text honestly keeps the app-boot route). No CLI command ever runs the GUI's boot recovery of interrupted jobs — that is the desktop app's own crash handler; a job a killed one-shot process strands keeps its `running` state on disk, and reads keep reporting it until the app's next start relabels it `interrupted`/resumable. The blocking waits tolerate a short burst of unreadable status polls (a sustained cross-process SQLite write burst can outrun the store's busy timeout) before giving up — and a give-up interrupts the job first, so the exit stays honest AND the job stays resumable instead of orphaned `running` (round-41 review). The `add-sources` refusals carry stable codes a script can match: `knowledge_add_sources_blocked` (another collection's job blocks this one) and `knowledge_index_start_failed` (no fresh job was created), and `index retry <job> <item>` answers a bad item id on a resumable job with `knowledge_index_item_not_found` (round-45 review: it used to reuse `knowledge_index_job_not_found`, sending scripts hunting for a job problem when the item id was at fault). `index failed <job-id> [--offset N] [--limit N]` pages a terminal job's failed-items report, and `documents <collection-id> [--limit N] [--offset N]` pages a collection's documents with the same offset pagination the GUI uses (the store's `d.id` tie-break keeps pages disjoint), and `collections create --name <name> [--category C] [--description D]` completes the collections set alongside `update` (update takes the same three flags with at least one required; create takes no positional — a bare name is a parse-time refusal, exit 2). While the latest job is still `running`, `add-sources`/`resume`/`retry` refuse (its owner is another process; the desktop app's own `add sources` now applies the mirrored rule (round-40 review): a running job whose job-row heartbeat is fresh (within 600 s — 2× the default stall bound) refuses a GUI start too, so the two surfaces can no longer run two embedders over one collection except a sub-second simultaneous-start race (the freshness guard is a heartbeat read, not a lock — round-46 review narrowed this claim; the store's per-path last-write-wins keeps the collection consistent if it is hit), while a crashed process's frozen row goes stale and degrades to a normal start; `index cancel <job-id>` can drop it — immediate and deliberately NOT gated behind `--yes`, unlike `collections delete`/`documents remove`; the drop discards the staged progress (a cancelled job can never `resume` or `retry` — those accept only `interrupted`/`done_with_errors` — so recovery means re-running `add-sources` from scratch, and the cancel output says so). The import lanes spawn no vendor children, so on Ctrl-C the process-wide supervisor (installed by every `pinvou` invocation) forwards to nothing and re-raises: the run dies with no lane-specific cleanup — the job is recoverable exactly like a crash (staged progress survives; the app's next boot flips it to `interrupted`). `model download` declines headless (the in-process ONNX verification and progress events are GUI-bound); `model cancel` and `scan cancel` refuse honestly (`knowledge_{model_cancel,scan_cancel}_requires_product_host`) — the flags they could set are process-local to the desktop app, and nothing inside a one-shot process can ever be cancelled through them. `scan start` waits for the scan to finish inside the invocation (a fire-and-forget scan would be killed by process exit before doing any work), canonicalizes `--root` so a relative path or a symlink keys entries the way the index already does, and refuses a missing or non-directory root before starting. The incremental stale sweep only deletes entries that live under the roots the scan actually walked WITHOUT walk errors — any unreadable subdirectory (a chmod-000 subtree, an I/O error mid-walk) vetoes that root's stale sweep for the round, because the unreadable slice is just as undecidable — so scanning one directory never prunes what was indexed from another, and a vetoed round still reports `done` while ghost entries under the error root LINGER until a fully readable round cleans them (the safe direction; the veto is not reported separately). `collections delete` never boots the session store: mounted collections live in the desktop app's process memory and are deliberately not persisted, so there is no CLI-side mount to sweep, and the `SessionStore::boot()` retention side effect is not triggered (a booted sweep here was always empty by construction). `mounts`/`mount`/`unmount` refuse with `knowledge_*_requires_product_host` — mounted collections live in the desktop app's process memory and are not persisted, so a one-shot process can neither observe nor change them — and the refusal is returned BEFORE any store is opened. That ordering is the point: `SessionStore::boot()` is not a read, it enforces retention and irreversibly deletes the oldest non-pinned sessions, and booting it merely to decorate an unavoidable refusal with "session not found" destroyed chat history as a side effect of a command that can never succeed. The session-id charset gate still runs first, at parse time (exit 2). `--before YYYY-MM-DD` is exclusive: it matches files with mtime before the start of that UTC day, so the named day itself is never included (`--after` includes its named day from its start; `--ext EXT` filters the hits to a single file extension). Remote-knowledge WRITE operations are desktop-only in this build: the GUI registers roughly 35 `remote_kb_*` commands (collection create/delete/restore and permanent delete, document upload/replace/delete/restore/download, share create/stop, join approve/reject/cancel, device management), while this CLI ships only the four read-only `remote` lanes listed above — nothing here writes to a remote knowledge service. `remote search` takes `--limit N` (default 8, clamped to 1..50 at parse time; the server clamps the same range). The `remote probe` report carries the host's readiness verdict as a `ready` field alongside the identity fields. The wait carries the same no-progress liveness bound as the import lanes (300 s by default, overridable with `PINVOU_KB_SCAN_STALL_MILLIS`); on timeout it exits 1 with the partial-results caveat rather than hanging on a wedged scan thread, and a scan thread that PANICS lands the scan phase at `interrupted`, which this lane reports as an error instead of waiting forever. Round-46 review additions: `collections add-sources` refuses a source path under a credential/sensitive path before anything is enqueued (`check_sensitive_path` on the canonicalized path — CLI-stricter-than-GUI, since the GUI's folder picker has no such gate); a surface starting an import inside the `resume`/`retry` race window surfaces as `knowledge_index_busy` (exit 1) instead of the app's raw zh-CN text; raising `PINVOU_KB_IMPORT_STALL_MILLIS` above the GUI's fixed 600 s liveness bound does NOT raise the GUI's bound — a GUI start during a longer quiet phase still interrupts the import (resumable); and `collections update` JSON echoes only the fields the flags provided (round-45 partial-write change) — it is not the merged list-row DTO, so scripts must not read absent fields off it. |
| `pinvou personas` | `list [--source builtin\|user\|all]` (`embedded` is accepted as an alias of `builtin`), `show`, `create`, `update`, `delete --yes`, `equip`, `unequip`, `active` | Expert card deck CRUD. `equip` records the staged persona for the session sidecar and it IS delivered on this surface: the next `pinvou agent run --session <id>` turn consumes the equip sidecar once — the staged body is prepended into the submitted prompt at the same injection point the GUI chat send uses, then cleared one-shot. Delivery is AT LEAST once, not exactly once (two concurrent runs of the same session can both read the staged pair before either consumes, and a run dying between submit and consume re-injects on the next run — the loser's consume is a no-op; an identical-body restage is NOT lost — the consume guard compares the equip's nanosecond `staged_at` stamp along the persona id and body, so a same-body re-equip mid-run survives for the next run). While a card stays equipped after the body is spent, later `agent run --session` turns carry the GUI's per-turn light anchor (`equip_anchor`) — the worn card steers every turn, matching `personas active`'s report, not just the first one. One half of that GUI per-turn state is NOT reproduced headless (disclosed, round-40 review): a `conversational_only` card also empties the GUI's tool table for the turn, while the headless anchor reproduces only the text — a conversational card equipped here still gets the full tool table, with the card body as the only steer. Like the GUI's chat send, the delivery re-checks the card pool — but only trusts a pool this process actually enumerated: if the personas directory was unreadable, the turn runs WITHOUT any injection and the body stays staged (no orphan discard, no consume); a confirmed deletion warns, runs without the injection, and clears the staged body one-shot (`persona_id` retained, so `personas active` still reports the orphan until `unequip`). The desktop app keeps its own equip state and does not read this sidecar, so a CLI `equip` does not change how the GUI renders that session. `delete --yes` also sweeps every `persona_equipped.json` sidecar referencing the deleted card and reports the cleared sessions in `cleared_sessions`. Like the GUI's empty-input path, CLI-created cards fix `dept` to "specialized" and default emoji/color; a body over the 4 MiB cap — either lane (`--file` or `--stdin`) — is a content error (exit 1), and equipping a card whose STORED body exceeds that budget is refused too (possible for desktop-created cards; the GUI's writer has no cap). The `--file` body lane joins the gated-read rule the other families follow: it is canonicalized and refused when it crosses a credential path (`refusing body file`), because the card body is injected verbatim into the next turn's prompt (round-44 review). The sweep is one-sided: the GUI's own persona delete never touches `persona_equipped.json` (the sidecar is a CLI concept), so a card deleted from the desktop app leaves an orphan behind. `active` now fails on such a session instead of answering "none" — the sidecar is there and still holds the deleted card's full injection body at 0600 — and names `pinvou personas unequip <id>` as the remedy, which clears it without consulting the card pool. When the card is unresolvable only because the personas pool could not be read in that process, the failure says so and changes nothing — the destructive remedy is reserved for a confirmed deletion. |
| `pinvou projects` | `list`, `create --name N [--root PATH]...`, `update <id> [--name N] [--root PATH]... [--clear-roots]`, `delete <id> --yes`, `move <session-id> [<project-id>] [--yes]`, `rebind <from> <to> [--yes]` | Session project grouping on the same `ProjectStore` as the GUI (the CLI's list JSON is a superset of the GUI wire DTO: the GUI omits the `created_at`/`updated_at` timestamps from the wire while keeping per-root availability, the CLI renders both, plus the full `assignments` map — that field is part of the GUI's `ProjectRootStatus` wire DTO, restored by #463's round-14 review). Deleting unassigns sessions, never deletes them. `move` without a project id is the GUI picker's ungrouped entry, and it is now gated the way the GUI gates it (`aria-disabled` unless the session resolves to a project): the session must currently RESOLVE to one — tier 1 the store's own assignment, tier 2 auto-grouping by its bound workspace directory — or the command is refused. The gate matters because the entry it writes is not a "clear": it is an EXPLICIT ungroup whose whole purpose is to stop auto-grouping from putting the session back, and nothing on either surface turns it back into "grouped automatically"; only another `projects move <session> <project>` overwrites it. Because that write is irreversible, the ungroup form requires `--yes` before any store access, like `projects delete`; the reassignment form `projects move <session> <project>` deliberately takes no `--yes` — its write is reversible through another move, so it is not in the destructive set with `delete`/ungroup/`rebind`. `move` also skips the GUI's add-workspace-root lane (needs the ACP pool) and rejects scheduled-run sessions like the GUI. `rebind <from> <to>` is the store's directory rebind under its fence: it migrates every project root and session assignment/workspace binding under the old directory onto the new one — session bindings first, project roots committed last after an overlap pre-flight, idempotent so a retried run converges — and it is gated behind `--yes` like the family's other wholesale writes. It deliberately skips the desktop-only runtime half of the GUI's `rebind_workspace_root` (active-turn eviction and post-busy reclaim need the live ACP/engine pools), and the command output discloses that skip. Per-session failures are report-and-continue (the GUI's own semantics): `rebind` exits 0 with the failed ids in `failed_session_ids` and the human list — like `agent run`'s timeout, one of the documented exit-0-on-partial-failure exceptions, so scripts keying on exit 1 must read the payload (round-44 review: this exception was undocumented). The store boots once per process and rewrites the whole file on every write: changes made while the GUI runs stay invisible to it until it reloads, and its next projects write overwrites them — do projects edits while the app is closed. The rebind fence is process-local, so a live app's root-accepting project write can still interleave with a CLI `rebind`; each individual write stays atomic and a rerun converges any interleaved half (round-49: the command's stderr note says the same). Round-46 review caveat: unlike the codex index and the legacy binding table (both of which refuse), a corrupt `projects.json` fails OPEN — the store boots to an empty table with a `[projects] load ... failed` stderr line — so a corrupt-store `create`/`update`/`move`/`rebind` persists a defaults-derived table and `rebind` can report `0 project(s)` with exit 0 while the session lanes still moved; repair the file first (the Known-limitations settings entry names this store too). |
| `pinvou code` | `agents list/status/install`, `login/logout`, `providers add/update/remove/import/switch/switch-official/...`, `sessions list/info/...`, `workspace list/search/preview/changes/diff/branches/checkout`, `checkpoints ...`, `run`/`permissions`/`respond`/`providers probe` (decline with `code_*_requires_product_host`; `agents install` declines the same way — the vendor install script runs under GUI supervision) | Code-mode (ACP) configuration and read-mostly workspace ops; read-only workspace ops list/search/preview/changes/branches call the GUI's own `codex_acp::workspace` module, while `workspace diff` is a bounded local mirror of it (round-46 review correction, its unbounded-untracked-read reason fixed on the GUI side by the round-48 `DIFF_LIMIT+1` bounding: the GUI original still carries Chinese section copy and has no whole-workspace composition; the mirror is differentially pinned by a contract test, and the round-45 tracked-unmodified diff fix lands on BOTH surfaces — the GUI's diff view and this lane alike); checkpoints reuse the real shadow-git implementation; agent CLIs resolve like the GUI (override env var → official install dir → PATH; Windows `.exe`/`.cmd` aware), except that the GUI also tries the adapter-beside native runtime location for claude first, which is app-bundle-specific and not mirrored here. `workspace checkout --mode commit` disables `commit.gpgsign` for its commit (git runs with stdin `/dev/null`, so a signing pinentry prompt would hang the command until interrupted — the git lanes deliberately run without a deadline): the commit is UNSIGNED even for a `commit.gpgsign=true` user — and the GUI's commit lane applies the SAME suppression (its own `checkout_commit_args` mirrors this builder argument-for-argument — kept drift-safe by tests, not a shared body), so a signature-based audit must not treat branch-switch commits from EITHER surface as verified. The busy cases surface with STABLE error codes, so scripts can match a code instead of message text: `rewind_busy`, `checkout_busy`, `diff_busy`, `undo_busy` (any `{action}_busy`: another pinvou process is mutating the session/root, exit 1) and `{action}_lock` when the lock file itself cannot be taken. `providers --wire-api` also accepts the app parser's `openai_compatible`/`chat` aliases. `providers add --agent claude` requires a `--model-slot SLOT=MODEL` pair for every slot in the app's published `CLAUDE_MODEL_SLOTS` list: `ProviderManager::save` treats every one as mandatory, because a missing slot makes Claude Code's sub-agent and helper calls fall back to official models (official traffic). The pre-check imports the app's published slot list (`features::codex_acp::CLAUDE_MODEL_SLOTS`, widened from `pub(crate)` for exactly this use), so it fails with a readable message naming the live slot ids instead of the store's untranslated "<slot> is a required field", and cannot drift when the app adds a slot. `code permissions`/`code respond` refuse before any session-store access (the refusal is unconditional, so the store boot's retention sweep never runs for them). `login` announces the authorization URL and device code on stderr the moment the vendor CLI prints them rather than after it exits: the child deliberately stays alive until the user opens the link (kimi's device-code flow cannot complete otherwise), so a link published at exit is published too late; the rest of the transcript is still echoed once, redacted, at the end, and a timeout keeps the captured link. Interactive ACP turns and the pending-permission flow are desktop-process-bound. Round-46 review additions: `checkpoints` failure detail tails can carry the store's zh-CN copy (the stable `code_checkpoints_*` codes keep scripts safe — the tails are not translated); `code providers switch` fetches the keychain value BEFORE the section lock (a parked keychain prompt no longer holds the cross-process flock past its timeout), so a peer Replace landing inside the sub-second peek-to-lock window can apply the previous key VALUE — the next switch/save converges it (a visible 401, never a silent lost update), and the providers save lane (the internal store-save step `providers update`/`providers switch` drive — not a subcommand of its own) fails honestly with a retry hint if a peer changed the same provider's credential concurrently. |
| `pinvou files` | `ingest <PATH> [--output PATH]` | File → markdown extraction (pdf/office/email/archive/text), the GUI attachment pipeline. A relative `<PATH>` is resolved against the cwd first (the GUI's upload policy rejects a relative path outright, which is useless from a shell); the resolved path still has to be an existing regular file under `$HOME` and outside the credential path components — credential DIRECTORIES and credential FILE names alike (`id_rsa`/`id_ed25519`/`id_ecdsa`/`id_dsa`, `credentials.json`, `.env`). The policy errors and the `warning` chips are GUI i18n copy (Chinese) and are translated to English here via an enumerated-message table, including the `$HOME` refusal, which explains the confinement rather than restating it — unrecognized text passes through untranslated, so a GUI copy change can surface Chinese here until the table learns it. `--output PATH` follows the family export contract (same as `sessions export`): an existing destination is refused, the file is created exclusive at 0600 (unix), and a failed write cleans up the partial file it created. |
| `pinvou voice` | `transcribe <audio>`, `postprocess --mode ... (--text S\|--text-file F) [--draft S\|--draft-file F]`, `asr-status`, `asr-install [--yes]` | Transcription of an audio file up to 4 MiB (GUI `recording_too_long` bound); recording itself is GUI-bound. `--draft`/`--draft-file` carry what the GUI sends as `draft_text` (the input-box text), assembled into the same `DRAFT_TEXT` block the edit prompt's rule 10 promises, and `--mode edit` — whose whole job is rewriting that draft — now REFUSES without one (exit 2) instead of sending the model a prompt with nothing to edit (an empty or all-whitespace `--draft-file` counts as none; `--mode dictation`/`--mode task` silently drop an empty draft instead). `--text-file`/`--draft-file` apply the same credential-path refusal as `files ingest`/`feedback --body-file` (`check_sensitive_path`, canonicalized — round-40 review): their content is the model payload, and a scripted alias must not be able to ship a credential file to the configured endpoint. Every postprocess result carries `omitted_stages` (`deterministic-rule-corrections`, `shrink-and-protected-term-validation`) in JSON and a trailing `Note:` line in human output: those are the GUI's client-side pipeline stages (`applyVoiceDeterministicCorrections` and `validateVoicePostprocessOutput`) that the CLI deliberately does not run, because the GUI writes its result straight into the user's input box unseen while the CLI prints it for a human to read. `asr-install [--yes]` is Linux-only and system-touching (it can install ffmpeg via the OS package manager), so it requires `--yes` like `deps install`; the model download is verified by sha256, and the command now takes a cross-process lock before any probe or download — a second concurrent run is refused with `asr_install_busy` rather than interleaving writes into the same `.part` inode (the GUI's equivalent guard is a process-local flag another process cannot see). `transcribe` reports `ffmpeg_missing` when only ffmpeg is absent, except for `.wav` inputs: the native lane feeds those the raw wav (GUI parity), so only a warning is printed. The engine wait budgets are now disclosed per lane (round-50 review — the native lane previously borrowed the external lane's budget silently): the native engine lane defaults to 300 s, the GUI's own native budget (`voice_asr.rs:400-415`, "long recordings can take minutes"), while the external-CLI lane shares the contract's `VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS` (300 s) with the GUI's own external-CLI lane (`local_asr_timeout`) — a 60 s wait could not cover a multi-minute transcription on either surface; both honor the same `PINVOU3_ASR_TIMEOUT_SECS`/`PINVOU3_DEEPSPEECH2_TIMEOUT_SECS` override, and the engine is kill-tree'd when its budget expires. The `asr-install` size cap is the app's per-spec band (`expected_size` floored at 16 MiB, doubled) rather than a flat 512 MiB, so the two surfaces refuse the same hostile-mirror balloon. Postprocess reports `truncated: true` on the Anthropic preset when the response carries `stop_reason: max_tokens` — the GUI's detection, mirrored here (raise the token budget or retry if an answer still looks cut off) — and on the GUI-parity input clip: input past the shared 16,000-character postprocess cap (or an edit-mode draft clipped the same way) ORs `truncated: true` into the result on both the model and empty paths, so a consumer cannot mistake a clipped rewrite for a complete one. The postprocess request bodies carry the GUI's wire exactly: no `temperature` field (a hard-coded 0 400s on gateways that pin sampling server-side) and the mandatory `x-opencode-session` header on OpenCode gateway routes. Two disclosed deviations remain on this lane: the shared-bridge fallback is a hand-rolled clone that cannot run the pool's `finalize_runtime_bridge` step (vLLM served-name correction + operator-route fact adoption), so on a single-model vLLM-class route whose configured name is not the served name the GUI sends the corrected name and the CLI sends the configured one; and the reasoning-control fallback covers the qwen and deepseek model-name arms but not the GUI's URL sniffing (the dialect module is crate-private there). On macOS, `asr-status` reports the host Speech runtime (`ready: true`), but `transcribe` uses the external ASR CLI lane — the JSON adds `cli_transcribe_ready` for what the CLI itself can do. On Windows, the CLI probes the real engine/ffmpeg state instead of trusting the GUI's MSI-bundled-runtime branch, so its `asr-status` can disagree with the GUI's and reports `installable: false` plus `gui_install_only: true`. The note there now names the remediation that is actually reachable from this process: point `PINVOU3_ASR_CMD` at the MSI's bundled `pinvou-asr.exe` (or copy the engine and model into AsrDir). The MSI installs the engine and model beside the desktop executable, and the CLI only ever looks under `$PINVOU3_HOME/asr`. Making the CLI discover the MSI copy by itself is an app-side change, not a CLI one: those paths resolve through `pub(crate)` `platform::os::windows` helpers that this crate cannot call. |
| `pinvou deps` | `check`, `install <NAME...> --yes` | External dependency detection/installation (apt/Homebrew/bundled). `install` streams the installer's progress hook to stderr (the same hook the GUI turns into `deps:install_progress` events), so a multi-minute `brew`/`pkexec` run is not indistinguishable from a hang; stdout stays the single result line. Its JSON field is `requested`, not `installed`: the value is the caller's argv, and the adapters do not report back which packages the package manager actually placed on disk (Homebrew installs per package and joins the failures; apt installs the batch in one `pkexec` call), so naming it `installed` would read as a verified outcome it is not — `deps check` is the lane that answers what is installed now. On Windows, an `install` of an already-present dependency (LibreOffice) is a lib-owned no-op (`Ok(())`) that the CLI renders exactly like a real install — the same "Requested: …" line and "installer reported success" note — so the two are indistinguishable from the output alone; verify with `deps check`, which is the lane that answers what is installed now. `deps check` itself also diverges from the GUI's settings dialog on Windows in one named way: the GUI's Windows adapter drops the `voice_asr` row and adds the two model-download rows, while the CLI renders the shared lib list verbatim — `deps.rs` documents why (the shared list is what the CLI can verify without the app's Windows-only download lanes). The installer child itself has no deadline (GUI parity — a `pkexec`/`brew` run takes as long as it takes), and it runs as a foreground child of the CLI: a terminal-wide interrupt (Ctrl-C) reaches it, while a kill addressed to the CLI pid alone leaves it running to completion, reparented. |
| `pinvou feedback` | `submit --type issue\|suggestion --title T --body-file F [--attach PATH...]` | Writes one receipt under `feedback/receipts/` (0600 on unix, carrying the submitted request) and prints the GitHub issues URL (GUI opens the browser). Nothing is left under `feedback/pending/`, which the platform paths module defines as where the headless CLI stages a feedback request while its submission is in flight. The JSON carries an `uploaded` boolean — the field scripts should branch on, since the community edition never uploads and a human-readable `status` cannot be parsed for that — plus an `attachments` list echoing the registered paths. `--attach` registers a path only (nothing is read, nothing is uploaded), but the path lands in that permanent receipt, so the CLI refuses a path crossing a credential component — and the same refusal now covers `--body-file`, whose content is embedded in the same receipt — (`artifact_crosses`-style `check_sensitive_path`) — a one-sided guard: the GUI only limits its own picker (image/video extensions `png/jpg/jpeg/gif/webp/mp4/mov/webm`, at most 5 attachments), and its Rust submit lane applies no path or extension policy, so the CLI's credential-path rule is stricter than the surface it mirrors, not a mirror of one. The CLI also does not restrict extensions or count the way the GUI picker does. |
| `pinvou monitor` | `status`, `snapshot` | One-shot model/GPU/vLLM sample instead of the live dashboard. Both subcommands emit one key set regardless of whether a model is configured. The model lookup loads settings through the persisting `UserPrefs::load` (the same disclosed side effect the models/settings row names): a nominally read-only `monitor status` can normalize `settings.json` or migrate a plaintext key into the OS keyring. `snapshot` reports `self_perf` and `app.session_uptime_secs` as not-applicable (listed in `not_applicable_headless`): they accumulate over the desktop app's lifetime and a one-shot process cannot sample them. The `snapshot` lane's `vllm` object serializes the shared engine snapshot whole (the same `VllmSnapshot` the GUI's `get_monitor_snapshot` invoke returns inside its `MonitorSnapshot`), so its key set is part of this lane's machine contract and is pinned key-by-key by the CLI's inline monitor key-set test — the top-level shape guard cannot see nested keys, so without the pin an app-side field change widened the object silently (round-1 review). The lane's `cpu` object serializes the shared `CpuSnapshot` whole (the same struct the GUI payload carries), so its key set (`name`, `total_usage_pct`, `process_usage_pct`, `logical_processors`) is machine contract too and is pinned key-by-key like the vllm object; the human `Cpu:` line mirrors both gauges (`process=` is the per-core-normalized process usage; `-` means not-yet-sampled, failed-probe, or an unusable pair (counter wraparound / zero elapsed wall time) — and in this one-shot lane both gauges are usually `-` (the process gauge always needs a predecessor; the system gauge is platform/probe dependent — the Windows PDH counter primes its query at open and collects again in the sample, so `total_usage_pct` can already carry a reading on the first snapshot, which the renderer preserves as-is); `cores=` appears only when parallelism probing succeeded — a probe failure reports JSON `logical_processors: 0` and omits `cores=`). The headless additions (round-2 review) are exactly the fields this lane renders: `num_requests_running` / `num_requests_waiting` (the raw vLLM queue gauges behind the `status` state machine, as `f64`; summed across every Prometheus series of the metric, so under vLLM data-parallel this is the fleet total in flight, not engine 0's queue), `diagnostic` (present iff `health_status` is `offline`, refining it: `models_http_error` with `http_status`, or `models_unreachable` with `transport` ∈ `timeout` / `dns_failed` / `connection_refused` / `network_error` and an `endpoint` reduced to scheme/host/port — never the raw error text, whose Display embeds the full request URL), and `notices` (`metrics_unavailable` when a local `/metrics` is unreachable or its 200 body parses to no vLLM series, so an all-null metric set is never silently readable as no traffic; `context_window_inferred` when the display window came from model-name/preset inference, which fires regardless of `metrics_applicable`). `health_status` is the authoritative verdict channel (`verified` / `unverified` / `missing_api_key` / `auth_failed` / `offline` / `mismatch`); the verdicts other than `offline` carry `diagnostic: null` because they are self-describing. Counters (`prefix_cache_*`, `ttft_*`) are likewise summed across engines and stay cumulative over the vLLM process lifetime (a restart resets them; difference two samples for an interval). The human `Backend:` line renders `queue=R/W`, `diag=<code>` and `notice=<codes>` when present, while `status` deliberately stays on the health-dot subset (`STATUS_KEYS`). |
| `pinvou artifacts` | `list [--session ID]`, `read`, `write <session> <path> (--file PATH\|--stdin)` | Cross-session deliverables index + markdown-safe artifact read/write. Reads are capped at 10 MiB (the GUI's edit cap — a larger artifact the GUI displays is CLI-unreadable) and the list scan skips per-record files over 32 MiB, reporting them as `skipped_sessions` in the JSON instead of silently shortening the index; records that cannot yield a row (no literal `"artifacts"` key) also skip the JSON parse — the capped read still runs — and a record carrying NEITHER `"artifacts"` NOR `"metadata"` is parsed anyway so corrupt records stay disclosed (a record cut off after `metadata` but before `artifacts` is the one corrupt shape the parse-skip keeps silent, round-44 review); a sessions root that cannot be listed AT ALL (permissions, `sessions` shadowed by a file) fails the command rather than rendering as a clean empty index. `read`/`write` apply the credential-component half of the GUI's path policy: a path crossing a credential component is refused with `artifact_crosses_sensitive_component`. `write` overwrites an existing md deliverable WITHOUT `--yes` on purpose — it is the GUI editor's save semantics (md-only, existing-file-only, 10 MiB cap) — the one family mutation that silently replaces prior content, so scripts wanting a guard should `read` first. |

> Note: human output collapses control characters in every rendered cell
> (`feedback`'s `Attachment:` cells and the `Warning:` rows included); JSON
> stays verbatim — including the `warnings` array's converter tail.

## Migration from the pre-#507 CLI

This is a `feat(cli)!`: contracts that existed before the family work changed
shape. The behavior flips a script written against the pre-#507 CLI can hit:

- `agent run` now persists its session by default (GUI parity); set
  `PINVOU3_AGENT_TASK_KEEP_SESSION=0` to restore one-shot cleanup. A session
  renamed away from the fresh-run placeholder title counts as adopted and
  survives even on the opt-out.
- `agent run --prompt-file` must be a REGULAR file of at most 4 MiB
  (symlinks are followed; FIFOs, character devices and `<(...)` are refused).
- `--output json|human` is claimed from the two ends of the argument list (a
  leading run before the family token still counts, exactly as the conventions
  section states); a pair appearing mid-title/mid-argument is left to the
  family parser — refused as an unknown flag where the family has no
  `--output` of its own, and taken as that flag's destination where one exists
  (the collision lanes the conventions section names).
- `settings search test <provider>` sends REAL probe requests for all five
  providers and reports `verified` (`live_probe`/`credential_presence`/
  `nothing`); it no longer answers `ok` on mere credential presence.
- `settings search set --provider P --clear` no longer switches the active
  provider as a side effect, and requires `--yes` (it deletes the stored
  key).
- Eval scores are not comparable across the gaia deadline change carried on
  the base layer of this stack; its migration notes apply.
- GUI-bound surfaces stay in the desktop app (see the section below).

## Deliberately absent (GUI-bound)

Detach/tear-off windows, desktop pet, the embedded browser and its shared
control, artifact visual previews/design inspector, chat cards and streaming
rendering, voice recording UI and the global shortcut, drag-drop/clipboard
capture, the live theme/language switching and notification surfaces (their
`settings set` prefs persist, as do the pet and voice-shortcut prefs:
`settings set pet.enabled`, `settings set voice_shortcut_enabled`), QR image rendering
(URLs are printed instead), the WebUI remote-control pairing, the updater
(stubbed in the community build), the local vLLM bootstrap wizard, the
shared-knowledge-host management lanes (install/upgrade/backup/restore/
remove/reconnect/owner/lan management — the GUI's `shared_kb_*` commands;
`pinvou knowledge host status` is the only headless lane), and the
super-permission pkexec toggle.

## Known limitations

- Connector CLI installs (`connectors ensure-cli`) are serialized CLI×CLI
  through the shared `locks/connector-install.lock`, but a GUI-triggered
  install of the same connector takes only the desktop's in-process mutex —
  GUI×CLI interleaving is NOT serialized. The outcome stays correct (both
  payloads are SHA-256-pinned identical bytes installed by atomic rename —
  the NATIVE lane; the tmeet npm lane is version-pinned only and trusts the
  registry's own integrity check, so a compromised mirror could serve
  different bytes there (GUI parity, disclosed — round-37 review named the
  trust difference explicitly); realistic worst cases are a duplicated
  download and a transient spawn-ENOENT while the other surface migrates a
  legacy layout, but the residual is real until the GUI takes the same file
  lock. The voice
  `asr-install` residual is of the same class and disclosed on the command.
- The same GUI×CLI class applies to ima's stored credentials: `connectors ima
  connect` snapshots the previous client-id/api-key values up front and rolls
  both back if its post-steps fail. A GUI `ima connect` completing between
  this snapshot and the rollback can lose its freshly stored credential (the
  rollback deletes the references it now shares) — byte-for-byte the GUI
  rollback's own shape, so this is parity, not a CLI defect, but it is
  undisclosed there; avoid running both surfaces' `ima connect` at once
  (round-38 review).
- CLI consent/scope writes to `disabled_bundles.json` (`connectors
  enable`/`disable`, `plugins enable`/`disable`/`project-skills`, the
  DenyAll install sync after `plugins` installs/imports and `ima connect`,
  the connect-channel ENABLE grant behind `deny_first_register_connector`
  for `connectors connect`, the VERDICT-RESPECTING refresh variant behind
  the `apply-skills` show branch — round-3 review: a maintenance command
  has no connect gesture, so its gate must not lift a stored no-ledger
  verdict — the recycle-restore consent gate after `plugins recycle
  restore`, and the teardown consent cleanups after `connectors ima logout`
  and `plugins uninstall`) serialize their read-modify-write sections
  through the SAME cross-process funnel as the
  desktop app's own writers (`file_lock.rs`, the #521 generalization of
  #517) — they are not last-writer-wins per section. The residual race is
  the two-section shape of the CLI whole-list writers (`connectors
  enable`/`disable` and `plugins` toggles read the current list in their
  own lock section, then save a whole new list in a second lock section):
  two such writes, or one racing
  a desktop-app composer write to the same scope, resolve last-writer-wins
  per save (round-1 review: the doc's former "until the cross-process lock
  (#517) lands" tail described a lock that has since shipped).
  `bundles.json` and `recycle-bin.json` are NOT in that class. The `bundles.json` store mirror
  `connectors status` connects and disconnects write through the app's
  `BundleStore` (`bundle_store_on_connected` / `bundle_store_on_disconnected`),
  whose persists serialize on the cross-process `file_lock::with_file_lock`
  (`bundles.lock`) — but each writer merges against its own load-time
  snapshot (`upsert_preserving`'s own doc says so), so a CLI write racing a
  live desktop-app write is still last-writer-wins on the whole record list:
  the same residual class as `disabled_bundles.json`, just with serialized
  file I/O instead of torn writes. The recycle bin's `recycle-bin.json`
  manifest does its whole load→mutate→save inside the cross-process lock
  (`recycle-bin.lock`), so `plugins recycle purge/restore` racing a live
  desktop-app recycle serializes correctly — the residual there is a wedged
  lock holder, not lost updates.
- The vendor-CLI drive plumbing (connectors `ensure`/`connect`/drain/tar,
  voice ASR and model download, code `login`/probes) carries per-site
  drain/cap plumbing and per-site timeout-kill calls; consolidating them
  behind a shared `run_vendor_cli` helper is a tracked follow-up. The spawn
  and signal half IS consolidated in this PR: every vendor child goes
  through `support::supervise` (`spawn_supervised`, process groups, a
  SIGINT/SIGTERM/SIGHUP watcher with bounded grace and tree-kill, re-raise
  128+N). Scope notes: POSIX signal supervision is unix-only — on Windows
  same-console children receive console events themselves, while
  `CREATE_NO_WINDOW` children (voice ASR) are unsupervised; SIGQUIT and
  SIGTSTP are deliberately unhandled (a stopped CLI leaves its vendor
  groups running behind it, and a SIGTERM delivered while stopped pends
  until SIGCONT); and the pkexec/brew installer child of `voice
  asr-install`/`deps install` runs as an unregistered foreground child of
  the CLI (GUI parity), so a terminal-wide interrupt reaches it but a kill
  addressed to the CLI pid alone leaves it reparented.
- Round-48 disclosure: scheduled task DEFINITIONS
  (`~/.pinvou3/automations/<id>.json`) are written by the foundation's
  shared writer, which stages under a fixed `<id>.json.tmp` name with no
  cross-process lock or stamp — the one resource in the scheduled family
  without a guard (the sidecars are stamp-checked, run records stage under
  pid-unique names). A GUI write and a CLI write (`scheduled run` refresh,
  `pause`, `resume`) of the SAME task landing inside each other's
  write→rename window can rename each other's content, and a torn payload
  wedges the whole automation listing (both surfaces refuse or degrade)
  until the file is repaired. The window is milliseconds and needs the
  same-millisecond same-task collision, but the foundation fix (unique
  per-writer staging, prepared upstream) is the real remedy; the CLI-side
  writer for its OWN files already stages under pid+nonce names.
- The featureless build compiles again — lib and tests alike: `cargo check
  --workspace --no-default-features --locked` (and `--all-targets`) is clean
  since the family modules used to be `cfg`-guarded and are not anymore (the
  unguard also removed `knowledge.rs`'s unguarded `anyhow` — the reason
  `scheduled.rs`, `voice.rs`, and `monitor.rs` never name it at all), and the
  `#[cfg(not(feature = "product-backend"))]` fallback arms
  (`product_backend_not_enabled`) in `agent_task.rs` and `lib.rs` are
  reachable again — and a `cli-lint` step builds `--no-default-features` so
  the configuration can no longer rot silently.
- Voice postprocess does not run the GUI's client-side deterministic
  corrections or output validator (both named in every result's
  `omitted_stages`), and does not mirror the
  GUI's ASR engine-integrity verification. On Windows the CLI also cannot
  discover the engine and model the MSI installs beside `pinvou.exe`: those
  resolve through `pub(crate)` `platform::os::windows` helpers, so closing
  that gap needs an app-side visibility change. `PINVOU3_ASR_CMD` is the
  reachable workaround today. The ASR fallback contract also deviates
  headless by necessity: after a native engine failure the external-CLI
  fallback resolves ANY candidate command (configured override, managed
  dir, or `pinvou-asr` on PATH), while the GUI falls back only on an
  explicitly configured override and otherwise reports `asr_engine_error`.
- `knowledge index status` without a job id derives its answer from an
  infallible lib call, so once the store is open there is no failure it can
  report — an empty index reads as an idle status. The store open itself is
  fallible (`knowledge index store unavailable at ...`, exit 1), and `index
  status <job-id>` is fallible too: an unknown id is mapped onto the family's
  stable `knowledge_index_job_not_found` code rather than leaking the
  underlying driver's "Query returned no rows".
- Memory content caps (120 characters per item through `add`, fixed per-store slot
  counts) are feature-store facts shared with the GUI; `memory add` warns on
  stderr when normalization truncates a longer input.
- `deps install` on Windows renders an already-present dependency exactly
  like a real install (output indistinguishable, no no-op signal in the lib
  result shape) — see the `deps` family row for the exact output and the
  `deps check` remedy.
- Session eviction side effects: any store-opening command across the
  `sessions` and `scheduled` families, the `code` family's
  store-opening commands (everything except `code permissions`/`code respond`,
  which refuse before any session-store access — a read like `code
  sessions list` looks read-only while it can evict), the `personas` family's
  session-touching lanes, and `projects move`/`rebind` — the store-rewriting
  half of that family; its `list`/`create`/`update`/`delete` open only the
  project store — boots the shared session store and runs its retention (see
  the family rows above). The same
  sweep also runs inside every command that boots the windowless product
  host — `voice postprocess`, `memory organize` — because the host's
  session-store boot is shared. `monitor status|snapshot` and the
  `knowledge remote *` reads do NOT: they run on a bare async host with no
  session-store boot, so no retention sweep can fire from a status command.
  The sweep reports on and evicts from BOTH
  budgets in one pass: unpinned GUI chat sessions above the 500-session chat
  cap and unpinned headless `agent run` sessions (`agentic_` ids) above their
  own 500-session cap. Separating the budgets means headless runs no longer
  CONSUME the chat budget (the point of #504's carve-out), but it does not
  make a headless save blind to the chat bucket: a `pinvou agent run`
  prepare-time save runs the same sweep and can evict the oldest unpinned
  GUI chat sessions when the chat bucket is over cap. The stderr warning
  covers the headless budget only — it carries the evicted headless-run
  count (no session ids); a chat-budget eviction by the same sweep is the
  chat budget's own enforcement and is deliberately not warned from the
  headless side — and it prints even
  when the run itself later fails, because the evicting save precedes the
  fault. The local `knowledge` lanes never boot it: `collections delete` does its job without the
  (provably empty) CLI-side mount sweep, and `knowledge mounts`/`mount`/
  `unmount` refuse before opening the store — precisely so an impossible
  command cannot evict sessions on its way to saying so. The remote/host
  lanes are in the same safe class: `remote probe`, `remote connections`,
  `remote collections`, `remote search`, and `host status` run on the bare
  async host (`run_bare_host` — no Tauri context, no session-store boot),
  so none of them can run the retention sweep.
- Two inherited upstream gaps this CLI mirrors byte-for-byte: the
  credential-component path refusal (`files ingest`, `artifacts read`/`write`,
  `feedback submit --attach/--body-file`, `agent run --attach`,
  `memory add --file`, `voice postprocess --text-file/--draft-file`,
  `personas create/update --file`) compares path
  components byte-exactly on unix,
  so on a case-insensitive filesystem (the macOS default, APFS) a component
  named `.SSH` or `ID_RSA` bypasses the check — the GUI's
  `check_sensitive_components` has the identical hole, so the fix must land
  upstream first; and the dingtalk vendor-output redactor matches
  `access_token` with an underscore only, so a camelCase `accessToken` value
  can survive into the redacted failure tail — a byte-identical mirror of the
  GUI's `safe_auth_log_line`, same upstream-first note.
- Round-41 review: the credential-redaction shape list shared by every
  CLI/vendor error tail was widened this PR (round-37 wave) to also cover
  GitHub tokens (`ghp_`/`gho_`/`ghs_`/`ghu_`/`ghr_`/`github_pat_`), GitLab
  `glpat-`, AWS key ids (`AKIA`/`ASIA`, shape-gated), Slack tokens
  (`xox[bpaesr]-`/`xapp-`), plus URL userinfo redaction for download errors
  (`redact_url_credentials_in_text`) — a GUI-shared behavior change (the
  desktop's error strings redact these shapes too).
- A `models`/`settings` write over an UNPARSEABLE `settings.json` replaces
  the file with a defaults-based document and exits 0 (the app-side
  settings store's load fallback, identical in the GUI's own save path —
  round-45 review: the sibling stores refuse writes over corrupt state;
  this one does not, so repair a corrupt `settings.json` before writing,
  and do not trust `settings get` right after a parse failure — it renders
  the defaults, not the user's lost values). Round-46 review correction:
  the `projects` store is the one sibling that ALSO fails open the same
  way (`[projects] load ... failed` on stderr, then an empty table), so a
  CLI `projects create/update/move/rebind` over a corrupt `projects.json`
  rewrites it from defaults-derived state — repair that file first too
  (round-46 review: the corrupt-store caveat now also lives in the
  `projects` row).
- A signal-killed native `connectors ensure-cli` install leaves
  `<name>-extract-<pid>` staging directories (each can hold up to the
  128 MiB member cap) and `.<name>.installing-<pid>` files behind — the
  interrupted process dies by re-raise without unwinding, so its cleanup
  closures never run. On unix the next ensure run sweeps entries whose
  pid is dead; Windows has no kill()-style liveness probe, so its debris
  remains until manually removed (round-45 review).
- macOS-only runtime branches of the CLI (ASR status lanes, vendored locks)
  are compile-checked by CI (`macos-cli-check`), and a filtered
  `cargo test` run with zero-match and executed-count guards executes the
  macOS-gated production alias-flag pin there (mirroring the Windows leg's
  `run_filtered` pattern; before that the leg was compile-only, and the
  gap — a macOS-gated test that compiled via the leg's `--all-targets`
  check but executed on no CI leg — was the round-16 follow-up review's
  finding, closed by the filtered-run step recorded in the PR
  description).
  Windows-gated CLI tests are the same case and DO execute: the `windows-rust-test` regression leg
  runs the `windows_batch_tests` BatBadBut hardening pin, the adapter-gaia
  Windows `FileIdentity` tests, the adapter-gaia Windows ACL privacy
  round-trip (round-43 review), and (round-44 review) benchmark-core's
  DPAPI fail-closed and Windows ACL parse pins — plus the app-side
  knowledge-probe, voice-shortcut, dependencies-platform, codex_acp
  platform and headless-bridge Windows filters — all with zero-match
  and executed-count guards (round-42 review: before this they compiled on
  no CI leg at all; round-32 review: the app-side filter loop grew the
  executed-count guard its pinvou-cli sibling already had, closing the
  ignored-only hole in the same class; the gate-policy suite covers the
  filter set, the routing `if`, and each executed-count guard copy
  individually (per-step pins plus a job-wide occurrence count), so a
  deleted filter, a skipped step, or a deleted/weakened guard copy fails
  CI).
  The rest of the CLI lib suite still executes on Linux only.

## Implementation map

- `pinvou-cli/crates/cli/src/<family>.rs` — one module per family
  (`parse`/`execute`, human+json rendering). Contract tests live in
  `crates/cli/tests/<family>_contract.rs` where present
  (artifacts/code/connectors/knowledge/memory/models/personas/plugins/projects/scheduled/sessions);
  the remaining families are covered by `misc_contract.rs`, `cli_contract.rs`
  (benchmark), the dispatch contract, and inline unit tests.
- `pinvou-cli/crates/cli/src/support.rs` — shared helpers (sandbox home,
  secret resolution, output rendering, `--yes` gating).
- Product capabilities are reused from the app crate (`pinvou3-tauri`, depended
  on as `pinvou3_lib` with `features = ["benchmark-hooks", "local-embed"]`):
  `features::sessions`, `features::knowledge`, `features::marketplace`,
  `features::personas`, `features::projects`, `features::codex_acp`, `features::code_checkpoints`,
  `features::memory`, `features::monitor`, `features::dependencies`,
  `features::feedback`, `features::files`, `platform::prefs`,
  `platform::credential_store` (plus `platform::connector_lock` for vendor-CLI
  resolution and integrity verification). `features::scheduled`
  and `features::connectors` are `pub(crate)` to the app crate and therefore
  mirrored at the store/protocol level with their deviations disclosed in the
  module headers; `features::voice` is `pub` (the CLI shares the GUI's
  transcript parser directly), with its remaining mirrors disclosed in the
  module header.
- Engine/model-backed paths boot through `features::assistant::product_runtime`
  (`run_windowless_host` / `run_agentic_task_headless`), the same windowless
  host the benchmark family uses.
