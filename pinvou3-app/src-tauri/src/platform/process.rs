use std::ffi::OsStr;
use std::io::Read as _;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

/// Hard ceiling for captured stdout/stderr per stream. A child (or a
/// descendant) writing past it gets its whole process tree terminated, so a
/// runaway writer can neither exhaust memory nor outlive the caller. This
/// is a memory bound, not a tunable: a consumer whose legitimate output can
/// outgrow it must not capture that output at all but redirect it to a file
/// it owns and read it from there (the checkpoint diff and change list go
/// through `git diff --output` for exactly this reason), because no bound
/// on bytes read back into memory can be made to cover an inventory whose
/// size the consumer's own admission rules do not bound.
const MAX_CAPTURE_BYTES: u64 = 4 * 1024 * 1024;
/// Appended by [`marked_capture_bytes`] when a stream was clipped to
/// [`MAX_CAPTURE_BYTES`], so a truncated capture is never mistaken for the
/// child's complete output. The success path carries it only for a clip;
/// a capture that could not be read back in full is an error there (see
/// [`deliver_captures`]) and degrades to the marker alone only inside
/// error-message detail.
const CAPTURE_TRUNCATED_MARKER: &[u8] = b"\n[pinvou: subprocess output truncated]\n";

/// Readback chunk for [`read_capture`]: large enough that any capture
/// past one block exercises the multi-chunk path the cursor pins rely on.
const CAPTURE_READ_CHUNK: usize = 64 * 1024;
/// The timeout anchor clause inside this module's fixed error prefix
/// (`{program} timed out after {n}s: {detail}`). The boundary consumers
/// that classify or cut these messages — connectors' `ProbeError::classify`,
/// the pkexec privileged-helper wrapper, and the 7z list precheck — must
/// match on this constant instead of a private literal, so a wording change
/// here fails their compile/refactor rather than silently unmatching at
/// runtime (the formats themselves are additionally pinned end-to-end by
/// the fixture tests on both sides).
pub(crate) const CAPTURE_TIMEOUT_ANCHOR: &str = " timed out after ";
/// The overflow anchor clause inside this module's fixed error prefix
/// (`{program} output exceeded {limit} bytes; ...`, where `limit` is the
/// call's capture bound). Same producer/consumer contract as
/// [`CAPTURE_TIMEOUT_ANCHOR`].
pub(crate) const CAPTURE_OVERFLOW_ANCHOR: &str = "output exceeded";
/// The spawn-failure clause this module's fixed error shape opens with
/// (`spawn {program} failed: {error}`). Same producer/consumer contract as
/// [`CAPTURE_TIMEOUT_ANCHOR`]: the pip lane classifies "python3 missing"
/// by this prefix (an unbounded or reworded spawn message would silently
/// reroute timeout kills into the missing-Python arm), so the prefix lives
/// here as a shared constant instead of a string literal on both sides.
pub(crate) const SPAWN_FAILURE_PREFIX: &str = "spawn ";

pub(crate) struct HiddenCommand;

impl HiddenCommand {
    #[allow(clippy::new_ret_no_self)]
    pub(crate) fn new<S: AsRef<OsStr>>(program: S) -> Command {
        let mut command = Command::new(program);
        hide_std_console(&mut command);
        command
    }
}

/// Strips `GIT_*` override variables (redirection/config-injection classes)
/// injected by the host environment. `GIT_DIR`/`GIT_WORK_TREE`/
/// `GIT_INDEX_FILE`/`GIT_OBJECT_DIRECTORY` exported by the launching shell
/// redirect the module's internal git operations to unrelated repositories,
/// indexes, or object stores; `GIT_CONFIG*` injection overrides the target
/// repository's own configuration; `GIT_CEILING_DIRECTORIES` and friends alter
/// repository discovery — these variables really exist when the GUI is
/// launched from a development shell. Features that spawn git internally
/// (code_checkpoints shadow repositories, codex_acp workspace branch/diff
/// operations) must call this before spawning.
///
/// **Must remove keys one by one from a fixed key list; do not iterate
/// `env::vars_os()` first and delete matches**: iterating `environ` while other
/// threads run `setenv`/`remove_var` concurrently can miss keys (glibc environ
/// mutation is not thread-safe); parallel tests have occasionally lost
/// isolation entirely this way (the 2026-09-12 flaky family). Once
/// `GIT_CONFIG_COUNT` is removed, git ignores the `GIT_CONFIG_KEY_n`/
/// `GIT_CONFIG_VALUE_n` numbered pairs, so they need no enumeration.
///
/// Non-redirection variables such as `GIT_AUTHOR_*`/`GIT_COMMITTER_*`/
/// `GIT_SSH*` are kept: operations on the user's real worktree should follow
/// the behavior of the user's own git; code_checkpoints shadow repositories
/// need stronger isolation (identity and global config pinned too) and should
/// use [`strip_all_git_env`] instead.
pub(crate) fn strip_git_override_env(command: &mut Command) {
    for key in GIT_OVERRIDE_KEYS {
        command.env_remove(key);
    }
}

/// Shadow-repository hardened variant of [`strip_git_override_env`]: also
/// removes identity/date variables. The shadow repository's commit identity is
/// provided explicitly via `-c` by the caller; `GIT_AUTHOR_*` exported by the
/// host shell must not leak into snapshot commits.
pub(crate) fn strip_all_git_env(command: &mut Command) {
    for key in GIT_OVERRIDE_KEYS.iter().copied().chain(GIT_IDENTITY_KEYS) {
        command.env_remove(key);
    }
}

/// Once `GIT_CONFIG_COUNT` is removed, the `GIT_CONFIG_KEY_n`/
/// `GIT_CONFIG_VALUE_n` numbered pairs become ineffective, so the numbered
/// keys need no enumeration.
///
/// `pub` so the same-repo `pinvou-cli` workspace lanes can import it through
/// the `features::codex_acp` facade re-export instead of mirroring the list
/// (a CLI-side mirror had already drifted by three keys); the GUI's own
/// callers keep using it through the crate-private strip_git_override_env.
pub const GIT_OVERRIDE_KEYS: [&str; 25] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    // GIT_TEMPLATE_DIR would seed a fresh `git init` of the shadow repo with
    // hook-carrying templates (pre-auto-gc runs under `gc --auto`).
    "GIT_TEMPLATE_DIR",
    // The pathspec-magic trio, stripped together for one reason: the secret
    // purge's pathspecs are `:(icase)*.pem`-shaped, so anything that changes
    // how default magic is interpreted can silently turn the purge into a
    // no-op. GIT_LITERAL_PATHSPECS=1 disables magic outright (the `:(icase)`
    // prefix is then matched as literal text); GIT_NOGLOB_PATHSPECS=1 makes
    // the default no-glob, so `*.pem` matches only a file literally named
    // `*.pem`. GIT_ICASE_PATHSPECS only broadens matching — the safe
    // direction — but goes with its siblings so the purge's matching rules
    // come from the command line rather than from whatever the host exported.
    "GIT_LITERAL_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    // GIT_EXTERNAL_DIFF replaces the diff driver with an arbitrary command.
    // `--no-ext-diff` closes it at the one diff call site, but the isolation
    // primitive must not depend on every future call site remembering a flag.
    "GIT_EXTERNAL_DIFF",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    // GIT_CONFIG_KEY_n / GIT_CONFIG_VALUE_n pairs are gated by
    // GIT_CONFIG_COUNT: removing COUNT disables the whole group. Key/value 0
    // is still removed to guard against extreme host injections that bypass
    // COUNT.
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
];

/// Published through the `features::codex_acp` facade for the same-repo
/// `pinvou-cli`'s commit lane: the CLI must strip the exact identity list the
/// GUI's commit lane strips, or an ambient `GIT_AUTHOR_*` could outrank the
/// `-c user.name=` the CLI passes (same drift-prevention as
/// `GIT_OVERRIDE_KEYS` above); behavior is unchanged.
pub const GIT_IDENTITY_KEYS: [&str; 6] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

/// `PYTHON*`/`PIP_*` redirection/config-injection variables for the pip lane's
/// child interpreters, stripped with the same doctrine as
/// [`GIT_OVERRIDE_KEYS`]: `PYTHONPATH`/`PYTHONUSERBASE`/`PYTHONHOME` exported
/// by the launching (development) shell redirect imports and the user-site
/// tree to unrelated code, `PYTHONSTARTUP`/`PYTHONINSPECT` alter interpreter
/// startup/REPL behavior, and `PIP_INDEX_URL`/`PIP_CONFIG_FILE`/
/// `PIP_REQUIRE_VIRTUALENV`/`PIP_TARGET` override which index the install
/// lane talks to, which config it honors, and where packages land — a probe
/// could be false-satisfied and the install redirected from the host shell's
/// environment. Deliberately a FIXED key list removed one by one via
/// `env_remove` (never iterate `env::vars_os()` and delete matches — see the
/// [`strip_git_override_env`] threading note). No `--isolated`/`-I` flag is
/// added here: the pip lane's children (`python3 -m pip install --user`)
/// legitimately need the user's site-packages, so isolation is env-stripping
/// only. (The wheel lane's interpreter children go further with
/// `-I -S -B` plus a pinned site-packages path; this lane at least strips the
/// redirection surface.)
pub const PYTHON_OVERRIDE_KEYS: [&str; 9] = [
    "PYTHONPATH",
    "PYTHONUSERBASE",
    "PYTHONSTARTUP",
    "PYTHONINSPECT",
    "PYTHONHOME",
    "PIP_INDEX_URL",
    "PIP_CONFIG_FILE",
    "PIP_REQUIRE_VIRTUALENV",
    "PIP_TARGET",
];

/// Strips the [`PYTHON_OVERRIDE_KEYS`] redirection variables from a child
/// command. Callers: the pip satisfied-probe and the pip install ladder (the
/// two ambient-`python3` children of the marketplace connectors lane).
pub(crate) fn strip_python_override_env(command: &mut Command) {
    for key in PYTHON_OVERRIDE_KEYS {
        command.env_remove(key);
    }
}

fn is_windows_command_script(executable: &Path) -> bool {
    executable
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

fn external_command_for(executable: &Path, windows: bool) -> Command {
    let executable = crate::platform::os::external_application_path(executable);
    if windows && is_windows_command_script(&executable) {
        let mut command = HiddenCommand::new("cmd");
        command.args(["/D", "/S", "/C"]).arg(executable);
        command
    } else {
        HiddenCommand::new(executable)
    }
}

/// 构造隐藏窗口的外部 CLI 命令。Windows npm 生成的 `.cmd` / `.bat` shim
/// 必须经 `cmd /D /S /C`，否则探测、登录或启动 Agent 时会被当成原生可执行文件。
/// Shared with the pinvou-cli kill tree (`support.rs` Windows arm) through
/// the targeted `platform::external_command` re-export — the `process`
/// module itself stays crate-private. The point of sharing is *resolution
/// parity*, not hardening: `external_application_path` only normalizes
/// `\\?\`/UNC spellings and returns a bare name like `taskkill` verbatim,
/// so a bare-name caller resolves exactly as it does for the GUI's own
/// `kill_pid_tree` (app dir → CWD → System32 → PATH). A caller that needs a
/// planted-`taskkill.exe`-in-CWD defense must resolve
/// `%SystemRoot%\System32\taskkill.exe` itself — this helper deliberately
/// does not invent a stricter PATH policy the GUI does not have.
///
/// The Windows `.cmd`/`.bat` branch keeps the manual `cmd /D /S /C` wrap
/// (unlike the CLI's own `build_command`, which delegates to std's hardened
/// batch quoting): these shims NEED the cmd interpretation to run at all
/// — an npm `.cmd` spawned directly is treated as a non-executable image —
/// and every current caller passes a fixed, first-party-resolved path with
/// no attacker-shaped argument material, so the BatBadBut argument-quoting
/// class the CLI pin guards against has no vector here. If a caller ever
/// forwards external arguments through this helper, route that caller
/// through `build_command`'s std delegation instead of extending the wrap.
pub fn external_command(executable: &Path) -> Command {
    external_command_for(executable, crate::platform::capabilities::is_windows())
}

fn external_tokio_command_for(executable: &Path, windows: bool) -> tokio::process::Command {
    let executable = crate::platform::os::external_application_path(executable);
    if windows && is_windows_command_script(&executable) {
        let mut command = HiddenTokioCommand::new("cmd");
        command.args(["/D", "/S", "/C"]).arg(executable);
        command
    } else {
        HiddenTokioCommand::new(executable)
    }
}

/// `external_command` 的 Tokio 版本。
pub(crate) fn external_tokio_command(executable: &Path) -> tokio::process::Command {
    external_tokio_command_for(executable, crate::platform::capabilities::is_windows())
}

/// Capture a subprocess without pipe deadlocks and enforce a wall-clock timeout.
///
/// stdout/stderr are captured into temporary files instead of pipes: a
/// completed child's output is returned in full even when a daemonized
/// descendant inherited the capture handles, and the wall-clock timeout
/// stays effective regardless of descendants (issue #536). Capture is
/// bounded: if either stream exceeds [`MAX_CAPTURE_BYTES`] while this call
/// is running, the whole process tree is terminated regardless of the
/// kill-tree flag, and the error carries the truncated output. The bound is
/// an in-call guarantee: a descendant that escapes the tree kill (e.g. it
/// called setsid) can keep writing to the unlinked capture file after this
/// call returns — the space is reclaimed when it exits, and the planned
/// Windows Job-Object follow-up closes that residual gap. A capture that
/// cannot be read back in full is an error, never partial `Output`.
pub(crate) fn output_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<Output, String> {
    std_process_group_leader(&mut command);
    output_with_timeout_inner(command, timeout, false, None)
}

/// Capture a subprocess with a wall-clock timeout and terminate its process tree
/// on timeout. Use this for helpers that can launch privileged descendants: killing
/// only the wrapper can otherwise leave the real operation running with inherited
/// stdout/stderr pipes after the caller has reported a timeout.
///
/// The capture bound documented on [`output_with_timeout`] applies here too.
pub(crate) fn output_with_timeout_and_kill_tree(
    mut command: Command,
    timeout: Duration,
) -> Result<Output, String> {
    std_process_group_leader(&mut command);
    output_with_timeout_inner(command, timeout, true, None)
}

/// Same kill-tree capture contract as [`output_with_timeout_and_kill_tree`], but
/// applies `sanitize` to the full combined output detail before head/tail
/// slicing so the 4000-char slice can never cut a secret in half and expose the
/// remainder. The 4 MiB capture clip itself ends on a line (or whitespace)
/// boundary — see [`read_capture`] — so the clip cannot split a URL/token either.
/// Other callers keep the unsanitized wrapper above.
pub(crate) fn output_with_timeout_and_kill_tree_sanitized(
    mut command: Command,
    timeout: Duration,
    sanitize: &dyn Fn(&str) -> String,
) -> Result<Output, String> {
    std_process_group_leader(&mut command);
    output_with_timeout_inner(command, timeout, true, Some(sanitize))
}

/// Whole-second timeout reported in the fixed error prefix. Round any
/// sub-second remainder UP so a 100 ms bound reports `1s` instead of `0s`,
/// and a fractionally-elapsed lane bound reports the announced whole second
/// (`1800s`, not `1799s`). The boundary consumers cut on the
/// `{n}s: {detail}` shape after [`CAPTURE_TIMEOUT_ANCHOR`], so this only
/// changes the numeric token.
fn timeout_display_secs(timeout: Duration) -> u64 {
    timeout
        .as_secs()
        .saturating_add(u64::from(timeout.subsec_nanos() > 0))
}

fn output_with_timeout_inner(
    mut command: Command,
    timeout: Duration,
    kill_tree_on_timeout: bool,
    sanitize: Option<&dyn Fn(&str) -> String>,
) -> Result<Output, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let limit = MAX_CAPTURE_BYTES;
    // Regular files cannot fill up and block the child the way a pipe can.
    // They also let a completed parent's output be read back without
    // waiting for a descendant that inherited the same handles to exit, so
    // the wall-clock timeout stays effective (issue #536).
    // Named captures are required for the readback below: every clone of
    // one capture handle — ours and every inherited stdout/stderr copy in
    // the child tree — shares a single file position (`dup`/`try_clone`
    // semantics on Unix, shared `CurrentByteOffset` on Windows), so the
    // launcher must read through a freshly opened handle with a position
    // of its own, which needs the file's name. A crash between spawn and
    // cleanup can leak the name; bounded, like the rest of the temp dir's
    // churn.
    let stdout_file = tempfile::NamedTempFile::new()
        .map_err(|error| format!("create {program} stdout capture failed: {error}"))?;
    let stderr_file = tempfile::NamedTempFile::new()
        .map_err(|error| format!("create {program} stderr capture failed: {error}"))?;
    let stdout_target = stdout_file
        .as_file()
        .try_clone()
        .map_err(|error| format!("clone {program} stdout capture failed: {error}"))?;
    let stderr_target = stderr_file
        .as_file()
        .try_clone()
        .map_err(|error| format!("clone {program} stderr capture failed: {error}"))?;
    // 与 `.output()` 的语义保持一致（stdin 显式接 null）：本模块的调用方全是
    // git/探测/转换类非交互命令，而 app 是无窗口 GUI 进程，继承来的 stdin 是
    // 坏句柄，CLI 读它会死等（同 `run_with_timeout` 注释记录过的安装器卡死）。
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_target))
        .stderr(Stdio::from(stderr_target));
    let mut child = command
        .spawn()
        .map_err(|error| format!("{SPAWN_FAILURE_PREFIX}{program} failed: {error}"))?;

    let started = Instant::now();
    let status = loop {
        // Check the capture bound before the exit poll so a runaway writer
        // is terminated mid-flight: with [`MAX_CAPTURE_BYTES`] crossed, the
        // whole tree is killed regardless of the kill-tree flag — an
        // overflowing writer never gets to outlive the caller. A
        // burst-then-exit writer can cross the cap only after it already
        // exited; the probe below sends that state down the same reaped-
        // root path as the post-exit re-check instead of a doomed tree
        // kill on a dead pid.
        if capture_limit_exceeded(stdout_file.as_file(), limit)
            || capture_limit_exceeded(stderr_file.as_file(), limit)
        {
            let root_reaped = matches!(child.try_wait(), Ok(Some(_)));
            let (tree_claim, kill_note) = overflow_kill_notes(root_reaped, child.id());
            let _ = child.kill();
            let reap_note = reap_note_suffix(reap_killed_child(&mut child, REAP_GRACE));
            let stdout = marked_capture_bytes(read_capture(&stdout_file, limit));
            let stderr = marked_capture_bytes(read_capture(&stderr_file, limit));
            let detail = subprocess_output_detail_with(&stdout, &stderr, sanitize);
            return Err(format!(
                "{program} {CAPTURE_OVERFLOW_ANCHOR} {limit} bytes{tree_claim}: {detail}{reap_note}{kill_note}"
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() <= timeout => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let kill_note = if kill_tree_on_timeout {
                    kill_note_suffix(kill_process_tree(child.id()))
                } else {
                    String::new()
                };
                let _ = child.kill();
                let reap_note = reap_note_suffix(reap_killed_child(&mut child, REAP_GRACE));
                let stdout = marked_capture_bytes(read_capture(&stdout_file, limit));
                let stderr = marked_capture_bytes(read_capture(&stderr_file, limit));
                let detail = subprocess_output_detail_with(&stdout, &stderr, sanitize);
                return Err(format!(
                    "{program}{CAPTURE_TIMEOUT_ANCHOR}{}s: {detail}{reap_note}{kill_note}",
                    timeout_display_secs(timeout)
                ));
            }
            Err(error) => {
                let kill_note = if kill_tree_on_timeout {
                    kill_note_suffix(kill_process_tree(child.id()))
                } else {
                    String::new()
                };
                let _ = child.kill();
                // The wait error itself is the caller's primary diagnostic,
                // so the captured output stays out of this message; kill and
                // reap failures are still folded in. Bounded reaping keeps
                // this path within its time budget too: capture lives in
                // temp files, so neither a child that refuses to die nor a
                // surviving descendant can extend this call (issue #536).
                let reap_note = reap_note_suffix(reap_killed_child(&mut child, REAP_GRACE));
                return Err(format!(
                    "{program} wait error: {error}{reap_note}{kill_note}"
                ));
            }
        }
    };

    // A fast writer can cross the limit and exit between the last size check
    // and `try_wait()`. Re-check after completion so overflow is never
    // reported as a silently truncated success.
    if capture_limit_exceeded(stdout_file.as_file(), limit)
        || capture_limit_exceeded(stderr_file.as_file(), limit)
    {
        let (tree_claim, kill_note) = overflow_kill_notes(true, child.id());
        let stdout = marked_capture_bytes(read_capture(&stdout_file, limit));
        let stderr = marked_capture_bytes(read_capture(&stderr_file, limit));
        let detail = subprocess_output_detail_with(&stdout, &stderr, sanitize);
        return Err(format!(
            "{program} {CAPTURE_OVERFLOW_ANCHOR} {limit} bytes{tree_claim}: {detail}{kill_note}"
        ));
    }

    match deliver_captures(&stdout_file, &stderr_file) {
        CaptureDelivery::Output { stdout, stderr } => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        CaptureDelivery::ReadbackFailed(error) => Err(format!(
            "{program} subprocess capture readback failed: {error}"
        )),
    }
}

/// Bounded temporary-file capture for a child whose stdout/stderr both need
/// concurrent draining without pipes. The child inherits duplicate handles to
/// these regular files, so it can neither block on a full pipe nor keep the
/// launcher waiting for EOF when a detached descendant inherits the handles;
/// readback opens a fresh handle (the same reopen invariant as
/// [`read_capture`]) and clips to the caller's byte bound.
pub(crate) struct TempOutputCapture {
    stdout: tempfile::NamedTempFile,
    stderr: tempfile::NamedTempFile,
}

impl TempOutputCapture {
    pub(crate) fn create() -> std::io::Result<Self> {
        Ok(Self {
            stdout: tempfile::NamedTempFile::new()?,
            stderr: tempfile::NamedTempFile::new()?,
        })
    }

    /// Wires a command's stdout/stderr to fresh clones of the capture files.
    /// The caller keeps owning stdin and the spawn.
    pub(crate) fn wire(&self, command: &mut Command) -> std::io::Result<()> {
        let stdout = self.stdout.as_file().try_clone()?;
        let stderr = self.stderr.as_file().try_clone()?;
        command.stdout(Stdio::from(stdout));
        command.stderr(Stdio::from(stderr));
        Ok(())
    }

    pub(crate) fn exceeded(&self, limit: u64) -> bool {
        capture_limit_exceeded(self.stdout.as_file(), limit)
            || capture_limit_exceeded(self.stderr.as_file(), limit)
    }

    /// Reads both captures back, each clipped to `limit` bytes and decoded
    /// lossily as UTF-8. A capture that cannot be reopened is an error.
    pub(crate) fn read_text(&self, limit: u64) -> std::io::Result<(String, String)> {
        let read = |file: &tempfile::NamedTempFile| -> std::io::Result<String> {
            match read_capture(file, limit) {
                CaptureReadback::Complete(bytes) | CaptureReadback::Clipped(bytes) => {
                    Ok(String::from_utf8_lossy(&bytes).into_owned())
                }
                CaptureReadback::Failed(error) => Err(error),
            }
        };
        Ok((read(&self.stdout)?, read(&self.stderr)?))
    }
}

/// Termination claim and kill note for an overflow error. `root_reaped`
/// tells whether the root process was already observed exited — both
/// overflow sites can reach that state (the poll-loop check via a
/// burst-then-exit writer, the post-exit re-check always).
///
/// On Unix the group kill stays meaningful either way — the pgid survives
/// while any descendant holds it, and ESRCH (nothing left in the group)
/// counts as success per `kill_process_tree` — so the unconditional
/// request is always made and its outcome reported. On Windows
/// `taskkill /T` walks live parent→child links from the root pid: with
/// the root reaped the walk cannot reach any descendant, the request
/// cannot succeed and is not made — an overflowing-and-exited writer is
/// an ordinary case, so neither a termination claim nor a vacuous
/// "process not found" failure clause is reported (both were observed on
/// the Windows CI run of the fast-writer fixture before the probe).
/// Surviving descendants in that state are what the planned kernel
/// Job-Object follow-up owns.
#[cfg(not(windows))]
fn overflow_kill_notes(root_reaped: bool, pid: u32) -> (String, String) {
    let _ = root_reaped;
    (
        String::from("; subprocess tree termination requested"),
        kill_note_suffix(kill_process_tree(pid)),
    )
}

#[cfg(windows)]
fn overflow_kill_notes(root_reaped: bool, pid: u32) -> (String, String) {
    if root_reaped {
        return (String::new(), String::new());
    }
    (
        String::from("; subprocess tree termination requested"),
        kill_note_suffix(kill_process_tree(pid)),
    )
}

/// How long to keep reaping a child after a termination request. A
/// successful `kill()` does not force a prompt exit: a process stuck in
/// uninterruptible kernel sleep (Unix D state) never observes SIGKILL, so
/// a blocking `wait()` could hang the caller past its own timeout budget.
/// Bounded reaping trades that unbounded hang for a bounded, reported
/// leak.
pub const REAP_GRACE: Duration = Duration::from_secs(2);

/// Outcome of [`reap_killed_child`].
pub enum Reap {
    /// Child exited and was reaped.
    Reaped,
    /// Grace elapsed without an observed exit; the child may linger.
    Abandoned,
    /// Waiting for the child errored; the reap is not established.
    Failed(std::io::Error),
}

/// Reap a killed child, bounded by `grace`. Waits via `wait_timeout`
/// instead of a blocking `wait()` so the caller keeps its timeout
/// guarantee even when the child cannot exit promptly, and returns the
/// outcome instead of swallowing wait errors. The child does not have to
/// have accepted the kill for this to stay bounded: at most `grace` is
/// spent even on a still-live child. Note that `wait_timeout` silently
/// takes and drops a piped stdin, closing it; callers that feed the
/// child a pipe must not rely on the handle surviving the reap.
pub fn reap_killed_child(child: &mut Child, grace: Duration) -> Reap {
    match child.wait_timeout(grace) {
        Ok(Some(_)) => Reap::Reaped,
        Ok(None) => Reap::Abandoned,
        Err(error) => Reap::Failed(error),
    }
}

/// Renders a reap outcome as an error-message suffix; an empty string when
/// the child was reaped cleanly.
fn reap_note_suffix(reap: Reap) -> String {
    match reap {
        Reap::Reaped => String::new(),
        Reap::Abandoned => {
            String::from("; termination requested but the child has not exited; it may linger")
        }
        Reap::Failed(error) => format!("; reaping the child failed: {error}"),
    }
}

/// Renders a failed tree-kill request as an error-message suffix; an empty
/// string when the request succeeded. A failed request must reach the
/// caller's error message: the termination note would otherwise claim a
/// tree termination that did not happen (the Windows taskkill helper can
/// overrun its own budget and give up).
fn kill_note_suffix(result: std::io::Result<()>) -> String {
    result
        .err()
        .map(|error| format!("; kill tree request failed: {error}"))
        .unwrap_or_default()
}

/// Grace budget shared by both pipe-drain collectors when a descendant keeps
/// the pipes open past the child's exit. The deadline is one budget for the
/// pair, not one per stream.
pub const DRAIN_GRACE: Duration = Duration::from_secs(5);

/// The shared bounded pipe drain, stated once: KEEP the first `cap + 1`
/// bytes of one stream, but keep reading — and DISCARDING — everything past
/// the cap until true EOF, and report the total bytes seen. Draining past
/// the cap is the load-bearing half of the invariant: a `take(cap)` that
/// simply stops reading leaves the write end full, so a child that
/// outproduces the cap blocks in `write()` forever instead of finishing.
/// The keep window is `cap + 1` (not `cap`) so a caller can hold one byte
/// past its reporting cap, and `total` is the truncation signal
/// (`total > cap` means the stream was cut). A missing pipe (`None` — the
/// child died before the fd could be taken) drains to an empty buffer.
pub fn drain_capped_to_eof<R: std::io::Read>(pipe: Option<R>, cap: u64) -> (Vec<u8>, u64) {
    let mut pipe = match pipe {
        Some(pipe) => pipe,
        None => return (Vec::new(), 0),
    };
    let mut kept = Vec::new();
    let mut total: u64 = 0;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if (kept.len() as u64) <= cap {
                    // Saturate so a u64::MAX cap ("unbounded") neither panics
                    // in debug nor wraps the keep window to zero in release.
                    let remaining =
                        cap.saturating_add(1).saturating_sub(kept.len() as u64) as usize;
                    kept.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
            // A signal arriving before any byte is retryable, not an end of
            // stream — treating it as EOF ended the drain early, truncated the
            // capture and under-reported `total` while the child was still
            // writing.
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            // A non-EINTR read error is indistinguishable from EOF here —
            // `Read` reports both through `Err`, and this loop has no error
            // channel, so the error keeps the break-with-current-semantics and
            // the child may then block in `write(2)` on a full pipe. The
            // window is narrow: the spawned children run under SA_RESTART on
            // the targets we support, so a signal usually retries the read
            // in-kernel and this arm only sees genuine stream errors.
            Err(_) => break,
        }
    }
    (kept, total)
}

/// Drains one pipe as lossy UTF-8, keeping at most `cap` bytes while still
/// reading to EOF (see [`drain_capped_to_eof`]). The keep window's extra probe
/// byte is trimmed to the documented cap before decoding.
pub fn drain_capped_text<R: std::io::Read>(pipe: Option<R>, cap: u64) -> String {
    let (mut kept, _) = drain_capped_to_eof(pipe, cap);
    kept.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
    String::from_utf8_lossy(&kept).into_owned()
}

/// Spawns one capped drain thread per child pipe. The receivers are
/// collected through [`collect_capped_drains`].
pub fn spawn_capped_drains(
    child: &mut Child,
    cap: u64,
) -> (
    std::sync::mpsc::Receiver<String>,
    std::sync::mpsc::Receiver<String>,
) {
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = stdout_tx.send(drain_capped_text(stdout_pipe, cap));
    });
    std::thread::spawn(move || {
        let _ = stderr_tx.send(drain_capped_text(stderr_pipe, cap));
    });
    (stdout_rx, stderr_rx)
}

fn recv_drain_until(rx: std::sync::mpsc::Receiver<String>, deadline: Instant) -> String {
    match rx.try_recv() {
        Ok(text) => return text,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => return String::new(),
        Err(std::sync::mpsc::TryRecvError::Empty) => {}
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return String::new();
    }
    rx.recv_timeout(remaining).unwrap_or_default()
}

/// Collects both capped drains through ONE shared `grace` deadline (~`grace`
/// total, not per stream). A stream that already sent its result is taken
/// even after the deadline expires, so a straggler on the other pipe cannot
/// discard a completed capture.
pub fn collect_capped_drains(
    stdout_rx: std::sync::mpsc::Receiver<String>,
    stderr_rx: std::sync::mpsc::Receiver<String>,
    grace: Duration,
) -> (String, String) {
    let deadline = Instant::now() + grace;
    let stdout = recv_drain_until(stdout_rx, deadline);
    let stderr = recv_drain_until(stderr_rx, deadline);
    (stdout, stderr)
}

/// True once the capture file has grown past `limit`. The child's own file
/// offset is irrelevant: the file length is observed, so the check works
/// while the child is running and after it exited.
fn capture_limit_exceeded(file: &std::fs::File, limit: u64) -> bool {
    file.metadata().is_ok_and(|metadata| metadata.len() > limit)
}

/// Outcome of reading a capture file back.
#[derive(Debug)]
enum CaptureReadback {
    /// The whole capture, at most `limit` bytes.
    Complete(Vec<u8>),
    /// The capture grew past `limit`; these are its first `limit` bytes.
    Clipped(Vec<u8>),
    /// The capture could not be read back in full. Carried as the error,
    /// never as bytes: whatever was read is not the child's output, and a
    /// consumer parsing it as such would report partial content as the
    /// whole (an empty change list for a capture that failed to reopen).
    Failed(std::io::Error),
}

/// Read a capture file back, clipped to `limit`. The extra probe byte
/// distinguishes "exactly at the limit" from "clipped". A clipped capture is
/// cut back to its last newline (or last ASCII whitespace, or empty if neither
/// exists) so the clip never leaves a partial line: sanitization/redaction runs
/// after readback on the clipped bytes, and a secret cut before its `@host` or
/// suffix would otherwise retain a redaction-invisible prefix. Dropping the
/// partial line also keeps success-path line parsers from consuming a torn
/// trailing record.
///
/// The readback opens a fresh handle instead of using the capture handle:
/// every clone of one capture handle — ours and every inherited
/// stdout/stderr copy in the child tree — shares a single file position
/// (`dup`/`try_clone` on Unix, duplicated handles on Windows), so reading
/// through it would move the writers' position: backward at the first
/// read, or forward to a mid-file frontier after a chunk lands. A
/// surviving descendant's next write would then overwrite captured or
/// still-unread bytes below the cap with every step succeeding and no
/// truncation marker. A freshly opened handle has a position of its own
/// on both platforms (new open file description / new file object), so
/// writers keep appending and the capture stays an append log (pinned by
/// [`read_capture_never_rewinds_the_shared_writer_cursor`] and
/// [`read_capture_writer_writes_append_across_readback_blocks`]).
fn read_capture(capture: &tempfile::NamedTempFile, limit: u64) -> CaptureReadback {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; CAPTURE_READ_CHUNK];
    let mut readback = match std::fs::File::open(capture.path()) {
        Ok(readback) => readback,
        Err(error) => return CaptureReadback::Failed(error),
    };
    // One chunk past the limit is enough to classify the capture: anything
    // beyond it is clipped below anyway.
    while buffer.len() as u64 <= limit {
        match readback.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(error) => return CaptureReadback::Failed(error),
        }
    }
    if buffer.len() as u64 > limit {
        buffer.truncate(limit as usize);
        trim_clipped_capture_to_boundary(&mut buffer);
        return CaptureReadback::Clipped(buffer);
    }
    CaptureReadback::Complete(buffer)
}

/// Drops a clipped capture's trailing partial line so post-readback sanitization
/// cannot see a secret's retained prefix without its closing delimiter. Falls
/// back to the last ASCII whitespace boundary when there is no newline, and
/// clears the capture when the retained prefix has neither (a single 4 MiB
/// token has no safe prefix to keep; the truncation marker still reports it).
fn trim_clipped_capture_to_boundary(buffer: &mut Vec<u8>) {
    if let Some(position) = buffer.iter().rposition(|byte| *byte == b'\n') {
        buffer.truncate(position + 1);
        return;
    }
    if let Some(position) = buffer.iter().rposition(|byte| byte.is_ascii_whitespace()) {
        buffer.truncate(position + 1);
        return;
    }
    buffer.clear();
}

/// The capture as bytes for the error-message detail and the success-path
/// delivery: a clipped capture carries [`CAPTURE_TRUNCATED_MARKER`], and a
/// capture that could not be read back in full degrades to the marker alone
/// — on an error path the message is already the failure, so the detail
/// stays best-effort (the success path never gets here with a failed
/// readback, see [`deliver_captures`]).
fn marked_capture_bytes(readback: CaptureReadback) -> Vec<u8> {
    match readback {
        CaptureReadback::Complete(bytes) => bytes,
        CaptureReadback::Clipped(mut bytes) => {
            bytes.extend_from_slice(CAPTURE_TRUNCATED_MARKER);
            bytes
        }
        CaptureReadback::Failed(_) => CAPTURE_TRUNCATED_MARKER.to_vec(),
    }
}

/// How a completed child's two captures reach the caller; see
/// [`deliver_captures`].
enum CaptureDelivery {
    Output {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// A capture could not be read back in full.
    ReadbackFailed(std::io::Error),
}

/// Success-path delivery of the two captures. A capture that cannot be read
/// back in full is a failure, never bytes: the caller parses `Output` as the
/// child's complete output, and a marker in place of content is dropped by
/// a line parser as noise (a list read from a capture that failed to reopen
/// would come back empty and be reported as "no changes"). A clipped
/// capture (a write landing between the post-exit re-check and the read) is
/// delivered marked, as the boundary consumers expect.
fn deliver_captures(
    stdout_file: &tempfile::NamedTempFile,
    stderr_file: &tempfile::NamedTempFile,
) -> CaptureDelivery {
    let stdout = read_capture(stdout_file, MAX_CAPTURE_BYTES);
    let stderr = read_capture(stderr_file, MAX_CAPTURE_BYTES);
    match (stdout, stderr) {
        (CaptureReadback::Failed(error), _) | (_, CaptureReadback::Failed(error)) => {
            CaptureDelivery::ReadbackFailed(error)
        }
        (stdout, stderr) => CaptureDelivery::Output {
            stdout: marked_capture_bytes(stdout),
            stderr: marked_capture_bytes(stderr),
        },
    }
}

/// Condenses a captured stdout/stderr pair into an error-message excerpt:
/// whichever stream has content, both when both do, capped at 4000 chars so
/// a flooding child cannot turn the error itself into a memory hog. Oversized
/// details keep both the head (early failure context) and the tail (the final
/// error lines pip's failure-tail extractor reads) with a middle omission marker.
#[cfg(test)]
fn subprocess_output_detail(stdout: &[u8], stderr: &[u8]) -> String {
    subprocess_output_detail_with(stdout, stderr, None)
}

fn subprocess_output_detail_with(
    stdout: &[u8],
    stderr: &[u8],
    sanitize: Option<&dyn Fn(&str) -> String>,
) -> String {
    const MAX_DETAIL_CHARS: usize = 4000;
    const HEAD_DETAIL_CHARS: usize = 1500;
    const TAIL_DETAIL_CHARS: usize = 2400;

    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    // stderr comes last so its final error lines occupy the retained tail window.
    let detail = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => "no subprocess output".to_string(),
        (true, false) => stderr.to_string(),
        (false, true) => stdout.to_string(),
        (false, false) => format!("stdout:\n{stdout}\nstderr:\n{stderr}"),
    };
    let detail = match sanitize {
        Some(sanitize) => sanitize(&detail),
        None => detail,
    };
    let total_chars = detail.chars().count();
    if total_chars <= MAX_DETAIL_CHARS {
        return detail;
    }
    // HEAD + TAIL leave 100 chars for the marker (at most 47 chars for any usize).
    let omitted = total_chars - HEAD_DETAIL_CHARS - TAIL_DETAIL_CHARS;
    let marker = format!("\n…(middle {omitted} chars omitted)…\n");
    let mut excerpt: String = detail.chars().take(HEAD_DETAIL_CHARS).collect();
    excerpt.push_str(&marker);
    excerpt.extend(detail.chars().skip(total_chars - TAIL_DETAIL_CHARS));
    excerpt
}

/// 构造执行远程安装脚本的异步子进程命令：Windows 用 PowerShell
/// `irm <url> | iex`，其他平台用 `sh -c "curl -fsSL <url> | bash"`。
pub(crate) fn install_script_command(unix_url: &str, windows_url: &str) -> tokio::process::Command {
    if crate::platform::capabilities::is_windows() {
        let mut command = HiddenTokioCommand::new("powershell");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            // 先下载校验内容再执行：claude.ai 等官方站点会对非浏览器客户端
            // 间歇返回 Cloudflare 验证页（HTML/JS），直接 iex 会变成莫名其妙的
            // 解析错误且 stderr 为空；校验到 HTML 就给出可操作的中文错误。
            // 注意不能匹配任意 `<` 开头：kimi 官方脚本第一行是 `<#`（PowerShell
            // 块注释），`^\s*<` 会把它误判成验证页导致 kimi 永远装不上（实测）。
            // 只匹配真实 HTML 文档特征（Cloudflare 页以 <!DOCTYPE html> 开头）。
            .arg(format!(
                "$s = irm {windows_url}; if ($s -match '^\\s*<(html|!doctype|head|body|script)') {{ throw '官方站点返回了验证页而非安装脚本（可能是网络拦截或频控），请稍后重试' }}; iex $s"
            ));
        // Windows 开发机常见 PATH 顺序：Git for Windows 的 usr/bin 排在 System32
        // 前面，官方安装脚本调 tar 会命中 MSYS tar——盘符路径（C:\...）被当成
        // 「远程主机:路径」语法而失败（实测报错 Cannot execute remote shell）。
        // 把 System32 提到 PATH 最前，保证脚本拿到 Windows 原生工具。
        let system32 = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
            .join("System32");
        let mut sanitized_path = system32.into_os_string();
        if let Some(existing) = std::env::var_os("PATH") {
            sanitized_path.push(";");
            sanitized_path.push(existing);
        }
        command.env("PATH", sanitized_path);
        command
    } else {
        let mut command = HiddenTokioCommand::new("sh");
        command
            .arg("-c")
            .arg(format!("curl -fsSL {unix_url} | bash"));
        // Unix 上把安装进程放进**独立进程组**（组长 pid = 子进程 pid）：取消时
        // 按组杀（kill -9 -pgid）才能真正终止 curl | bash 派生的子进程，否则
        // 子 shell 孤儿化继续安装（评审中危项）。tokio 的 process_group 是
        // inherent 方法，无需 import。
        #[cfg(unix)]
        {
            command.process_group(0);
        }
        command
    }
}

/// Unix 上把（tokio）命令设为独立进程组组长（组长 pid = 子进程 pid）：
/// 取消安装时按组杀（kill -9 -pgid）能连 curl | bash / npm 派生的子进程
/// 一起终止，不孤儿化（评审中危项）。Windows no-op（taskkill /T 已杀整树）。
pub(crate) fn tokio_process_group_leader(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        // tokio 的 process_group 是 inherent 方法，无需 import。
        command.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// `tokio_process_group_leader` 的 std 版本（spawn_blocking 场景，如 Homebrew）。
pub(crate) fn std_process_group_leader(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// 按 pid 杀进程树：Windows 用 taskkill 杀整棵树（脚本会再起子 shell，单杀
/// 父进程会留下继续运行的子进程）；其他平台按进程组杀（负 pid）——安装进程
/// 以 `process_group(0)` 独立成组，组杀连 curl | bash / npm 派生的子进程一起
/// 终止，不孤儿化（评审中危项）。
///
/// **严禁**在本 crate 任何位置直接或间接（如经 connector_cli_command 以 kill 为
/// 程序名）spawn 外部 kill 可执行文件执行组杀，后续模块开发一律
/// 使用本函数 / `kill_pid_tree`（内部直接走 kill(2)）。这是硬性规则并由
/// `scripts/architecture-guard.py` 强制：procps-ng 4.0.4 的参数解析会把
/// `kill -9 -<pgid>` 的合法负 pid 错当 `-1` 处理（向内核发起 kill(-1)，杀光
/// 当前用户全部进程——2026-09-04 本机桌面会话两次被整台带走，audit 取证
/// argv 正确而系统调用为 kill(-1)，实锤）。任何新平台的组杀实现同理必须
/// 直调系统调用，不得委托外部工具。
///
/// 进程组已不存在（ESRCH）视为成功——目标已死即目的达成，调用方无需为
/// 「取消时进程恰好已退出」记失败日志。
///
/// `pid <= 1` 或无法以正数收入 `i32` 的 pid 一律拒绝（`InvalidInput`）：
/// kill(2) 对 0 与 -1 有特殊语义（0 = 调用方所在整组，-1 = 当前用户全部
/// 进程），`as i32` 回绕出的负 pid 同理。边界在本函数自检，不依赖调用方
/// 审计。
pub fn kill_process_tree(pid: u32) -> std::io::Result<()> {
    if crate::platform::capabilities::is_windows() {
        // taskkill 自身也可能卡死（WMI/RPC 停摆）：它无界，本模块所有"有界"
        // 等待的超时路径都会汇入这里，等于把预算重新变成无界。给它 2s 预算
        // （与底座 hooks 执行器的同类兜底一致），超时杀掉 taskkill 自身并
        // 上报——目标树可能只被部分终止，但捕获输出已写入临时文件，残余
        // 孙进程无法再把调用方拖过截止时间。
        const WINDOWS_TASKKILL_TIMEOUT: Duration = Duration::from_secs(2);
        let mut taskkill = external_command(Path::new("taskkill"))
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            // The helper reads nothing and no one consumes its output:
            // wire all three standard streams to null so its output cannot
            // leak into the app's own stdio (a plain spawn would inherit
            // them), matching this module's non-interactive stdin-null
            // convention.
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let finished = match taskkill.wait_timeout(WINDOWS_TASKKILL_TIMEOUT) {
            Ok(finished) => finished,
            Err(error) => {
                return Err(std::io::Error::other(format!(
                    "taskkill for pid {pid} wait failed: {error}"
                )));
            }
        };
        let Some(status) = finished else {
            // The helper itself wedged past its budget: kill it and reap it
            // bounded by REAP_GRACE (the same doctrine as
            // `reap_killed_child`). A blocking `wait()` here would re-open
            // the unbounded hang the budget above exists to close, and a
            // failed kill request must reach the caller's error text instead
            // of being discarded.
            let kill_note = kill_note_suffix(taskkill.kill());
            let reap_note = match taskkill.wait_timeout(REAP_GRACE) {
                Ok(Some(_)) => String::new(),
                Ok(None) => String::from("; taskkill itself lingers past the reap grace"),
                Err(error) => format!("; reaping taskkill failed: {error}"),
            };
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("taskkill for pid {pid} exceeded the kill budget{kill_note}{reap_note}"),
            ));
        };
        // A failing taskkill must not be folded into a successful
        // termination claim: `taskkill /T` walks live parent→child links, so
        // once the root process is gone it cannot reach orphaned
        // descendants — a nonzero exit (typically "process not found") means
        // the tree kill did NOT happen, not that there was nothing to kill.
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            return Err(std::io::Error::other(format!(
                "taskkill for pid {pid} exited with status {code}; descendants of the exited process were not terminated"
            )));
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        let Some(group) = i32::try_from(pid).ok().filter(|group| *group > 1) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing user-wide process group kill for pid {pid}"),
            ));
        };
        // SAFETY: libc::kill is a direct kill(2) wrapper; no memory is touched.
        let sent = unsafe { libc::kill(-group, libc::SIGKILL) };
        if sent != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(error);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
    Ok(())
}

pub(crate) struct HiddenTokioCommand;

impl HiddenTokioCommand {
    #[allow(clippy::new_ret_no_self)]
    pub(crate) fn new<S: AsRef<OsStr>>(program: S) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(program);
        hide_tokio_console(&mut command);
        command
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn hide_std_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn hide_std_console(_command: &mut Command) {}

#[cfg(target_os = "windows")]
pub(crate) fn hide_tokio_console(command: &mut tokio::process::Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn hide_tokio_console(_command: &mut tokio::process::Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek as _, Write as _};

    /// reap_killed_child collects an exited child promptly instead of
    /// waiting out the grace deadline. Soft-skips when no `sleep` binary
    /// is on PATH (bare Windows hosts; windows-latest CI bash steps have
    /// Git Bash's `sleep.exe` on PATH, so the test runs for real there).
    #[test]
    fn reap_killed_child_reaps_exited_child() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let mut child = Command::new("sleep")
            .arg("0")
            .spawn()
            .expect("spawn sleep 0");
        let started = Instant::now();
        assert!(
            matches!(reap_killed_child(&mut child, REAP_GRACE), Reap::Reaped),
            "an exited child must be reaped successfully"
        );
        assert!(
            started.elapsed() < REAP_GRACE,
            "reaping an exited child must not wait out the grace deadline"
        );
    }

    /// r10 review: the pip lane classifies "python3 missing" by the
    /// spawn-failure prefix, so the error shape this module emits for a
    /// failed `Command::spawn` must keep opening with
    /// [`SPAWN_FAILURE_PREFIX`] — a reword here would silently reroute
    /// every spawn failure into the consumer's missing-Python arm. Runs
    /// the real helper against a nonexistent program; no process is
    /// spawned, so this is deterministic on every platform.
    #[test]
    fn spawn_failure_error_opens_with_the_shared_prefix() {
        let error = output_with_timeout_and_kill_tree(
            Command::new("pinvou3-nonexistent-program-for-spawn-prefix-pin"),
            Duration::from_secs(10),
        )
        .expect_err("a nonexistent program must fail to spawn");
        assert!(
            error.starts_with(SPAWN_FAILURE_PREFIX),
            "spawn-failure errors must open with SPAWN_FAILURE_PREFIX: {error:?}"
        );
    }

    /// The Abandoned branch is induced deterministically by a zero grace
    /// budget on a live child: no SIGKILL-surviving process is needed. Only
    /// the Failed branch is not inducible in-process (std caches the exit
    /// status, so a collected child can never report a wait error).
    #[test]
    fn reap_killed_child_abandons_a_live_child_on_zero_grace() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep 30");
        assert!(
            matches!(
                reap_killed_child(&mut child, Duration::ZERO),
                Reap::Abandoned
            ),
            "a live child with a zero grace budget must be abandoned"
        );
        // Clean up so the test leaves no zombie or stray sleeper behind.
        let _ = child.kill();
        assert!(
            matches!(reap_killed_child(&mut child, REAP_GRACE), Reap::Reaped),
            "cleanup kill must reap the child"
        );
    }

    /// The shared capped drain keeps at most `cap` bytes while consuming the
    /// rest of the stream to EOF, so a chatty child is neither buffered
    /// without bound nor blocked on a full pipe.
    #[test]
    fn drain_capped_text_keeps_the_cap_and_consumes_the_rest_of_the_stream() {
        struct Chatty {
            remaining: u64,
            consumed: std::sync::Arc<std::sync::atomic::AtomicU64>,
        }
        impl std::io::Read for Chatty {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining == 0 {
                    return Ok(0);
                }
                let take = (buf.len() as u64).min(self.remaining) as usize;
                buf[..take].fill(b'a');
                self.remaining -= take as u64;
                self.consumed
                    .fetch_add(take as u64, std::sync::atomic::Ordering::Relaxed);
                Ok(take)
            }
        }
        let consumed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let total = 10_000u64;
        let cap = 64u64;
        let drained = drain_capped_text(
            Some(Chatty {
                remaining: total,
                consumed: std::sync::Arc::clone(&consumed),
            }),
            cap,
        );
        assert_eq!(drained.len() as u64, cap, "kept bytes must stay capped");
        assert_eq!(
            consumed.load(std::sync::atomic::Ordering::Relaxed),
            total,
            "bytes past the cap must still be read and discarded to EOF"
        );
        assert_eq!(
            drain_capped_text(None::<std::io::Empty>, cap),
            "",
            "a missing pipe drains empty"
        );
    }

    /// The two drain receivers share ONE grace deadline: two blocked streams
    /// must cost about `grace` total, not `grace` each.
    #[test]
    fn collect_capped_drains_uses_one_shared_grace_deadline() {
        let (_stdout_tx, stdout_rx) = std::sync::mpsc::channel::<String>();
        let (_stderr_tx, stderr_rx) = std::sync::mpsc::channel::<String>();
        let grace = Duration::from_millis(500);
        let started = Instant::now();
        let (stdout, stderr) = collect_capped_drains(stdout_rx, stderr_rx, grace);
        let elapsed = started.elapsed();
        assert!(stdout.is_empty() && stderr.is_empty());
        assert!(
            elapsed >= Duration::from_millis(350),
            "collection must wait out the grace deadline (took {elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_millis(1000),
            "both streams must share one deadline, not pay grace sequentially (took {elapsed:?})"
        );
    }

    /// A completed stream is collected even when the other pipe stalls until
    /// the shared deadline expires.
    #[test]
    fn collect_capped_drains_keeps_a_completed_stream_when_the_other_stalls() {
        let (_stdout_tx, stdout_rx) = std::sync::mpsc::channel::<String>();
        let (stderr_tx, stderr_rx) = std::sync::mpsc::channel::<String>();
        stderr_tx.send("stderr text".to_string()).unwrap();
        let started = Instant::now();
        let (stdout, stderr) =
            collect_capped_drains(stdout_rx, stderr_rx, Duration::from_millis(150));
        assert!(stdout.is_empty());
        assert_eq!(stderr, "stderr text");
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(stderr_tx);
    }

    const OUTPUT_FIXTURE_ENV: &str = "PINVOU_PROCESS_OUTPUT_FIXTURE";
    const OUTPUT_FIXTURE_MARKER_ENV: &str = "PINVOU_PROCESS_OUTPUT_FIXTURE_MARKER";
    const OUTPUT_FIXTURE_TEST: &str = "platform::process::tests::command_output_fixture";
    const DESCENDANT_STARTUP_HANDSHAKE: Duration = Duration::from_secs(20);
    static PROCESS_FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Serializes the tests that re-exec this test binary as a fixture so
    /// their marker files and CPU-heavy copies never interleave. This lock
    /// deliberately does NOT compose with the kill-tree test's `ENV_LOCK`:
    /// the fixture copies resolve only `current_exe()` (an absolute path)
    /// and touch only marker files, so a concurrently mutated `PATH` cannot
    /// affect them and no shared lock is needed.
    fn lock_process_fixture() -> std::sync::MutexGuard<'static, ()> {
        PROCESS_FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn output_fixture_command(mode: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", OUTPUT_FIXTURE_TEST, "--nocapture"])
            .env(OUTPUT_FIXTURE_ENV, mode);
        command
    }

    fn fixture_marker(extension: &str) -> Option<std::path::PathBuf> {
        std::env::var_os(OUTPUT_FIXTURE_MARKER_ENV)
            .map(std::path::PathBuf::from)
            .map(|path| path.with_extension(extension))
    }

    fn wait_for_fixture_marker(extension: &str, timeout: Duration) -> bool {
        let Some(marker) = fixture_marker(extension) else {
            return false;
        };
        let started = Instant::now();
        while !marker.exists() && started.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(25));
        }
        marker.exists()
    }

    /// Spawns a long-lived descendant copy with inherited capture handles
    /// and waits for its running marker. Shared by the retention
    /// ("descendant") and tree-kill ("overflow_tree") modes and by the
    /// writing-descendant launcher fixture.
    fn spawn_descendant_and_wait_for_running_marker(mode: &str) {
        let mut descendant = output_fixture_command(mode);
        descendant.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;

            // Give the successful descendant an independent console
            // lifecycle so this fixture models a real helper that outlives
            // its completed launcher while retaining the launcher's capture
            // handles.
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            descendant.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        let _child = descendant.spawn().unwrap();
        assert!(wait_for_fixture_marker(
            "running",
            DESCENDANT_STARTUP_HANDSHAKE
        ));
    }

    /// Re-exec fixture for the capture tests: with OUTPUT_FIXTURE_ENV set,
    /// this same test binary runs a scripted mode instead of the normal
    /// test pass — writing real output volumes to whatever its stdout/stderr
    /// are wired to, spawning descendants that outlive their launcher, and
    /// exiting on cue. A no-op when the variable is unset (the normal
    /// `cargo test` invocation, which is why this test is harmless to run).
    #[test]
    fn command_output_fixture() {
        match std::env::var(OUTPUT_FIXTURE_ENV).as_deref() {
            Ok("flood") => {
                let payload = vec![b'x'; 256 * 1024];
                std::io::stdout().write_all(&payload).unwrap();
                std::io::stderr().write_all(&payload).unwrap();
            }
            Ok("overflow") => {
                let payload = vec![b'x'; 64 * 1024];
                loop {
                    std::io::stdout().write_all(&payload).unwrap();
                    std::io::stderr().write_all(&payload).unwrap();
                }
            }
            Ok("overflow_exit") => {
                // Writes past the capture limit in one burst and exits
                // cleanly. Whether the in-flight check or the post-exit
                // re-check fires depends on scheduling; the pinned contract
                // is the caller-visible one: an overflow is an error, never
                // a silently truncated success.
                let payload = vec![b'x'; MAX_CAPTURE_BYTES as usize + 64 * 1024];
                std::io::stdout().write_all(&payload).unwrap();
                std::io::stderr().write_all(&payload).unwrap();
            }
            Ok("descendant") => {
                spawn_descendant_and_wait_for_running_marker("descendant_success");
                println!("descendant-started");
            }
            Ok("writer_descendant") => {
                // Like `descendant_success`, but it WRITES to the inherited
                // capture handles for its whole lifetime, concurrent with
                // the launcher's own output and the parent's readback.
                if let Some(pid) = fixture_marker("pid") {
                    std::fs::write(pid, std::process::id().to_string()).unwrap();
                }
                if let Some(running) = fixture_marker("running") {
                    std::fs::write(running, b"running").unwrap();
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    let mut stdout = std::io::stdout().lock();
                    let _ = stdout.write_all(b"late-write\n");
                    let _ = stdout.flush();
                    drop(stdout);
                    std::thread::sleep(Duration::from_millis(100));
                }
                if let Some(finished) = fixture_marker("finished") {
                    std::fs::write(finished, b"finished").unwrap();
                }
            }
            Ok("writer_launcher") => {
                spawn_descendant_and_wait_for_running_marker("writer_descendant");
                println!("parent-output");
            }
            Ok("overflow_tree") => {
                // Overflow while a live descendant holds the inherited
                // capture handles: the whole group must die with the
                // launcher, so the tree-kill tests can pin actual
                // descendant death instead of just the error text. The
                // descendant records its pid in the pid marker before
                // raising the running marker.
                spawn_descendant_and_wait_for_running_marker("descendant_success");
                let payload = vec![b'x'; 64 * 1024];
                loop {
                    std::io::stdout().write_all(&payload).unwrap();
                }
            }
            Ok("descendant_success") => {
                if let Some(pid) = fixture_marker("pid") {
                    std::fs::write(pid, std::process::id().to_string()).unwrap();
                }
                if let Some(running) = fixture_marker("running") {
                    std::fs::write(running, b"running").unwrap();
                }
                // Outlive the launcher so its capture handles are held by a
                // live process when the launcher's output is read back.
                std::thread::sleep(Duration::from_secs(5));
                if let Some(finished) = fixture_marker("finished") {
                    std::fs::write(finished, b"finished").unwrap();
                }
            }
            _ => {}
        }
    }

    #[test]
    fn git_override_keys_cover_redirection_and_config_injection_without_identity() {
        // Redirection and config-injection keys must be on the strip list.
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_GRAFT_FILE",
            "GIT_SHALLOW_FILE",
            "GIT_REPLACE_REF_BASE",
            "GIT_NAMESPACE",
            "GIT_CEILING_DIRECTORIES",
            "GIT_DISCOVERY_ACROSS_FILESYSTEM",
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            // Named explicitly so removing one goes red here. The sibling
            // test iterates GIT_OVERRIDE_KEYS itself and is therefore
            // tautological; only the array length would otherwise object, and
            // it objects to every edit equally.
            "GIT_TEMPLATE_DIR",
            "GIT_LITERAL_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
            "GIT_EXTERNAL_DIFF",
        ] {
            assert!(
                GIT_OVERRIDE_KEYS.contains(&key),
                "override keys must cover {key}"
            );
        }
        // Identity, transport, and terminal-behavior variables are not on the
        // subset list: operations on the user's real worktree follow the
        // behavior of the user's own git (the shadow-repository hardened list
        // covers identity separately).
        for key in [
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_DATE",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GIT_TERMINAL_PROMPT",
            "GIT_EDITOR",
            "GIT_PAGER",
            "GIT_TRACE",
            "HOME",
            "GITHUB_TOKEN",
        ] {
            assert!(
                !GIT_OVERRIDE_KEYS.contains(&key),
                "override keys must not contain {key}"
            );
        }
        // Shadow-repository hardened list = subset list + identity keys, and
        // the identity keys must actually take effect in the hardened list.
        let strengthened: std::collections::BTreeSet<&str> = GIT_OVERRIDE_KEYS
            .iter()
            .copied()
            .chain(GIT_IDENTITY_KEYS)
            .collect();
        for key in GIT_IDENTITY_KEYS {
            assert!(strengthened.contains(key), "full strip must cover {key}");
        }
        assert!(!GIT_OVERRIDE_KEYS.contains(&"GIT_AUTHOR_NAME"));
    }

    /// The strip helpers must translate the key lists into explicit
    /// `env_remove` entries on the Command (observable via `get_envs`); the
    /// code_checkpoints test only spot-checks representatives, so the full
    /// list coverage lives here, next to the lists themselves.
    #[test]
    fn strip_git_env_helpers_remove_every_listed_key() {
        let removed_entries = |command: &std::process::Command| -> Vec<std::ffi::OsString> {
            command
                .get_envs()
                .filter_map(|(name, value)| value.is_none().then(|| name.to_os_string()))
                .collect()
        };

        let mut hardened = std::process::Command::new("git");
        strip_all_git_env(&mut hardened);
        let removed = removed_entries(&hardened);
        for key in GIT_OVERRIDE_KEYS.iter().copied().chain(GIT_IDENTITY_KEYS) {
            assert!(
                removed.iter().any(|entry| entry == key),
                "strip_all_git_env must env_remove {key}"
            );
        }

        let mut soft = std::process::Command::new("git");
        strip_git_override_env(&mut soft);
        let removed = removed_entries(&soft);
        for key in GIT_OVERRIDE_KEYS {
            assert!(
                removed.iter().any(|entry| entry == key),
                "strip_git_override_env must env_remove {key}"
            );
        }
        for key in GIT_IDENTITY_KEYS {
            assert!(
                !soft
                    .get_envs()
                    .any(|(name, _)| name == std::ffi::OsStr::new(key)),
                "strip_git_override_env must not touch identity key {key}"
            );
        }
    }

    /// The pip lane's env isolation must translate [`PYTHON_OVERRIDE_KEYS`]
    /// into explicit `env_remove` entries on the child Command (same
    /// observability contract as the git strip helpers above), and must not
    /// touch anything outside the fixed list.
    #[test]
    fn strip_python_override_env_removes_every_listed_key() {
        let mut command = std::process::Command::new("python3");
        strip_python_override_env(&mut command);
        let removed: Vec<std::ffi::OsString> = command
            .get_envs()
            .filter_map(|(name, value)| value.is_none().then(|| name.to_os_string()))
            .collect();
        for key in PYTHON_OVERRIDE_KEYS {
            assert!(
                removed.iter().any(|entry| entry == key),
                "strip_python_override_env must env_remove {key}"
            );
        }
        // The fixed list is exactly the redirection surface: no adjacent
        // benign variables (PATH, PYTHONWARNINGS behavior hint, the user's
        // own virtualenv marker) may be swept.
        for key in ["PATH", "VIRTUAL_ENV", "PYTHONWARNINGS", "HOME"] {
            assert!(
                !removed
                    .iter()
                    .any(|entry| entry == std::ffi::OsStr::new(key)),
                "strip_python_override_env must not touch {key}"
            );
        }
    }

    #[test]
    fn windows_command_shims_use_command_interpreter() {
        let command = external_command_for(Path::new(r"C:\Users\u\npm\kimi.cmd"), true);
        assert_eq!(command.get_program(), "cmd");
        assert_eq!(
            command
                .get_args()
                .map(|value| value.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["/D", "/S", "/C", r"C:\Users\u\npm\kimi.cmd"]
        );

        let command = external_tokio_command_for(Path::new(r"C:\Users\u\npm\claude.cmd"), true);
        assert_eq!(command.as_std().get_program(), "cmd");
        assert_eq!(
            command
                .as_std()
                .get_args()
                .map(|value| value.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["/D", "/S", "/C", r"C:\Users\u\npm\claude.cmd"]
        );
    }

    #[test]
    fn native_executables_do_not_use_command_interpreter() {
        let command = external_command_for(Path::new(r"C:\tools\kimi.exe"), true);
        assert_eq!(command.get_program(), r"C:\tools\kimi.exe");
        assert!(command.get_args().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn tree_timeout_does_not_wait_for_a_descendant_holding_the_pipes() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & wait"]);
        let started = Instant::now();

        let error =
            output_with_timeout_and_kill_tree(command, Duration::from_millis(100)).unwrap_err();

        assert!(error.contains("timed out after"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn timeout_display_rounds_subsecond_remainders_up() {
        assert_eq!(timeout_display_secs(Duration::from_millis(100)), 1);
        assert_eq!(timeout_display_secs(Duration::from_millis(1)), 1);
        assert_eq!(
            timeout_display_secs(Duration::from_millis(1800 * 1000 - 1)),
            1800
        );
        assert_eq!(timeout_display_secs(Duration::from_secs(1800)), 1800);
    }

    #[test]
    fn subprocess_output_detail_preserves_head_and_tail_within_cap() {
        assert_eq!(subprocess_output_detail(b"", b"  boom  "), "boom");
        assert_eq!(subprocess_output_detail(b"", b""), "no subprocess output");

        let exact = "a".repeat(4000);
        assert_eq!(subprocess_output_detail(b"", exact.as_bytes()), exact);

        let final_line = "ERROR: No matching distribution found for pinvou3-test-only";
        let noisy = format!(
            "early-resolver-context:{}mid\n{}\n{final_line}",
            "é".repeat(10),
            "x".repeat(9000)
        );
        let detail = subprocess_output_detail(b"", noisy.as_bytes());
        assert!(
            detail.chars().count() <= 4000,
            "detail must stay within 4000 chars, got {}",
            detail.chars().count()
        );
        assert!(detail.starts_with("early-resolver-context:éé"), "{detail}");
        assert!(
            detail.contains("…(middle ") && detail.contains(" chars omitted)…"),
            "omission marker missing: {detail}"
        );
        assert!(detail.ends_with(final_line), "{detail}");
        assert_eq!(detail.lines().last(), Some(final_line));

        let both = subprocess_output_detail(&vec![b's'; 6000], &vec![b'e'; 6000]);
        assert!(both.chars().count() <= 4000);
        assert!(
            both.starts_with("stdout:\nsss"),
            "detail must start with the stdout label"
        );
        assert!(
            both.ends_with(&"e".repeat(100)),
            "detail must end with the stderr tail"
        );
    }

    #[test]
    fn subprocess_output_detail_orders_stdout_then_stderr() {
        assert_eq!(
            subprocess_output_detail(b"out", b"err"),
            "stdout:\nout\nstderr:\nerr",
            "stdout must precede stderr so stderr error lines occupy the tail"
        );
        assert_eq!(
            subprocess_output_detail(b"", b"err"),
            "err",
            "stderr alone keeps no stdout label"
        );
    }

    #[test]
    fn subprocess_output_detail_multibyte_straddles_head_and_tail_char_boundaries() {
        const TOTAL_CHARS: usize = 6000;
        let mut chars: Vec<char> = vec!['a'; TOTAL_CHARS];
        // 2-byte char at char 1499 crosses the 1500-char head boundary
        // (byte offset 1499..1501): byte-indexed slicing would split it.
        chars[1499] = 'é';
        // A 3-byte char before the tail start shifts byte offsets so the
        // 4-byte char at the first tail position (char 3600) spans byte offset
        // `total_bytes - 2400`, which a byte-indexed tail slice would split.
        chars[TOTAL_CHARS - 2401] = '中';
        chars[TOTAL_CHARS - 2400] = '😀';
        let text: String = chars.iter().collect();
        assert!(
            text.len() > TOTAL_CHARS,
            "fixture must contain multibyte chars"
        );
        let detail = subprocess_output_detail(b"", text.as_bytes());
        let total_chars = text.chars().count();
        let omitted = total_chars - 1500 - 2400;
        let marker = format!("\n…(middle {omitted} chars omitted)…\n");
        let mut expected: String = chars.iter().take(1500).collect();
        expected.push_str(&marker);
        expected.extend(chars.iter().skip(total_chars - 2400));
        assert_eq!(
            detail, expected,
            "head/tail slicing must operate on char boundaries, never bytes"
        );
        let (head, tail) = detail.split_once(&marker).expect("omission marker");
        assert_eq!(head.chars().count(), 1500, "head window size is pinned");
        assert_eq!(tail.chars().count(), 2400, "tail window size is pinned");
        assert!(
            detail.contains('é'),
            "multibyte head char must survive whole"
        );
        assert!(
            detail.contains('😀'),
            "multibyte tail char must survive whole"
        );
    }

    #[test]
    fn subprocess_output_detail_sanitizes_before_slicing() {
        let token_text = "TOPSECRETTOKEN";
        let tail_fragment = &token_text[token_text.len() - 8..];
        let sanitizer = |text: &str| text.replace(token_text, "[REDACTED]");
        let cut_at = 3000usize;
        let prefix_len = cut_at - 2;
        let total_len = cut_at + 2400;
        let suffix_len = total_len - prefix_len - token_text.len();
        let stderr = format!(
            "{}{token_text}{}",
            "a".repeat(prefix_len),
            "b".repeat(suffix_len)
        );
        let raw = subprocess_output_detail(b"", stderr.as_bytes());
        assert!(
            raw.contains(tail_fragment),
            "control fixture must leave a fragment in raw tail"
        );
        let sanitized = subprocess_output_detail_with(b"", stderr.as_bytes(), Some(&sanitizer));
        assert!(
            !sanitized.contains("TOPSECRETTOKEN"),
            "sanitizer must run before slicing"
        );
        assert!(
            !sanitized.contains("CRETTOKEN"),
            "sanitizer must remove tail fragment"
        );
        assert!(
            sanitized.contains("[REDACTED]"),
            "redaction marker must survive slicing"
        );
    }

    #[test]
    fn subprocess_output_detail_keeps_stderr_error_line_after_large_stdout() {
        let stdout = "collecting candidate metadata line filler filler\n".repeat(300);
        let stderr = "ERROR: No matching distribution found for pinvou3-test-only";
        let detail = subprocess_output_detail(stdout.as_bytes(), stderr.as_bytes());
        assert_eq!(
            detail.lines().last(),
            Some(stderr),
            "stderr final line must be the retained detail tail"
        );
    }

    #[cfg(unix)]
    #[test]
    fn timeout_detail_keeps_final_error_line_after_noisy_output() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ $i -lt 300 ]; do echo 'collecting noisy dependency candidate metadata line filler filler filler' >&2; i=$((i + 1)); done; echo 'FINAL_RESOLVER_ERROR_LINE: no matching distribution' >&2; sleep 30",
        ]);
        let error =
            output_with_timeout_and_kill_tree(command, Duration::from_millis(400)).unwrap_err();

        assert!(error.contains(CAPTURE_TIMEOUT_ANCHOR), "{error}");
        let (_, detail) = error.split_once(": ").expect("timeout detail separator");
        assert!(detail.contains("chars omitted)"), "{detail}");
        assert!(
            detail
                .lines()
                .last()
                .is_some_and(|line| line.contains("FINAL_RESOLVER_ERROR_LINE")),
            "final stderr line must survive detail truncation: {detail}"
        );
    }

    /// The plain variant (no tree kill) leaves the `sleep` grandchild alive
    /// and holding the inherited capture handles. The timeout error must
    /// still come back promptly, without claiming a process-tree
    /// termination that was never requested.
    #[cfg(unix)]
    #[test]
    fn plain_timeout_does_not_wait_for_a_descendant_holding_the_pipes() {
        let work = std::env::temp_dir().join(format!(
            "pinvou3-plain-timeout-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&work).expect("create test work dir");
        let sleep_pid_file = work.join("sleep-pid");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("sleep 30 & echo $! > {}; wait", sleep_pid_file.display()),
        ]);
        let started = Instant::now();

        let error = output_with_timeout(command, Duration::from_millis(100)).unwrap_err();

        // Pins the exact anchor adjacency the connector/pkexec withholding
        // boundaries cut on: the fixed prefix ("{program} timed out after
        // {n}s") must be immediately followed by ": " and the detail, so
        // the cut index those boundaries derive stays valid and a withheld
        // message keeps a well-formed suffix. The connector/pkexec fixture
        // files hard-code this exact wording, so a wording change must
        // fail here first. Sub-second bounds round up to 1s (never 0s).
        assert!(
            error.contains("timed out after 1s: no subprocess output"),
            "{error}"
        );
        // The plain variant never requests a process-tree termination on
        // timeout: no tree-termination claim may appear (only the
        // capture-limit paths request one unconditionally), and a *failed*
        // request would surface as an explicit kill-tree failure clause.
        // The retired "subprocess termination requested" note was replaced
        // by the captured-output detail in the ported tempfile design.
        assert!(!error.contains("tree termination"));
        assert!(!error.contains("kill tree request failed"));
        assert!(started.elapsed() < Duration::from_secs(5));

        // The plain variant deliberately leaves the grandchild alive; reap
        // the stray sleeper instead of letting it occupy the CI runner for
        // the rest of its 30s (same hygiene as the tree-variant test).
        if let Ok(text) = std::fs::read_to_string(&sleep_pid_file) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                // SAFETY: libc::kill is a direct kill(2) wrapper; no memory
                // is touched.
                let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Regression for issue #536: a daemonized descendant that inherited
    /// the capture handles must not extend the call past the child's own
    /// exit. Here `sh` exits immediately while its backgrounded `sleep 30`
    /// keeps holding the inherited stdout/stderr handles: the call must
    /// return promptly with a success status, not wait out the sleeper.
    /// (Under the tempfile capture this holds by construction — the child's
    /// output is read back from regular files — but the deadline must keep
    /// holding too.)
    #[cfg(unix)]
    #[test]
    fn ok_path_does_not_wait_for_a_descendant_holding_the_pipes() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let work = std::env::temp_dir().join(format!(
            "pinvou3-ok-path-pipes-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&work).expect("create test work dir");
        let sleep_pid_file = work.join("sleep-pid");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            // Background first so `$!` is the sleeper; the echo targets a
            // file so the captured stdout stays clean.
            &format!("sleep 30 & echo $! > {}; exit 0", sleep_pid_file.display()),
        ]);
        let started = Instant::now();

        let output = output_with_timeout(command, Duration::from_secs(15));

        let elapsed = started.elapsed();
        // The grandchild keeps the capture handles open for 30s; before
        // the pipe-era fix the success path blocked for that whole time.
        assert!(
            elapsed < Duration::from_secs(10),
            "the success path must not block on descendants holding the capture handles (took {elapsed:?})"
        );
        let output = output.expect("the child exited within the deadline");
        assert!(output.status.success(), "sh must exit cleanly");
        // The launcher wrote nothing to the captured streams itself (the
        // echo targets a file), so the captures are empty — but output it
        // HAD written would come back in full despite the live descendant;
        // completed_parent_does_not_wait_for_descendant_capture_handles
        // pins exactly that.
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());

        // Cleanup: kill the stray sleeper so it occupies nothing for the
        // rest of its 30s.
        if let Ok(text) = std::fs::read_to_string(&sleep_pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                // SAFETY: libc::kill is a direct kill(2) wrapper; no memory is touched.
                let _ = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Unix group kills must go through kill(2) directly. This is the
    /// regression test for the 2026-09-04 desktop-session massacres: the
    /// timeout path spawned external `/usr/bin/kill -9 -<pgid>` and
    /// procps-ng 4.0.4 misparsed the valid negative pid as -1 (kill(-1)
    /// signals every process of this user). A fake `kill` is placed first
    /// on PATH: if the implementation ever spawns an external kill again,
    /// the marker file appears and the test fails — before considering
    /// what that binary would do to the machine.
    #[cfg(unix)]
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn kill_process_tree_terminates_group_without_spawning_external_kill() {
        struct PathGuard(Option<std::ffi::OsString>);
        impl Drop for PathGuard {
            fn drop(&mut self) {
                // SAFETY: ENV_LOCK is still held while this guard restores PATH.
                unsafe {
                    match self.0.take() {
                        Some(value) => std::env::set_var("PATH", value),
                        None => std::env::remove_var("PATH"),
                    }
                }
            }
        }

        let _env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _path_guard = PathGuard(std::env::var_os("PATH"));

        let work = std::env::temp_dir().join(format!(
            "pinvou3-kill-process-tree-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&work).expect("create test work dir");
        let marker = work.join("external-kill-invoked");
        let sleep_pid_file = work.join("sleep-pid");
        let fake_kill_bin = work.join("kill");
        std::fs::write(
            &fake_kill_bin,
            format!("#!/bin/sh\necho \"$@\" >> {}\nexit 42\n", marker.display()),
        )
        .expect("write fake kill");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake_kill_bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake kill");

        let mut split_path = std::env::var_os("PATH")
            .as_ref()
            .map(|value| std::env::split_paths(value).collect::<Vec<_>>())
            .unwrap_or_default();
        split_path.insert(0, work.clone());
        // SAFETY: this test serializes on the crate-wide ENV_LOCK; _path_guard
        // restores the prior PATH before ENV_LOCK is released on any exit path.
        unsafe { std::env::set_var("PATH", std::env::join_paths(&split_path).unwrap()) };

        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("sleep 30 & echo $! > {}; wait", sleep_pid_file.display()),
        ]);
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sh group leader");
        let sh_pid = child.id();

        let mut sleep_pid = None;
        for _ in 0..40 {
            if let Ok(text) = std::fs::read_to_string(&sleep_pid_file) {
                if let Ok(value) = text.trim().parse::<u32>() {
                    sleep_pid = Some(value);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let sleep_pid = sleep_pid.expect("descendant must report its pid");

        let kill_result = kill_process_tree(sh_pid);
        let _ = child.wait();

        // SAFETY: libc::kill with sig=0 only probes liveness; no memory is touched.
        let alive = |pid: u32| unsafe { libc::kill(pid as i32, 0) == 0 };
        let mut both_dead = !alive(sh_pid) && !alive(sleep_pid);
        for _ in 0..100 {
            if both_dead {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            both_dead = !alive(sh_pid) && !alive(sleep_pid);
        }
        // The orphaned descendant is a member of this test's process tree;
        // make sure no stray sleeper survives even if the asserts fail.
        // SAFETY: libc::kill is a direct kill(2) wrapper; no memory is touched.
        let _ = unsafe { libc::kill(sleep_pid as i32, libc::SIGKILL) };

        // Read before cleanup: removing the work dir deletes the marker with
        // it, which would make the assertion below vacuously pass.
        let marker_content = std::fs::read_to_string(&marker).ok();

        assert!(
            kill_result.is_ok(),
            "group kill must succeed for a live group: {kill_result:?}"
        );
        assert!(
            both_dead,
            "group leader {sh_pid} and descendant {sleep_pid} must both die"
        );
        assert!(
            marker_content.is_none(),
            "an external kill was spawned (argv log: {marker_content:?}); \
             group kills must use kill(2) directly"
        );

        let _ = std::fs::remove_dir_all(&work);
    }

    /// A large but bounded burst of output must be captured completely:
    /// regular-file capture cannot fill up and stall the writer the way a
    /// full pipe buffer would, so a chatty child neither deadlocks nor
    /// loses output. Guarded by the fixture lock because it re-execs the
    /// test binary.
    #[test]
    fn output_capture_does_not_deadlock_when_buffers_are_large() {
        let _fixture_lock = lock_process_fixture();
        // The budget must absorb a cold re-exec of the test binary
        // (multi-second on a loaded/AV-scanned Windows runner); on success
        // paths the child exits on its own, so a larger ceiling costs
        // nothing. 90s because the engine's single budget also covers
        // fixture startup — under cargo-lock contention a 30s budget was
        // observed firing a *correct* timeout before a slow-starting child
        // ever reached its payload (round-3 review M3).
        let output = output_with_timeout_and_kill_tree(
            output_fixture_command("flood"),
            Duration::from_secs(90),
        )
        .unwrap();

        assert!(output.status.success());
        assert!(output.stdout.len() >= 256 * 1024);
        assert!(output.stderr.len() >= 256 * 1024);
    }

    /// A child that keeps writing past the capture limit must be stopped:
    /// the poll loop notices the crossed bound mid-flight and terminates
    /// the whole tree, reporting an overflow error instead of a truncated
    /// success. The fixture holds a live descendant while overflowing, so
    /// the descendant-death assertion below pins an actual tree kill, not
    /// just the error text.
    #[test]
    fn output_capture_limit_terminates_process_tree() {
        let _fixture_lock = lock_process_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let marker = temporary.path().join("tree-overflow-marker");
        let mut command = output_fixture_command("overflow_tree");
        command.env(OUTPUT_FIXTURE_MARKER_ENV, &marker);
        // 90s: the single budget covers the launcher's own re-exec, the
        // descendant's up-to-20s startup handshake and the flood (M3).
        let error =
            output_with_timeout_and_kill_tree(command, Duration::from_secs(90)).unwrap_err();

        assert!(error.contains("output exceeded"), "{error}");
        assert_descendant_fixture_died(&marker);
    }

    /// Pins the load-bearing wiring for "the tree is terminated on overflow
    /// regardless of the kill-tree flag": the plain variant must also make
    /// its child a process-group leader, or the unconditional group kill
    /// degenerates into a no-op (the leader's pid names no group) and the
    /// descendant survives. Removing the `std_process_group_leader` call in
    /// `output_with_timeout` fails the descendant-death assertion below.
    #[test]
    fn plain_output_limit_also_terminates_the_process_tree() {
        let _fixture_lock = lock_process_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let marker = temporary.path().join("plain-overflow-marker");
        let mut command = output_fixture_command("overflow_tree");
        command.env(OUTPUT_FIXTURE_MARKER_ENV, &marker);
        let error = output_with_timeout(command, Duration::from_secs(90)).unwrap_err();

        assert!(error.contains("output exceeded"), "{error}");
        assert_descendant_fixture_died(&marker);
    }

    /// Asserts the overflow_tree fixture's descendant actually died. The
    /// descendant records its pid before raising the running marker, so the
    /// pid file is stable once the fixture started. The window must stay
    /// below the descendant's 5s natural lifetime, so a surviving
    /// descendant cannot pass the assertion by exiting on its own. Unix-only
    /// because std has no portable liveness probe; on Windows the in-flight
    /// tree kill rides on `taskkill /T` and its outcome is reported through
    /// the error message (real descendant-death pinning lands with the
    /// Job-Object follow-up).
    #[cfg(unix)]
    fn assert_descendant_fixture_died(marker: &std::path::Path) {
        let pid: u32 = std::fs::read_to_string(marker.with_extension("pid"))
            .expect("descendant pid marker")
            .trim()
            .parse()
            .expect("descendant pid");
        // SAFETY: libc::kill with sig=0 only probes liveness; no memory is touched.
        let alive = |pid: u32| unsafe { libc::kill(pid as i32, 0) == 0 };
        let started = Instant::now();
        while alive(pid) && started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !alive(pid),
            "descendant {pid} survived the overflow tree kill"
        );
    }

    /// Windows counterpart: the overflow error above is the pin here; see
    /// the unix variant for why descendant death is not assertable.
    #[cfg(not(unix))]
    fn assert_descendant_fixture_died(_marker: &std::path::Path) {}

    /// A writer that crosses the limit and exits cleanly must still be
    /// errored, never given a silently truncated success. The in-flight
    /// check catches a crossing seen before the exit poll; the post-exit
    /// re-check covers a write landing inside the final iteration, after
    /// the size check but before `try_wait` reports the exit. This test
    /// pins the caller-visible contract, not which check fires.
    #[test]
    fn completed_process_cannot_bypass_output_capture_limit() {
        let _fixture_lock = lock_process_fixture();
        let error = output_with_timeout_and_kill_tree(
            output_fixture_command("overflow_exit"),
            Duration::from_secs(90),
        )
        .unwrap_err();

        assert!(error.contains("output exceeded"), "{error}");
        // Unix: the termination claim must be present on both sub-paths —
        // the in-flight check kills a live-or-reaped root via the pgid
        // (ESRCH is success), and the post-exit re-check kills the same
        // way. This is the behavioral pin that the kill-honesty fix keeps
        // reporting the request (round-1 M2; nothing asserted it before
        // round-3 M4).
        #[cfg(unix)]
        assert!(
            error.contains("subprocess tree termination requested"),
            "{error}"
        );
        // Windows: a burst-then-exit writer is usually observed reaped by the
        // poll-loop probe (writes take milliseconds, the first poll is at
        // 50 ms), so the futile taskkill walk is skipped and the vacuous
        // "kill tree request failed: ... status 128" clause the walk used
        // to produce stays gone (round-3 M2; first caught by this test's
        // own first native CI run). The skip itself is pinned
        // deterministically by
        // `overflow_kill_notes_skip_claim_and_note_for_a_reaped_root` —
        // this end-to-end fixture deliberately asserts nothing about the
        // clause: the 50 ms poll is not synchronization with the child's
        // exit, and a root that dies between the probe and the walk is a
        // genuine production diagnostic (the request went out and failed),
        // so rejecting the clause here would fail correct behavior on a
        // legal ordering.
    }

    /// Deterministic pin of the reaped-root skip itself: with the root
    /// already observed exited, the Windows overflow path reports neither
    /// a termination claim nor a kill-failure clause — the request is not
    /// made (the taskkill walk cannot start from a reaped pid, so no
    /// process is touched here), and the message text carries no
    /// tree-termination wording at all. Windows-only because the Unix arm
    /// really attempts the group kill — its behavior is pinned end-to-end
    /// by the overflow fixtures above.
    #[cfg(windows)]
    #[test]
    fn overflow_kill_notes_skip_claim_and_note_for_a_reaped_root() {
        let (claim, note) = overflow_kill_notes(true, 12345);
        assert_eq!(
            claim, "",
            "a skipped request must not claim tree termination"
        );
        assert_eq!(note, "", "a skipped request cannot fail");
    }

    /// The core output-retention regression: a launcher that exits on time
    /// while a live descendant still holds the inherited capture handles
    /// must have its own output returned IN FULL (the retired pipe handoff
    /// reported empty/partial here), and the call must not wait out the
    /// descendant. Timing is measured from the descendant's own running
    /// marker so test-binary startup time cannot masquerade as waiting for
    /// the capture handles to close.
    #[test]
    fn completed_parent_does_not_wait_for_descendant_capture_handles() {
        let _fixture_lock = lock_process_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let marker = temporary.path().join("descendant-marker");
        let running = marker.with_extension("running");
        let finished = marker.with_extension("finished");
        let mut command = output_fixture_command("descendant");
        command.env(OUTPUT_FIXTURE_MARKER_ENV, &marker);
        // Starting another copy of the large test binary can take several
        // seconds on a cold Windows machine. Measure from the descendant's
        // own running marker so startup time cannot masquerade as waiting
        // for the inherited capture handles to close.
        let (marker_sender, marker_receiver) = std::sync::mpsc::sync_channel(1);
        let marker_waiter = std::thread::spawn(move || {
            // The launcher's own handshake starts after ITS startup, so this
            // waiter's deadline must be strictly larger or a slow start
            // lands in the gap: the launcher succeeds, but the channel
            // already holds a miss and the expect below fails spuriously.
            let deadline = DESCENDANT_STARTUP_HANDSHAKE + Duration::from_secs(15);
            let started = Instant::now();
            while !running.exists() && started.elapsed() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            let _ = marker_sender.send(running.exists().then(Instant::now));
        });
        // The outer launcher and the descendant are separate copies of the
        // large test binary. Give their explicit startup handshake enough
        // room (M3: 90s — the single budget covers both re-execs and the
        // 20s handshake), while the assertion below still measures the real
        // contract strictly from the descendant's running marker.
        let output = output_with_timeout_and_kill_tree(command, Duration::from_secs(90)).unwrap();
        // Upper-bounds the waiter thread's remaining wait (its deadline is
        // launcher handshake + 15s, and the call itself gives the launcher
        // 90s), so the recv cannot expire before the thread reports.
        let marker_seen_at = marker_receiver
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
            .expect("descendant did not start before launcher exit");
        marker_waiter.join().unwrap();

        assert!(
            output.status.success(),
            "fixture failed with {:?}: stdout={} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("descendant-started"));
        assert!(marker_seen_at.elapsed() < Duration::from_secs(3));
        let wait_started = Instant::now();
        while !finished.exists() && wait_started.elapsed() < Duration::from_secs(7) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            finished.exists(),
            "descendant fixture did not exit naturally"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    /// The stronger retention variant: the descendant WRITES to the
    /// inherited capture handles for its whole lifetime, concurrent with
    /// the launcher's own line and the parent's readback. Under a reader
    /// that rewinds the shared cursor, such a write lands at the rewound
    /// position — overwriting the captured prefix below the cap, where no
    /// truncation marker would fire (the native Windows probe behind this
    /// observed b'lete-response' from b'complete-response'). Positional
    /// reads keep every writer appending, so lines from both producers
    /// must come back intact. The corruption itself is a race, so this
    /// test pins the caller-visible contract; the deterministic pin for
    /// the mechanism is
    /// [`read_capture_never_rewinds_the_shared_writer_cursor`].
    #[test]
    fn writing_descendant_cannot_corrupt_the_completed_parents_capture() {
        let _fixture_lock = lock_process_fixture();
        let temporary = tempfile::tempdir().unwrap();
        let marker = temporary.path().join("writer-marker");
        let mut command = output_fixture_command("writer_launcher");
        command.env(OUTPUT_FIXTURE_MARKER_ENV, &marker);
        // M3 budget: the launcher re-exec plus the descendant's up-to-20s
        // startup handshake all run inside the engine's single budget.
        let output = output_with_timeout_and_kill_tree(command, Duration::from_secs(90)).unwrap();

        assert!(
            output.status.success(),
            "launcher fixture failed with {:?}: stdout={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("parent-output"),
            "the launcher's own line must come back intact: {stdout}"
        );
        assert!(
            stdout.contains("late-write"),
            "the writing descendant's lines must be captured: {stdout}"
        );
        // Hygiene: the writer descendant exits on its own after ~5s.
        let finished = marker.with_extension("finished");
        let started = Instant::now();
        while !finished.exists() && started.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            finished.exists(),
            "writer descendant did not exit naturally"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    /// The deterministic regression pin for cursor-independent capture
    /// reads: the launcher's readback must leave the shared writer cursor
    /// exactly where it was. The cursor is parked mid-file and the payload
    /// spans several readback chunks so any movement is observable — with
    /// the cursor parked at EOF and a single-chunk payload, a read's final
    /// frontier coincides with EOF and the movement would hide (the blind
    /// spot of the previous Windows strictness, which asserted only
    /// "no rewind"). The child tree's inherited handles write at the
    /// shared cursor, so a backward rewind turns their next write into an
    /// overwrite of the captured prefix, and a mid-file frontier into an
    /// overwrite of the still-unread tail — below the cap, with no marker
    /// (reverting `read_capture` to a read through the shared handle
    /// turns this test red on both platforms).
    #[test]
    fn read_capture_never_rewinds_the_shared_writer_cursor() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let payload = capture_read_payload(3);
        file.write_all(&payload).unwrap();
        file.seek(std::io::SeekFrom::Start(4)).unwrap();

        let captured = complete_capture(read_capture(&file, MAX_CAPTURE_BYTES));

        assert_eq!(captured, payload);
        assert_eq!(
            file.stream_position().unwrap(),
            4,
            "read_capture moved the shared writer cursor; the child tree \
             writes at that cursor and would overwrite captured or unread \
             bytes"
        );
    }

    /// Multi-block read/write interleaving pin, in the scheduling-stable
    /// form production admits: the writer cursor sits at the append
    /// frontier while a readback spanning several chunks completes, then a
    /// write lands and the next readback must return the earlier payload
    /// and the late write fully intact. Corruption DURING a readback is
    /// inherently a race, so that side is covered by the mechanism pin
    /// above plus the writing-descendant fixture
    /// ([`writing_descendant_cannot_corrupt_the_completed_parents_capture`]).
    #[test]
    fn read_capture_writer_writes_append_across_readback_blocks() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let payload = capture_read_payload(2);
        file.write_all(&payload).unwrap();
        file.seek(std::io::SeekFrom::End(0)).unwrap();

        assert_eq!(
            complete_capture(read_capture(&file, MAX_CAPTURE_BYTES)),
            payload
        );
        assert_eq!(
            file.stream_position().unwrap(),
            payload.len() as u64,
            "the readback must leave the writer cursor at the append frontier"
        );

        file.write_all(b"late-write").unwrap();
        let mut expected = payload.clone();
        expected.extend_from_slice(b"late-write");
        assert_eq!(
            complete_capture(read_capture(&file, MAX_CAPTURE_BYTES)),
            expected
        );
    }

    /// `blocks` chunks of [`CAPTURE_READ_CHUNK`] bytes with a distinct
    /// byte per block, so per-block corruption is visible in the result.
    fn capture_read_payload(blocks: usize) -> Vec<u8> {
        (0..blocks)
            .flat_map(|block| vec![b'A' + block as u8; CAPTURE_READ_CHUNK])
            .collect()
    }

    fn complete_capture(readback: CaptureReadback) -> Vec<u8> {
        match readback {
            CaptureReadback::Complete(bytes) => bytes,
            CaptureReadback::Clipped(_) => panic!("capture unexpectedly clipped"),
            CaptureReadback::Failed(error) => panic!("capture readback failed: {error}"),
        }
    }

    /// kill_note_suffix is the platform-independent half of the tree-kill
    /// error folding: empty on success, and a failure that names the request
    /// (the capture-limit paths otherwise claim a termination that did not
    /// happen). Pure function, so both branches run on every platform —
    /// unlike the runtime-Windows taskkill branch it annotates.
    #[test]
    fn kill_note_suffix_is_empty_on_success_and_names_the_failure() {
        assert_eq!(kill_note_suffix(Ok(())), "");
        let note = kill_note_suffix(Err(std::io::Error::other("taskkill budget overrun")));
        assert!(
            note.starts_with("; kill tree request failed: "),
            "the note must read as an appended failure clause, got: {note}"
        );
        assert!(
            note.contains("taskkill budget overrun"),
            "the note must carry the underlying error, got: {note}"
        );
    }

    /// reap_note_suffix is the counterpart of kill_note_suffix: empty when
    /// the child was reaped cleanly, an explicit lingering note on
    /// abandon, and a named failure clause otherwise. Pure function, so
    /// every branch runs on every platform.
    #[test]
    fn reap_note_suffix_covers_every_reap_outcome() {
        assert_eq!(reap_note_suffix(Reap::Reaped), "");
        let abandoned = reap_note_suffix(Reap::Abandoned);
        assert!(
            abandoned.starts_with("; termination requested"),
            "the note must read as an appended clause, got: {abandoned}"
        );
        assert!(
            abandoned.contains("may linger"),
            "the note must disclose the lingering child, got: {abandoned}"
        );
        let failed = reap_note_suffix(Reap::Failed(std::io::Error::other("wait interrupted")));
        assert!(
            failed.starts_with("; reaping the child failed: "),
            "the note must read as an appended failure clause, got: {failed}"
        );
        assert!(
            failed.contains("wait interrupted"),
            "the note must carry the underlying error, got: {failed}"
        );
    }

    /// read_capture must clip at the limit with the truncation marker, and
    /// treat exactly-at-limit as complete — the boundary the overflow
    /// checks and the "never mistaken for complete output" contract lean
    /// on.
    #[test]
    fn read_capture_clips_at_the_limit_and_marks_truncation() {
        // Clipped captures keep only complete lines up to the limit: the clip
        // boundary must never leave a partial trailing line for post-readback
        // sanitization to mis-handle.
        let mut payload = Vec::new();
        let line = vec![b'a'; 1000];
        while payload.len() <= MAX_CAPTURE_BYTES as usize + 256 {
            payload.extend_from_slice(&line);
            payload.push(b'\n');
        }
        let limit = MAX_CAPTURE_BYTES as usize;
        let expected_len = payload[..limit]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|position| position + 1)
            .expect("fixture must contain a newline before the limit");
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&payload).unwrap();
        let clipped = marked_capture_bytes(read_capture(&file, MAX_CAPTURE_BYTES));
        assert_eq!(clipped.len(), expected_len + CAPTURE_TRUNCATED_MARKER.len());
        assert!(
            clipped.ends_with(CAPTURE_TRUNCATED_MARKER),
            "a clipped capture must carry the truncation marker"
        );
        assert!(
            clipped.starts_with(&payload[..expected_len]),
            "the clipped capture must keep the complete lines before the limit"
        );
        assert!(
            clipped[..expected_len].ends_with(b"\n"),
            "a clipped capture must end on a line boundary"
        );

        // A single line with no whitespace has no safe retained prefix: fail
        // closed to the marker alone rather than expose an arbitrary byte cut.
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'c'; MAX_CAPTURE_BYTES as usize + 128])
            .unwrap();
        let no_boundary = marked_capture_bytes(read_capture(&file, MAX_CAPTURE_BYTES));
        assert_eq!(no_boundary, CAPTURE_TRUNCATED_MARKER);

        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'b'; MAX_CAPTURE_BYTES as usize])
            .unwrap();
        let exact = marked_capture_bytes(read_capture(&file, MAX_CAPTURE_BYTES));
        assert_eq!(exact.len(), MAX_CAPTURE_BYTES as usize);
        assert!(
            !exact.ends_with(CAPTURE_TRUNCATED_MARKER),
            "exactly-at-limit output is complete and must not be marked"
        );
    }

    /// Regression: a secret straddling the 4 MiB capture clip must not leave a
    /// redaction-invisible prefix (e.g. `https://user:secret` cut before `@host`)
    /// in the detail passed to the sanitizer.
    #[test]
    fn read_capture_clip_never_leaves_a_partial_line_secret_prefix() {
        let mut payload = b"x".repeat(MAX_CAPTURE_BYTES as usize - 16);
        payload.push(b'\n');
        payload.extend_from_slice(b"https://alice:supersecretpassword@mirror.example/simple\n");
        assert!(payload.len() as u64 > MAX_CAPTURE_BYTES);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&payload).unwrap();
        let clipped = marked_capture_bytes(read_capture(&file, MAX_CAPTURE_BYTES));
        let text = String::from_utf8_lossy(&clipped);
        assert!(
            !text.contains("https://alice:"),
            "the partial secret line must be dropped at the clip boundary"
        );
        assert!(
            !text.contains("supersecret"),
            "no fragment of the cut secret may survive"
        );
        assert!(text.ends_with(std::str::from_utf8(CAPTURE_TRUNCATED_MARKER).unwrap()));
        assert!(text.starts_with("xxxx"));
    }

    /// A capture that cannot be reopened must read back as a failure, never
    /// as marker bytes that pass for the child's output: this is the
    /// reopen-failure surface (the capture file vanishing before the
    /// readback), and the delivery contract below pins what it becomes on
    /// the success path. Deleting by path works on both platforms —
    /// Windows marks the still-open file delete-pending, which makes any
    /// later open-by-name fail exactly as this contract needs.
    #[test]
    fn read_capture_reports_a_failed_readback_for_a_vanished_capture() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"payload").unwrap();
        std::fs::remove_file(file.path()).unwrap();

        match read_capture(&file, MAX_CAPTURE_BYTES) {
            CaptureReadback::Failed(_) => {}
            other => panic!("a vanished capture must read back as Failed, got {other:?}"),
        }
    }

    /// The false-success elimination, at the delivery level: with one
    /// capture vanished, the completed child's output must be a
    /// ReadbackFailed, never `Output` whose stdout is the truncation
    /// marker — `git_ok` checks only the exit status and a line parser
    /// drops the marker, so marker bytes here would surface as a
    /// successful empty result.
    #[test]
    fn read_capture_delivery_fails_instead_of_passing_marker_bytes_as_output() {
        let stderr_file = tempfile::NamedTempFile::new().unwrap();
        let mut stdout_file = tempfile::NamedTempFile::new().unwrap();
        stdout_file.write_all(b"record line\n").unwrap();
        std::fs::remove_file(stdout_file.path()).unwrap();

        match deliver_captures(&stdout_file, &stderr_file) {
            CaptureDelivery::ReadbackFailed(_) => {}
            CaptureDelivery::Output { stdout, .. } => panic!(
                "a vanished capture must not deliver as output, got {} bytes",
                stdout.len()
            ),
        }
    }

    /// The delivery keeps the documented marker semantics: a clipped
    /// capture is delivered marked, exactly-at-limit delivered in full and
    /// unmarked.
    #[test]
    fn read_capture_delivery_marks_a_clipped_capture() {
        let stderr_file = tempfile::NamedTempFile::new().unwrap();

        let mut line = vec![b'a'; 999];
        line.push(b'\n');
        let mut payload = Vec::new();
        while payload.len() <= MAX_CAPTURE_BYTES as usize + 256 {
            payload.extend_from_slice(&line);
        }
        let expected_len = payload[..MAX_CAPTURE_BYTES as usize]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|position| position + 1)
            .expect("fixture must contain a newline before the limit");
        let mut stdout_file = tempfile::NamedTempFile::new().unwrap();
        stdout_file.write_all(&payload).unwrap();
        let CaptureDelivery::Output { stdout, stderr } =
            deliver_captures(&stdout_file, &stderr_file)
        else {
            panic!("a clipped capture must deliver as output");
        };
        assert_eq!(stderr, b"");
        assert_eq!(stdout.len(), expected_len + CAPTURE_TRUNCATED_MARKER.len());
        assert!(stdout.ends_with(CAPTURE_TRUNCATED_MARKER));

        let mut stdout_file = tempfile::NamedTempFile::new().unwrap();
        stdout_file
            .write_all(&vec![b'b'; MAX_CAPTURE_BYTES as usize])
            .unwrap();
        let CaptureDelivery::Output { stdout, stderr } =
            deliver_captures(&stdout_file, &stderr_file)
        else {
            panic!("exactly-at-limit output must deliver in full");
        };
        assert_eq!(stdout.len(), MAX_CAPTURE_BYTES as usize);
        assert!(!stdout.ends_with(CAPTURE_TRUNCATED_MARKER));
        assert_eq!(stderr, b"");
    }
}
