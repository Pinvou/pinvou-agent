//! Linux virtual display stack (Xvfb + optional EWMH WM + xdotool input +
//! x11rb capture) — the disruption-free computer_use target.
//!
//! One session = one `~/.pinvou3/computer-use/vd/<uniq>/` directory holding a
//! `pidfile.json` written IMMEDIATELY after each Xvfb spawn (before
//! readiness) so a crash anywhere afterwards leaves a sweepable record, plus
//! a 0600 Xauthority cookie file — inside that directory, or under
//! `$XDG_RUNTIME_DIR` as `xauth_pinvou3-vd-<name>` when that exists (the one
//! location a snap-confined client can read; see
//! [`authority_file_path`]). Input goes through `xdotool` with
//! `DISPLAY`/`XAUTHORITY` set per call; capture opens a fresh x11rb
//! connection per call and does a full-root `GetImage`.
//!
//! Bounded-wall-clock residual (R12 review note): the x11rb deadlines here
//! (`READY_TIMEOUT`, `WM_CHECK_GRACE`) are enforced BETWEEN connection
//! attempts — a single x11rb connect or setup-handshake read has no socket
//! timeout, so an Xvfb that binds its socket but never answers the setup
//! reply parks the worker thread past the stated budgets (`DISPLAYFD_DEADLINE`
//! is not in that class: its displayfd read arms a 200 ms socket timeout)
//! (the async runtime is not blocked; the dedicated worker thread is).
//! `RustConnection` exposes no fd for a `SO_RCVTIMEO`; closing this needs a
//! watchdog thread or an x11rb stream wrapper — deferred with disclosure.
//!
//! x11rb 0.13 facts (checked against the 0.13.2 registry sources):
//! - `RustConnection::connect(dpy_name)` is NOT usable here (it auto-resolves
//!   auth from the user's `~/.Xauthority`, not our private cookie file).
//! - The explicit-cookie path is
//!   `x11rb::reexports::x11rb_protocol::parse_display::parse_display(Some(":N"))`
//!   → `ParsedDisplay::connect_instruction()` → `DefaultStream::connect(&addr)`
//!   → `RustConnection::connect_to_stream_with_auth_info(stream, screen,
//!   auth_name, auth_data)`. NOTE: the protocol crate is re-exported at
//!   `x11rb::reexports::x11rb_protocol` (the Wave-1 stub doc said
//!   `x11rb::x11rb_protocol`; the actual path carries the `reexports` level).
//! - `auth_name` is `b"MIT-MAGIC-COOKIE-1"`; `auth_data` is the RAW 16 cookie
//!   bytes on the wire.
//! - GetImage is core protocol; RustConnection with `default-features = false`
//!   is the pure-Rust (forbid-unsafe) path — no libxcb anywhere.
//!
//! Cookie/Xauthority format decision (a deliberate deviation from the naive
//! "data(32 hex bytes)" wording): the Xauthority FILE stores the cookie as the
//! RAW 16 bytes, and the wire payload is those same raw bytes. The X server
//! (`-auth`) byte-compares the wire auth_data against the raw bytes it loaded
//! from the file, and Xlib clients (xdotool, open_app children) read the file
//! via XauReadAuth and send those raw bytes too — hex storage would make the
//! x11rb (raw-wire) connection fail its memcmp while file-reading clients
//! passed, so raw is the only form consistent with every consumer. The hex-32
//! spelling stays the human-readable display form (`xauth list` convention).
//!
//! `-displayfd 3` protocol: Xvfb picks a free display number and prints it as
//! `"%d\n"` on fd 3 (Xserver(1) manual). The parser below accepts both `N\n`
//! and `:N\n` for robustness. Because the number is only known after the
//! spawn, the Xauthority file is written twice: once before the spawn (so the
//! `-auth` file exists at the server's first load — the server matches only
//! name+data, so the placeholder display number in the entry is harmless
//! there) and rewritten with the real number right after it is read, before
//! any client (readiness poll, xdotool, open_app) connects.
//!
//! Socket residue: a SIGKILLed X server cannot run its cleanup, so an
//! abnormally-killed server's `/tmp/.X11-unix/X{n}` survives the process —
//! harmless: `-displayfd` never reports a number the server failed to bind,
//! and the next server's number selection retries past sockets already on
//! disk. The NORMAL teardown avoids this: the held Xvfb/WM handles get a
//! SIGTERM-first wind-down ([`Self::kill_recorded_processes`] →
//! `terminate_then_kill`), an X server exiting on SIGTERM removes its
//! own socket, and the sweep's recorded Xvfb/WM kills are SIGTERM-first too
//! (liveness observed via /proc; the open_app children are group-SIGKILLed
//! outright on every path). Only a kill that actually ends in SIGKILL — TERM
//! ignored or
//! the grace expired — can still strand a socket.
//!
//! Crash/lifecycle contract:
//! - Every failure after the Xvfb spawn tears down what was spawned; the
//!   pidfile is only removed after all kills are attempted (a crash
//!   mid-teardown leaves it for [`sweep_orphans`]).
//! - A dead server detected DURING an action answers an explicit `Failed`
//!   ("the next action will attempt one restart"); the NEXT action detects the
//!   death up front and attempts ONE lazy respawn with the stored spawn
//!   parameters. A failed respawn answers `Unavailable` with the reason; the
//!   fallback decision itself stays a creation-time-only concern.

use std::io::{ErrorKind, Read as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use std::os::unix::io::AsRawFd as _;
use std::os::unix::process::CommandExt as _;
use wait_timeout::ChildExt as _;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder};
use x11rb::reexports::x11rb_protocol::parse_display::ConnectAddress;
use x11rb::reexports::x11rb_protocol::parse_display::parse_display;
use x11rb::rust_connection::{DefaultStream, RustConnection};

use super::super::super::backend::ComputerUseBackend;
use super::super::super::types::{
    Capabilities, Capture, ComputerUseError, DisplayTarget, ElementInfo, Key, MouseButton,
    ScrollDirection, UiTreeOptions,
};
use super::super::helpers::{
    DRAG_PRESS_SETTLE_MS, DRAG_STEP_DELAY_MS, DRAG_STEPS, HOLD_CANCEL_POLL_MS, MAX_OPEN_CHILDREN,
    MAX_SCROLL_CLICKS, TypeRun, combine_drag_errors, combine_hold_errors, drag_waypoints,
    is_invisible_formatting, is_line_breaking, logged_program, normalize_typed_newlines,
    open_capacity_rejected, split_type_runs,
};
use super::VirtualAvailability;
use crate::platform::os::{kill_pid_tree, try_make_private_dir};
use crate::platform::paths::pinvou3_home;
use crate::platform::process::{output_with_timeout, std_process_group_leader};

/// Virtual screen geometry (fixed, model-known coordinates).
const SCREEN_GEOMETRY: &str = "1280x800x24";
const SCREEN_DPI: u32 = 96;
/// Deadline for Xvfb to report its display number on fd 3.
const DISPLAYFD_DEADLINE: Duration = Duration::from_secs(5);
/// Deadline for the x11rb readiness poll after the display number is known.
const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounded wall clock for one xdotool input call (mouse/key/click shapes).
const INPUT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounded wall clock for one xdotool type chunk (200 chars at 12ms/char
/// ≈ 2.4 s, plus process startup on a loaded machine).
const TYPE_TIMEOUT: Duration = Duration::from_secs(15);
/// The type chunk bound: `type` runs are capped at 200 chars so
/// a caller timeout stops zombie injection within one chunk. Independent of —
/// and deliberately NOT named like — the shared 64-char TYPE_CHUNK_CHARS in
/// platform/helpers.rs, because the xdotool call is one bounded subprocess
/// per chunk, not per-event hooks; the distinct name keeps the two constants
/// from being swapped by a careless import.
const XDOTOOL_TYPE_CHUNK_CHARS: usize = 200;
/// Inter-key delay for `xdotool type`, in MILLISECONDS (xdotool's `type
/// --delay` takes ms; 12 = 12ms per typed character, so a full 200-char chunk
/// costs ≈2.4s — the budget behind [`TYPE_TIMEOUT`]).
const TYPE_DELAY_MS: &str = "12";
/// Delay between the clicks of one multi-click (`--repeat`).
const MULTI_CLICK_DELAY_MS: &str = "40";
/// X auth protocol served by Xvfb's `-auth` file.
const AUTH_PROTOCOL_NAME: &[u8] = b"MIT-MAGIC-COOKIE-1";
/// X11 `FamilyLocal` (X.h): auth entries for local (unix socket) connections.
const FAMILY_LOCAL: u16 = 256;
/// Session dir layout: `~/.pinvou3/computer-use/vd/<name>/pidfile.json` plus
/// the cookie file — `Xauthority` inside it, or `xauth_pinvou3-vd-<name>`
/// under `$XDG_RUNTIME_DIR` when that exists ([`authority_file_path`]).
const AUTHORITY_FILE_NAME: &str = "Xauthority";
/// File-name prefix of a cookie file relocated out of the session dir (the
/// session dir's own name follows it). `$XDG_RUNTIME_DIR` is the one place
/// both plain and snap-confined X clients may read the cookie from: the
/// session dir is a dot-directory of `$HOME` (denied by the snap `home`
/// interface), the snap `x11` interface grants
/// `owner /run/user/[0-9]*/xauth_* r` under the runtime dir (KDE's Xwayland
/// auth naming — the one rule this relocation rides; the same plug snippet
/// also grants `.Xauthority` and mutter patterns), and `snap run` relocates
/// an unreadable XAUTHORITY only when it sits under `/tmp`. The prefix is
/// that glob; the session name keeps concurrent sessions apart.
const RELOCATED_AUTHORITY_PREFIX: &str = "xauth_pinvou3-";
const PIDFILE_NAME: &str = "pidfile.json";
const VD_ROOT_SUBPATH: [&str; 2] = ["computer-use", "vd"];
/// WM candidates, first found wins; absence is fine (noted in capabilities).
const WM_CANDIDATES: [&str; 6] = ["mutter", "openbox", "xfwm4", "marco", "fluxbox", "i3"];
/// The fd Xvfb writes its display number to (`-displayfd 3`).
const DISPLAYFD: i32 = 3;
/// Bounded reap grace after a SIGKILL (same budget as platform::process).
const REAP_GRACE: Duration = Duration::from_secs(2);
/// SIGTERM grace before the teardown falls back to SIGKILL: Xvfb exits on
/// SIGTERM immediately and cleans its `/tmp/.X11-unix` socket on that path;
/// one second is generous for a server that answers TERM by design.
const TEARDOWN_TERM_GRACE: Duration = Duration::from_secs(1);
/// SIGTERM grace for the sweep kills (external-process context, liveness
/// observed via /proc): same discipline as [`TEARDOWN_TERM_GRACE`], half
/// the budget because these paths also run at app exit.
const SWEEP_TERM_GRACE: Duration = Duration::from_millis(500);
/// Grace for the WM management verification: the WM must publish the EWMH
/// `_NET_SUPPORTING_WM_CHECK` marker on the root within this budget or the
/// session continues WM-less (see [`Self::verify_wm_management`]).
const WM_CHECK_GRACE: Duration = Duration::from_secs(3);
/// fd 3 read chunk; the display number line is a handful of bytes.
const DISPLAYFD_CHUNK: usize = 16;
/// Bound on the displayfd read buffer: Xvfb writes exactly `"%d\n"` (a few
/// bytes), so anything larger is not a writer worth buffering — the deadline
/// below cannot fire while a hostile/buggy writer keeps producing bytes
/// without a newline.
const DISPLAYFD_MAX_OUTPUT: usize = 64;
/// Cap for error-message subprocess stderr excerpts.
const STDERR_EXCERPT_CHARS: usize = 200;
/// How long `open_app` watches a just-spawned app for an exit before it
/// counts as running. Long enough for a launcher to refuse the environment
/// and quit — snap's launcher exits in ~50 ms, an X server refusal in ~150
/// ms — short enough not to visibly delay a healthy launch.
const OPEN_EARLY_EXIT_WINDOW: Duration = Duration::from_millis(1500);
/// Poll step of the early-exit watch.
const OPEN_WATCH_POLL: Duration = Duration::from_millis(20);
/// After an early exit, how long the stderr pipe may keep yielding bytes
/// before the note is cut (a writer the app handed its stderr on keeps the
/// pipe open).
const OPEN_STDERR_SETTLE: Duration = Duration::from_millis(300);
/// Bytes of the app's stderr kept while watching; the note quotes the tail.
const OPEN_STDERR_TAIL_BYTES: usize = 2048;
/// Round-2 review (J P2 + zhuowp P2): one [`drain_available`] pass reads at
/// most this many chunks before returning "pipe still open" so the watch
/// loop's launch deadline, time limits and cancellation stay observable
/// against an always-ready producer (O_NONBLOCK bounds blocking, not work).
const DRAIN_PASS_MAX_CHUNKS: usize = 64;
static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Availability probe (cheap, no side effects)
// ---------------------------------------------------------------------------

/// Cheap probe: required binaries findable on PATH (pure stat walk, NO shell,
/// NO spawn). Missing → `Unavailable` naming the distro packages. The optional
/// WM is NOT part of availability (absent WM = still available, noted in
/// capabilities).
pub(crate) fn probe() -> VirtualAvailability {
    match missing_required_binaries(find_on_path) {
        Some(detail) => VirtualAvailability::Unavailable { detail },
        None => VirtualAvailability::Available,
    }
}

/// Pure probe core: maps a binary-presence lookup to the verdict detail
/// (`None` = everything present). Kept separate from the PATH walk so the
/// package-name wording is unit-testable without machine state.
fn missing_required_binaries(lookup: impl Fn(&str) -> bool) -> Option<String> {
    let missing: Vec<&str> = ["Xvfb", "xdotool"]
        .into_iter()
        .filter(|binary| !lookup(binary))
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "the isolated virtual display needs Xvfb and xdotool; missing: {}. \
         Install the distro packages `xvfb` and `xdotool` \
         (e.g. `sudo apt install xvfb xdotool` or the equivalent for your distribution).",
        missing.join(", ")
    ))
}

/// `which`-style PATH probe without spawning anything: the first PATH entry
/// containing an executable regular file named `name` wins. A name with a path
/// separator is never resolved through PATH (mirrors exec semantics).
fn find_on_path(name: &str) -> bool {
    find_on_path_full(name).is_some()
}

/// The same PATH walk returning the RESOLVED path of the first executable
/// match. Spawning goes through this resolved path — never through a bare
/// name — so there is no exec-time PATH re-search: probe and spawn share
/// this one walk, and the resolved path is re-verified executable at spawn
/// resolution. This is PATH-ENTRY identity (the app's own prepended user
/// dirs are searched first): swapping the FILE at the resolved path between
/// resolution and exec would require write access to its directory, which
/// is already same-user privilege.
fn find_on_path_full(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if crate::platform::filesystem::is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// First available WM candidate (`None` = run WM-less; noted in capabilities).
fn find_wm() -> Option<&'static str> {
    WM_CANDIDATES.into_iter().find(|wm| find_on_path(wm))
}

// ---------------------------------------------------------------------------
// Xauthority file format
// ---------------------------------------------------------------------------

/// One binary Xauthority entry (the file may hold several; we write exactly
/// one). Format (XauWriteAuth): each field is `u16be length | bytes`, fields
/// in order family, address, number, name, data. `family` = 256
/// (`FamilyLocal`), `address` = hostname ASCII, `number` = display number
/// ASCII, `name` = `MIT-MAGIC-COOKIE-1`, `data` = the RAW 16 cookie bytes
/// (see the module docs for the raw-vs-hex decision).
fn build_xauthority_entry(
    family: u16,
    address: &[u8],
    number: &[u8],
    name: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(2 + 4 * (2 + address.len() + number.len() + name.len() + data.len()));
    out.extend_from_slice(&family.to_be_bytes());
    for field in [address, number, name, data] {
        out.extend_from_slice(&(field.len() as u16).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// 16 cookie bytes from /dev/urandom. `fs::read` is forbidden here on purpose:
/// /dev/urandom never reaches EOF, so only a bounded `read_exact` is correct.
fn generate_cookie() -> Result<[u8; 16], ComputerUseError> {
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|error| ComputerUseError::failed(format!("cannot open /dev/urandom: {error}")))?;
    let mut cookie = [0u8; 16];
    file.read_exact(&mut cookie)
        .map_err(|error| ComputerUseError::failed(format!("cannot read /dev/urandom: {error}")))?;
    Ok(cookie)
}

/// The machine hostname as the Xauthority `FamilyLocal` address. Falls back to
/// the empty address on failure (the server matches entries by name+data only,
/// so a cookie-carrying client still authenticates — the readiness poll keeps
/// working; it is the Xlib-file-reading consumers, xdotool and opened apps,
/// that would fail to select the entry and answer explicit errors).
fn local_hostname() -> String {
    let mut buffer = vec![0u8; 256];
    // SAFETY: gethostname writes at most buffer.len() bytes into the buffer
    // and NUL-terminates within it; the pointer cast only widens the type.
    let ok =
        unsafe { libc::gethostname(buffer.as_mut_ptr().cast::<libc::c_char>(), buffer.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = buffer
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

// ---------------------------------------------------------------------------
// Pidfile
// ---------------------------------------------------------------------------

/// The crash-sweep record, written to `<session dir>/pidfile.json`
/// IMMEDIATELY after each Xvfb spawn (before readiness) and rewritten whenever
/// an open_app child joins. Field names are frozen: the startup sweep reads
/// files written by a previous (possibly older) build.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PidFile {
    /// The Xvfb process (group leader).
    xvfb_pid: u32,
    /// The optional window manager (group leader), `null` when WM-less.
    wm_pid: Option<u32>,
    /// The X display string, e.g. `":42"`. `""` in the post-spawn
    /// pre-readiness form (the number is only known after `-displayfd`).
    display: String,
    /// Path of the 0600 cookie file: in the session dir, or relocated under
    /// `$XDG_RUNTIME_DIR` ([`authority_file_path`]) — the sweep removes a
    /// relocated one itself, the dir removal covers the in-dir form.
    auth_path: String,
    /// Group-leader pids of every `open_app` application. The WM is NOT in
    /// this list — it is `wm_pid`: Stop must not wind the WM down (it is
    /// part of the display, not an agent-opened app).
    children: Vec<u32>,
    /// Per-child kill identity (the pid-recycling gate): argv[0] file name
    /// and kernel start time at record time. Optional and written only when
    /// non-empty so the frozen-shape files stay byte-stable for empty
    /// lists; an older build's pidfile (children without detail) cannot be
    /// verified, and the sweep then skips those kills — the safe direction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children_detail: Vec<ChildRecord>,
    /// Kernel start time of `xvfb_pid` at record time (the recycling-proof
    /// identity — the argv[0] role check alone cannot tell a recycled pid
    /// running the USER'S own same-named Xvfb/WM apart from ours). `None` =
    /// not recorded (older build) or unreadable at record time: the sweep
    /// skips that kill, the safe direction, exactly like unverified
    /// children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    xvfb_starttime: Option<u64>,
    /// Same identity for `wm_pid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wm_starttime: Option<u64>,
    /// Wall-clock stamp of the LAST pidfile write (the file is rewritten on
    /// every child/WM record and wind-down, so after a mid-session rewrite
    /// this is a bookkeeping time, not the original spawn time — diagnostic
    /// only, never read by any kill path).
    started_at: u64,
}

/// One recorded `open_app` child with everything needed to kill it safely
/// after a restart: a pid number can be recycled between the crash and the
/// sweep, but the recycled process can neither reproduce the recorded
/// program name (argv[0] file name) nor the recorded kernel start time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChildRecord {
    pid: u32,
    /// argv[0] file name at spawn time (basename; the model may pass a path).
    program: String,
    /// /proc/<pid>/stat field 22 (start time in clock ticks after boot),
    /// read while the held `Child` still pinned the pid (before the reaper
    /// hand-off); 0 = unreadable at record time. A genuinely 0 start time
    /// (a process spawned in the kernel's first scheduler tick) is
    /// practically unreachable for a mid-session open, and the mismatch
    /// direction skips the kill either way.
    starttime: u64,
}

// ---------------------------------------------------------------------------
// The backend
// ---------------------------------------------------------------------------

/// The virtual X11 stack owned by one backend instance. All OS objects live on
/// the computer_use worker thread (same affinity rule as the other backends).
pub(crate) struct VirtualX11Backend {
    /// Session dir (0700) under `~/.pinvou3/computer-use/vd/`; removed on Drop.
    session_dir: PathBuf,
    /// The RAW 16 auth cookie bytes (wire form; also stored raw in the file).
    cookie: [u8; 16],
    /// Xauthority `FamilyLocal` address (the machine hostname).
    hostname: String,
    /// The 0600 cookie file — inside [`Self::session_dir`], or relocated
    /// under `$XDG_RUNTIME_DIR` ([`authority_file_path`]).
    auth_path: PathBuf,
    /// The cookie file lives OUTSIDE the session dir, so the dir removal
    /// alone would strand it: Drop removes it itself. Decided once at
    /// creation (the runtime dir is probed then, never re-read at teardown).
    authority_relocated: bool,
    /// The display string (`":N"`), known only after the displayfd read.
    display: String,
    /// The Xvfb child; held so death is detectable via `try_wait` (reaping
    /// zombies as a side effect) and killable on teardown.
    xvfb: Option<Child>,
    /// The optional WM child (same reasons as [`Self::xvfb`]).
    wm: Option<Child>,
    /// The WM binary chosen at creation (re-spawned by lazy restarts).
    wm_program: Option<&'static str>,
    /// A previously-managed WM has DIED mid-session (flipped only by
    /// [`Self::detect_dead_wm`], never by the spawn-time degradations that
    /// never managed anything). The target note grows by one appended
    /// sentence so the tool layer's late-delta channel delivers the change
    /// to the model — the once-per-session notes list was already spent by
    /// then (R13: a WM death used to leave windows decoration-less with no
    /// model-facing explanation). Atomic for the same reason as the macOS
    /// stack's `park_failed`: the note is read from `&self`.
    wm_lost: std::sync::atomic::AtomicBool,
    /// Identity records of `open_app` children (mirrored into the pidfile).
    /// The WM is deliberately absent: `release_os_grant` winds THIS list
    /// down, and the WM belongs to the display (kept alive across Stop;
    /// only the teardown paths kill it, via the held `wm` handle).
    children: Vec<ChildRecord>,
    /// Resolved absolute path of xdotool (probe-what-you-spawn: the binary
    /// that answered the availability probe is exactly the one invoked for
    /// every input action — the app's own PATH additions cannot substitute
    /// it). Resolved once at creation.
    xdotool_path: PathBuf,
    /// Advisories for the action just executed, drained by the tool layer
    /// onto that action's success receipt (the shared `take_warnings`
    /// channel; today only `open_app`'s early-exit note). They ride the
    /// receipt — never an `Err`, which the audit log stores verbatim —
    /// because the note quotes the opened program's own output, which may
    /// echo its model-supplied name and arguments.
    warnings: Vec<String>,
    /// Request-scoped cancel flag (see the trait docs).
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Bounded ownership for the surviving-descendant stderr drain workers
    /// (round-7 review P2x2): a handed-off app that outlives its launcher
    /// keeps writing diagnostics to the app's stderr pipe, so the reader is
    /// retained in an OWNED worker instead of being dropped at leader exit
    /// (a dropped read end would kill the app's next write with SIGPIPE) or
    /// left detached (an early-exiting launcher's quiet successor would
    /// otherwise retain a thread and a pipe that Stop never sees). The
    /// registry is pruned of finished workers on every push, Stop cancels
    /// and joins it, and Drop cancels without joining (teardown must not
    /// block on an app that is still running).
    stderr_drains: Arc<std::sync::Mutex<StderrDrainRegistry>>,
}

/// One owned stderr drain worker plus its cancellation flag. See
/// [`VirtualX11Backend::stderr_drains`].
struct StderrDrain {
    cancel: Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl StderrDrain {
    fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
    }
}

/// The backend's drain registry plus its lifecycle fence (round-9 review
/// P2): a detached reaper can finish reaping its leader AFTER Stop or Drop
/// swept the registry, and a registration arriving then must not
/// resurrect an uncancelled worker — `closed` rejects (and immediately
/// cancels) every registration that lands past the sweep.
///
/// `load` is the single open-capacity authority (round-9 review P2, the
/// reservation model): every admitted open takes exactly one reservation
/// at the gate, in the same locked critical section that checks the cap;
/// the handoff decision point converts it into a published worker (the
/// count does not change) or releases it when no worker will exist; a
/// finished worker's prune releases it; and Stop's rotation retires the
/// whole generation's reservations together with the registry. This
/// closes the leader-death -> worker-publish window where neither
/// `children` nor `workers` could observe the retained load and an open
/// at the cap boundary could over-admit — at the cost of a dead leader
/// briefly still holding its slot until its handoff decides.
#[derive(Default)]
struct StderrDrainRegistry {
    closed: bool,
    workers: Vec<StderrDrain>,
    load: usize,
}

/// Lock the drain registry, surviving a poisoned mutex (the worker body
/// performs reads only; a poisoned registry still needs prune/push/join to
/// keep its ownership contract).
fn lock_stderr_drains(
    drains: &std::sync::Mutex<StderrDrainRegistry>,
) -> std::sync::MutexGuard<'_, StderrDrainRegistry> {
    drains
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Prune finished workers and release their reservations (their pipe hit
/// EOF: the retained work they covered is done). The caller holds the
/// registry lock; past the lifecycle fence there is nothing left to
/// account. Returns the count of the still-active workers.
fn prune_finished_and_release_locked(registry: &mut StderrDrainRegistry) -> usize {
    if registry.closed {
        return 0;
    }
    let before = registry.workers.len();
    registry.workers.retain(|worker| !worker.is_finished());
    registry.load = registry
        .load
        .saturating_sub(before - registry.workers.len());
    registry.workers.len()
}

/// Release one open-capacity reservation: the launch failed after
/// admission, or the handoff decided no drain worker will exist (every
/// writer already gone inside the settle/poll window, or the worker spawn
/// failed). A no-op past the lifecycle fence — Stop/Drop already retired
/// the whole generation's reservations together with the registry.
fn release_stderr_drain_slot(drains: &std::sync::Mutex<StderrDrainRegistry>) {
    let mut registry = lock_stderr_drains(drains);
    if registry.closed {
        return;
    }
    registry.load = registry.load.saturating_sub(1);
}

/// Prune finished workers and record a new one. Repeated opens must not
/// accumulate finished handles: every push first drops the workers whose
/// thread has already exited (their pipe hit EOF, releasing their
/// reservations), and an incoming handle that is ITSELF already finished
/// is dropped instead of appended, its reservation released with it — the
/// registry holds at most the still-writing survivors. The push CONVERTS
/// the caller's outstanding admission reservation into this worker: it
/// adds no load of its own, and every caller (the early-exit handoff and
/// the post-reap handoff) holds exactly one from passing the open gate.
fn record_stderr_drain(drains: &std::sync::Mutex<StderrDrainRegistry>, drain: StderrDrain) {
    let mut registry = lock_stderr_drains(drains);
    if registry.closed {
        // Lifecycle fence: past Stop/Drop the sink contract is gone; the
        // worker is cancelled immediately (its next pass check ends it) and
        // the handle is dropped detached. The admission reservation it
        // carried is retired with the closed generation.
        drain
            .cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
        return;
    }
    prune_finished_and_release_locked(&mut registry);
    if !drain.is_finished() {
        registry.workers.push(drain);
    } else {
        registry.load = registry.load.saturating_sub(1);
    }
}

/// Cancel every drain worker and join it. Each worker checks the flag
/// between bounded passes, so the join completes within one pass of the
/// flag (never an unbounded wait). The fence closes: registrations landing
/// after this sweep are cancelled on arrival.
fn cancel_and_join_stderr_drains(drains: &std::sync::Mutex<StderrDrainRegistry>) {
    let mut registry = lock_stderr_drains(drains);
    registry.closed = true;
    for drain in registry.workers.iter() {
        drain
            .cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    for mut drain in registry.workers.drain(..) {
        if let Some(worker) = drain.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Cancel every drain worker without joining. Drop must stay
/// non-blocking: a handed-off app may legitimately outlive the backend, so
/// the workers are only told to stop (their next pass check ends them) and
/// the handles are dropped detached. The fence closes with the sweep.
fn cancel_stderr_drains_without_join(drains: &std::sync::Mutex<StderrDrainRegistry>) {
    let mut registry = lock_stderr_drains(drains);
    registry.closed = true;
    for drain in registry.workers.iter() {
        drain
            .cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    registry.workers.clear();
}

/// Spawn the owned bounded drain worker for one app's stderr pipe.
/// Non-blocking fd + [`drain_stderr_bounded`]: the pipe is drained (a
/// surviving writer never sees a closed read end) until every writer is
/// gone (EOF), Stop cancels the worker, or the pass budget throttles the
/// loop.
fn spawn_stderr_drain_worker(
    mut stderr: Option<ChildStderr>,
) -> std::io::Result<(
    Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<()>,
)> {
    if let Some(stderr) = stderr.as_mut() {
        set_fd_nonblocking(stderr.as_raw_fd());
    }
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let worker = std::thread::Builder::new()
        .name("cu-vd-app-stderr".to_string())
        .spawn(move || drain_stderr_bounded(stderr, &flag))?;
    Ok((cancel, worker))
}

impl VirtualX11Backend {
    /// Build the whole stack: session dir, cookie, Xauthority, Xvfb, readiness
    /// poll, optional WM. Any failure after the Xvfb spawn tears down what was
    /// spawned; the leftover session dir is removed by the Drop of the
    /// partially built backend.
    fn new() -> Result<Self, ComputerUseError> {
        if let VirtualAvailability::Unavailable { detail } = probe() {
            // The dispatch probe said available but the binaries disappeared:
            // answer with the actionable detail, not a generic failure.
            return Err(ComputerUseError::unavailable(detail));
        }
        // Everything fallible that does NOT need the session dir resolves
        // first: the dir is removed on Drop, but Drop only runs for a
        // constructed value — a `?` after `fresh_session_dir()` and before
        // the struct literal exists would leak the dir forever (the sweep
        // deliberately skips pidfile-less dirs, so nothing would clean it).
        let xdotool_path = find_on_path_full("xdotool").ok_or_else(|| {
            // The dispatch probe verified xdotool minutes earlier; a miss here
            // means it vanished — answer with the actionable install hint.
            ComputerUseError::unavailable(missing_required_binaries(find_on_path).unwrap_or_else(
                || "xdotool is not on PATH; install the `xdotool` package".to_string(),
            ))
        })?;
        let cookie = generate_cookie()?;
        let session_dir = fresh_session_dir()?;
        let hostname = local_hostname();
        let (auth_path, authority_relocated) =
            resolve_authority_path(&session_dir, &hostname, &cookie);
        let mut backend = Self {
            authority_relocated,
            auth_path,
            session_dir,
            cookie,
            hostname,
            display: String::new(),
            xvfb: None,
            wm: None,
            wm_program: find_wm(),
            wm_lost: std::sync::atomic::AtomicBool::new(false),
            xdotool_path,
            children: Vec::new(),
            warnings: Vec::new(),
            cancel: None,
            stderr_drains: Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
        };
        backend.spawn_stack()?;
        Ok(backend)
    }

    /// Spawn the display stack into the existing session dir. On any error
    /// everything spawned so far is killed (the session dir itself survives a
    /// respawn-path failure so the next lazy attempt can reuse it; the
    /// creation path cleans it up via Drop).
    fn spawn_stack(&mut self) -> Result<(), ComputerUseError> {
        // The exit-time sweep removes the session dir while this worker may
        // still be serving an action; a respawn into a removed dir would
        // strand unrecorded processes (the pidfile write would strand an
        // unsweepable Xvfb: the next startup sweep deliberately skips
        // pidfile-less dirs — the spawn-path write fails the respawn for
        // the already-removed-dir case; the narrow interleaving where the
        // sweep removes the dir AFTER a successful respawn write can still
        // strand that new server, since a dying process never Drops the
        // backend — no wider lock exists across the two paths today).
        // Failing the action explicitly is the honest outcome of an app
        // that is shutting down anyway.
        if !self.session_dir.exists() {
            return Err(ComputerUseError::failed(
                "the virtual display session dir is gone (the app is shutting \
                 down); not respawning the display stack",
            ));
        }
        if let Err(error) = self.spawn_stack_inner() {
            self.kill_recorded_processes();
            return Err(error);
        }
        Ok(())
    }

    fn spawn_stack_inner(&mut self) -> Result<(), ComputerUseError> {
        // 1. Xauthority must exist before the spawn: Xvfb's `-auth` file is
        //    loaded by the server during startup. The display number is not
        //    known yet, so this first write carries a placeholder number
        //    (harmless server-side: the server matches entries by name+data
        //    only); it is rewritten with the real number below, before any
        //    client connects.
        self.write_xauthority("")?;
        // 2. Spawn Xvfb with -displayfd 3 (it picks a free display number and
        //    prints it on our socketpair write end).
        let read_end = self.spawn_xvfb()?;
        // 3. Pidfile IMMEDIATELY after the successful spawn (before the
        //    display number and before readiness): a crash anywhere from here
        //    on leaves a sweepable record. The write is
        //    load-bearing here (unlike the mid-session rewrites): a failure
        //    would strand an unsweepable Xvfb, so it fails the spawn —
        //    the caller's error arm tears the just-spawned server down.
        self.write_pidfile()?;
        // 4. Read ":N" (accepting the bare "N" form) from the displayfd.
        let number = match read_display_number(&read_end) {
            Ok(number) => number,
            Err(error) => {
                drop(read_end);
                return Err(error);
            }
        };
        drop(read_end);
        self.display = format!(":{number}");
        // 5. Rewrite the Xauthority with the real number (Xlib clients select
        //    entries by (family, address, number)) and refresh the pidfile.
        self.write_xauthority(&number.to_string())?;
        self.write_pidfile()?;
        // 6. Readiness: poll an x11rb connection until the server answers.
        self.wait_ready()?;
        // 7. Optional WM, first candidate found at creation time. Best-effort:
        //    a WM spawn failure downgrades to the WM-less note, it never
        //    fails a session that already has a working display. On the
        //    respawn path this also kills + reaps the previous WM handle
        //    (inside spawn_wm).
        self.spawn_wm();
        // 7b. Respawn path only: the apps of the DEAD server are gone with
        //    it (mainstream toolkits exit when they lose their X connection;
        //    raw-X11 stragglers stay recorded and are wind down later by the
        //    identity-gated kill paths). Prune the verified-dead
        //    pids BEFORE the pidfile rewrite below, so the crash sweep never
        //    targets a since-recycled pid number (MINOR-2).
        self.prune_dead_children();
        self.write_pidfile()?;
        Ok(())
    }

    /// Spawn Xvfb (process group leader, null stdio, displayfd 3 = dup2 of a
    /// socketpair write end) and return the read end for the display-number
    /// line.
    fn spawn_xvfb(&mut self) -> Result<UnixStream, ComputerUseError> {
        let (read_end, write_end) = UnixStream::pair().map_err(|error| {
            ComputerUseError::failed(format!(
                "cannot create the Xvfb displayfd socketpair: {error}"
            ))
        })?;
        // Spawn the RESOLVED probe path, never a bare name: the spawn and the
        // probe run the SAME full PATH walk (see find_on_path_full), so under
        // a stable PATH the binary that answered the probe is the binary that
        // runs. A vanished binary answers explicitly instead of falling
        // through to exec's PATH search.
        let xvfb_path = find_on_path_full("Xvfb").ok_or_else(|| {
            ComputerUseError::unavailable(
                missing_required_binaries(find_on_path).unwrap_or_else(|| {
                    "Xvfb is not on PATH; install the `xvfb` package".to_string()
                }),
            )
        })?;
        let mut command = Command::new(&xvfb_path);
        command
            .args([
                "-displayfd",
                &DISPLAYFD.to_string(),
                "-screen",
                "0",
                SCREEN_GEOMETRY,
                "-dpi",
                &SCREEN_DPI.to_string(),
                "-noreset",
                "-nolisten",
                "tcp",
                "-auth",
            ])
            .arg(&self.auth_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std_process_group_leader(&mut command);
        let write_fd = write_end.as_raw_fd();
        // SAFETY: runs between fork and exec in the Xvfb child only. dup2
        // copies the socketpair write end onto fd 3; the explicit F_SETFD
        // clear covers the oldfd==newfd case (dup2 keeps CLOEXEC there) and
        // is a no-op otherwise, so fd 3 survives the exec.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(write_fd, DISPLAYFD) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                let flags = libc::fcntl(DISPLAYFD, libc::F_GETFD);
                if flags != -1 {
                    let _ = libc::fcntl(DISPLAYFD, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        let child = command
            .spawn()
            .map_err(|error| ComputerUseError::failed(format!("cannot spawn Xvfb: {error}")))?;
        self.xvfb = Some(child);
        // The child owns fd 3 now; the parent write end closes when this
        // function returns, so the display-number read sees prompt EOF if
        // the server dies before writing.
        Ok(read_end)
    }

    /// Poll an x11rb connection until the server answers or the deadline
    /// passes. A timeout is `Unavailable` so the creation-time caller sees a
    /// fallback-able verdict instead of a generic failure.
    fn wait_ready(&self) -> Result<(), ComputerUseError> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let mut last_error = String::from("no connection attempt finished");
        while Instant::now() < deadline {
            match self.try_connect() {
                Ok(_) => return Ok(()),
                Err(error) => {
                    last_error = error.to_string();
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Err(ComputerUseError::unavailable(format!(
            "the isolated virtual display ({SCREEN_GEOMETRY}) did not become ready \
             within {}s: {last_error}",
            READY_TIMEOUT.as_secs()
        )))
    }

    /// Spawn the optional WM into the display (best-effort; a failure is
    /// logged and the session continues WM-less). The candidate name is
    /// resolved through the probe PATH walk first (probe-what-you-spawn).
    fn spawn_wm(&mut self) {
        let Some(program) = self.wm_program else {
            return;
        };
        // A lazy respawn leaves the previous WM handle behind, pointing at
        // the dead server. Kill and reap it BEFORE the overwrite: a bare
        // `self.wm = Some(child)` would drop the old Child un-waited and leak
        // it as a zombie (MINOR-2). The kill is safe by construction whether
        // or not the old WM has exited yet: the held, still-unreaped `Child`
        // handle pins the pid (we are the only reaper, so the kernel cannot
        // recycle the number while we hold it). Immediate SIGKILL rather
        // than the TERM-first wind-down: only the X server owns socket
        // cleanup, which this path never touches, and a WM whose server just
        // died is on its way out anyway.
        if let Some(mut old) = self.wm.take() {
            kill_pid_tree(old.id());
            let _ = old.wait_timeout(REAP_GRACE);
        }
        let Some(wm_path) = find_on_path_full(program) else {
            log::warn!(
                "[computer_use] virtual display: window manager '{program}' was found at \
                 probe time but is gone from PATH; continuing without a WM"
            );
            self.wm_program = None;
            return;
        };
        let mut command = Command::new(&wm_path);
        // mutter ≥ 3.30 defaults to its Wayland-compositor mode when invoked
        // bare; `--x11` is what selects the X11 window-manager mode this
        // stack needs. Without it, a Wayland host's mutter runs as a nested
        // compositor of the USER'S session (a raw libwayland client falls
        // back to the runtime-dir `wayland-0` socket, see apply_open_env) —
        // a visible window on the user's desktop — and an X11 host's mutter
        // never manages our display at all, silently disabling the WM
        // feature while `wm_program` still claims it. Older mutter builds
        // without the flag exit on the unknown option; the management check
        // below downgrades to the honest WM-less state instead of keeping a
        // non-functional WM.
        for arg in wm_spawn_args(program) {
            command.arg(arg);
        }
        command
            .env("DISPLAY", &self.display)
            .env("XAUTHORITY", &self.auth_path)
            // Keep GTK-based WMs (mutter/marco/xfwm4) on the X11 backend.
            .env("GDK_BACKEND", "x11")
            // Same session-bus discipline as opened apps (apply_open_env): a
            // D-Bus-heavy WM (mutter is the first candidate) must not query
            // or own names on the USER'S real session bus. EWMH window
            // management itself is X11-property based and needs no session
            // bus; WM features that do degrade on a dead address are the
            // disclosed trade (isolation holds either way).
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.session_dir.join("bus").display()),
            )
            // Same env discipline as xdotool/opened apps: the WM must not
            // pick up the host's Wayland session.
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std_process_group_leader(&mut command);
        match command.spawn() {
            Ok(child) => {
                self.wm = Some(child);
                // Record the WM in the pidfile IMMEDIATELY, BEFORE the
                // management grace below: the grace runs up to
                // [`WM_CHECK_GRACE`] (3 s), and a crash inside that window
                // must leave a pidfile whose `wm_pid` the startup sweep can
                // see (the sweep reads pidfiles, not our memory — before
                // this early write a just-spawned WM was invisible to it
                // until the grace finished; R11 minor). The WM is recorded
                // ONLY via `wm_pid`/the held handle — never in `children`:
                // the release path winds the children down while the WM
                // must stay alive with the display (trait contract: a
                // re-granted session keeps a managed display).
                if !self.record_spawned_wm() {
                    return;
                }
                log::info!(
                    "[computer_use] virtual display: window manager '{program}' started on {}",
                    self.display
                );
                self.verify_wm_management(program);
            }
            Err(error) => {
                log::warn!(
                    "[computer_use] virtual display: window manager '{program}' failed to start \
                     ({error}); continuing without a WM"
                );
                // Symmetric with the vanished-binary path above: a WM that
                // cannot spawn must not keep `wm_program` claiming a managed
                // display (and re-attempting on every lazy respawn).
                self.wm_program = None;
            }
        }
    }

    /// Record the just-spawned WM in the pidfile (the spawn-path write: a
    /// failure here is NOT warn-only, because the whole point of the early
    /// write is crash-sweep visibility — a WM that cannot be recorded would
    /// be unsweepable). Returns `false` when the rewrite failed; the caller
    /// (`spawn_wm`) then winds the WM down and continues WM-less, the same
    /// honest degradation as a WM that never takes management. The held,
    /// unreaped handle pins the pid, so the caller's `terminate_then_kill`
    /// is safe. Split from `spawn_wm` so the record-first contract is
    /// drivable — and pinnable — without faking a PATH-resolvable WM.
    fn record_spawned_wm(&mut self) -> bool {
        if self.write_pidfile().is_ok() {
            return true;
        }
        log::warn!(
            "[computer_use] virtual display: cannot record the window manager in the \
             pidfile; winding it down and continuing without a WM"
        );
        if let Some(mut wm) = self.wm.take() {
            terminate_then_kill(&mut wm, TEARDOWN_TERM_GRACE);
        }
        self.wm_program = None;
        false
    }

    /// Verify the spawned WM actually took management of the display (EWMH:
    /// the root's `_NET_SUPPORTING_WM_CHECK` marker must appear within
    /// [`WM_CHECK_GRACE`]). A WM can exit immediately (an unknown flag on an
    /// old mutter) or start in a mode that never manages this X server;
    /// without this check the capabilities notes would keep claiming a
    /// managed (decorated, placed) display while windows stay raw. A WM that
    /// dies LATER is caught by [`Self::detect_dead_wm`] on the entry check.
    /// On failure the WM is wound down and the session continues WM-less —
    /// the same honest degradation as an absent candidate.
    fn verify_wm_management(&mut self, program: &str) {
        if self.wm.is_none() {
            return;
        }
        let deadline = Instant::now() + WM_CHECK_GRACE;
        let mut ok = false;
        // Whether the loop itself observed the WM's death: `try_wait` reaps
        // the zombie as a side effect, releasing the pid for kernel
        // recycling — after that observation the handle must be DROPPED
        // (never signaled by number), the same invariant `server_alive` and
        // [`Self::detect_dead_wm`] follow. Only a handle whose process was
        // alive at the last observation reaches `terminate_then_kill` (a
        // held, unreaped zombie still pins that pid).
        let mut observed_dead = false;
        while Instant::now() < deadline {
            // Died before taking management? A wait error is NOT death on
            // its own — re-confirm through /proc, the same rule
            // [`Self::server_alive`] and [`Self::detect_dead_wm`] follow.
            // Treating the error as death here would drop the held handle,
            // abandon a LIVE WM unrecorded anywhere (the pidfile rewrite
            // drops its record) and drop the managed-display claim while it
            // may still be managing the display.
            let dead = self
                .wm
                .as_mut()
                .is_some_and(|child| match child.try_wait() {
                    Ok(Some(_)) => true,
                    Err(_) => !process_runs(child.id()),
                    Ok(None) => false,
                });
            if dead {
                observed_dead = true;
                break;
            }
            if self.root_has_ewmh_manager() {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if ok {
            return;
        }
        if observed_dead {
            log::warn!(
                "[computer_use] virtual display: window manager '{program}' exited before \
                 taking management of {}; continuing without a WM",
                self.display
            );
            self.wm = None;
            self.wm_program = None;
            self.write_pidfile_warn();
            return;
        }
        log::warn!(
            "[computer_use] virtual display: window manager '{program}' did not take \
             management of {} within {}s (it exited, or it never manages this display); \
             winding it down and continuing without a WM",
            self.display,
            WM_CHECK_GRACE.as_secs()
        );
        if let Some(mut wm) = self.wm.take() {
            terminate_then_kill(&mut wm, TEARDOWN_TERM_GRACE);
        }
        self.wm_program = None;
        self.write_pidfile_warn();
    }

    /// True once the display's root window carries a
    /// `_NET_SUPPORTING_WM_CHECK` property — the EWMH "a window manager is
    /// active" marker, set by every EWMH-compliant WM on the root it
    /// manages. Connection or protocol failures answer `false`; the caller
    /// polls, so a server that is momentarily unreachable just costs the
    /// loop a tick.
    fn root_has_ewmh_manager(&self) -> bool {
        let Ok((connection, screen)) = self.try_connect() else {
            return false;
        };
        let Some(root) = connection.setup().roots.get(screen).map(|info| info.root) else {
            return false;
        };
        let atom = match connection
            .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        {
            Some(reply) => reply.atom,
            None => return false,
        };
        connection
            .get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.value_len > 0)
    }

    /// Record one `open_app` child (pidfile rewrite). The identity captured
    /// here (program basename + kernel start time) is what lets every kill
    /// path verify the pid before firing — a recycled pid number matches
    /// neither and is skipped instead of killed. The start time arrives
    /// pre-read from the caller (taken while the held `Child` still pinned
    /// the pid, before the reaper hand-off — the R12 ordering fix), not
    /// from a fresh `/proc` read here.
    fn record_child(&mut self, program: &str, pid: u32, starttime: u64) {
        let record = ChildRecord {
            pid,
            program: basename_of(program).to_string(),
            starttime,
        };
        self.children.push(record);
        self.write_pidfile_warn();
    }

    /// The `open` entry's bounded-launch gate (R8 minor): refuse to launch
    /// past [`MAX_OPEN_CHILDREN`]. The error names no program (redaction
    /// contract). Split from `open_app` so the cap is drivable — and
    /// pinnable — without spawning Xvfb; the decision itself is the shared
    /// [`open_capacity_rejected`] (one pinned home for the cap semantic on
    /// every stack).
    /// Round-9 review P2, the reservation model: the capacity authority is
    /// the drain registry's `load`, and the whole decision — prune finished
    /// workers (releasing their reservations), read the outstanding load,
    /// take exactly one reservation for this launch — happens inside ONE
    /// critical section on that registry. Every admitted launch is covered
    /// by its reservation from admission through the reaper handoff, so the
    /// leader-death -> worker-publish window (a reaped leader whose worker
    /// is not yet published) can no longer make two observations disagree
    /// and over-admit past the cap. A dead leader briefly still holds its
    /// slot until its handoff decides — never double-counted, and released
    /// the moment the handoff knows. `children` is pruned beside it for
    /// kill/pidfile truthfulness only; it no longer feeds the cap.
    fn ensure_open_capacity(&mut self) -> Result<(), ComputerUseError> {
        self.prune_dead_children();
        let mut registry = lock_stderr_drains(&self.stderr_drains);
        if registry.closed {
            // Generation retired (Stop rotated the registry / Drop): no
            // retained load is left to count.
            return Ok(());
        }
        let active_workers = prune_finished_and_release_locked(&mut registry);
        // Round-9 review P2: outstanding diagnostic drains are load too —
        // each holds a thread and a pipe until its last writer exits — and
        // since the reservation model the load covers the whole retained
        // set: published workers, live leaders, and launches in the handoff
        // window alike. Later opens reject while the session carries that
        // work instead of failing from unaccounted resources past a cap
        // that looked available. Diagnostics for still-running apps are
        // preserved — nothing here cancels anything.
        let recorded = registry.load;
        if open_capacity_rejected(recorded) {
            return Err(ComputerUseError::failed(if active_workers == 0 {
                format!(
                    "open: the session already has {MAX_OPEN_CHILDREN} apps recorded as \
                     running on the isolated display; stop the session or let some \
                     apps exit before opening more"
                )
            } else {
                format!(
                    "open: the session already carries {recorded} running apps and \
                     retained diagnostic drains on the isolated display (cap \
                     {MAX_OPEN_CHILDREN}); stop the session or let some apps exit \
                     before opening more"
                )
            }));
        }
        // Admit: exactly one reservation now covers this launch until its
        // handoff converts it into a published worker, releases it (no
        // worker will exist), or the generation's Stop rotation retires it.
        registry.load += 1;
        Ok(())
    }

    /// Drop recorded children that can no longer be verified (their /proc
    /// entry is gone or a zombie — dead, merely awaiting its detached reaper;
    /// or the pid number was recycled and no longer matches the recorded
    /// identity — unverifiable, hence unsafely killable). A server respawn
    /// implicitly kills every X client of the dead server; pruning keeps the
    /// recorded children truthful, and the pidfile catches up at the next
    /// write (record_child, the respawn spawn, the reaper-failure fallback).
    /// Called on the respawn path and at the open gate (the prune serves the
    /// kill/pidfile bookkeeping only — the capacity accounting lives in the
    /// drain registry's reservations, so a pruned record does not free a
    /// launch slot; the handoff decision does).
    fn prune_dead_children(&mut self) {
        let before = self.children.len();
        self.children.retain(child_identity_matches);
        if self.children.len() != before {
            log::info!(
                "[computer_use] virtual display: pruned {} dead/unverifiable child \
                 record(s)",
                before - self.children.len()
            );
        }
    }

    /// Serialize the current process state into `<session dir>/pidfile.json`.
    /// Returns the write error so the SPAWN path (`spawn_stack_inner`) can
    /// fail the session instead of leaving a live, unsweepable Xvfb behind —
    /// the startup/exit sweeps deliberately skip pidfile-less dirs, so a
    /// warn-only write there would strand a server with no crash-sweep
    /// record (the R10 review's respawn-vs-exit-sweep race). The `xvfb_pid
    /// = 0` shape (no held Xvfb — e.g. after a death observation dropped
    /// the handle and a later release rewrote the pidfile) is harmless on
    /// disk: the sweep's role gate reads `/proc/0/cmdline`, fails, and
    /// skips.
    fn write_pidfile(&self) -> Result<(), ComputerUseError> {
        let file = PidFile {
            xvfb_pid: self.xvfb.as_ref().map(Child::id).unwrap_or(0),
            wm_pid: self.wm.as_ref().map(Child::id),
            display: self.display.clone(),
            auth_path: self.auth_path.display().to_string(),
            children: self.children.iter().map(|r| r.pid).collect(),
            children_detail: self.children.clone(),
            // Same record-time identity as `children_detail`: unreadable at
            // record time answers None, which the sweep can never verify —
            // the safe skip direction.
            xvfb_starttime: self
                .xvfb
                .as_ref()
                .and_then(|child| process_starttime(child.id())),
            wm_starttime: self
                .wm
                .as_ref()
                .and_then(|child| process_starttime(child.id())),
            started_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|age| age.as_secs())
                .unwrap_or(0),
        };
        let path = self.session_dir.join(PIDFILE_NAME);
        let json = serde_json::to_string(&file).map_err(|error| {
            ComputerUseError::failed(format!("cannot serialize the pidfile: {error}"))
        })?;
        // Atomic write within the same directory (staged temp file,
        // fsync, rename): a truncate-in-place write that dies midway
        // (crash, ENOSPC) would leave a malformed pidfile the crash
        // sweep cannot parse — exactly the record the file exists to
        // preserve. The private variant keeps the file 0600, matching
        // the Xauthority next to it (the session dir is 0700 already).
        crate::platform::filesystem::atomic_write_private(&path, json.as_bytes()).map_err(|error| {
            ComputerUseError::failed(format!("cannot write {}: {error}", path.display()))
        })
    }

    /// Warn-only variant for the mid-session rewrite sites (open path, WM
    /// wind-down, child-list refresh): the in-memory records still drive
    /// every in-process kill path, so a failed rewrite only widens the
    /// crash-sweep blind spot for THIS session — not worth failing a live
    /// action over. The spawn path uses [`Self::write_pidfile`] directly.
    fn write_pidfile_warn(&self) {
        if let Err(error) = self.write_pidfile() {
            log::warn!(
                "[computer_use] virtual display: cannot update the pidfile (the crash \
                 sweep will not know this session): {error}"
            );
        }
    }

    /// Write the 0600 Xauthority file for `number` ("" = placeholder).
    fn write_xauthority(&mut self, number: &str) -> Result<(), ComputerUseError> {
        let entry = build_xauthority_entry(
            FAMILY_LOCAL,
            self.hostname.as_bytes(),
            number.as_bytes(),
            AUTH_PROTOCOL_NAME,
            &self.cookie,
        );
        let (auth_path, authority_relocated) = write_xauthority_with_fallback(
            &self.auth_path,
            self.authority_relocated,
            &self.session_dir,
            &entry,
        )?;
        self.auth_path = auth_path;
        self.authority_relocated = authority_relocated;
        Ok(())
    }

    /// One x11rb connection to the virtual display with our cookie. Fresh
    /// connection per call: nothing to invalidate when the server restarts.
    fn try_connect(&self) -> Result<(RustConnection, usize), ComputerUseError> {
        let parsed = parse_display(Some(&self.display)).map_err(|error| {
            ComputerUseError::failed(format!("cannot parse the virtual display string: {error}"))
        })?;
        let screen = usize::from(parsed.screen);
        let mut last_error = None;
        // The display is local by construction (this process spawned the
        // Xvfb behind a private cookie), so only the unix-socket address is
        // ever ours. x11rb's parse of ":N" also yields a localhost-TCP
        // fallback address, and trying it after a socket failure could let
        // a capture silently read a DIFFERENT local server that happens to
        // listen on 6000+N and accept unauthenticated connections — fail
        // closed on the socket instead (R13).
        for address in parsed.connect_instruction() {
            let ConnectAddress::Socket(_) = &address else {
                continue;
            };
            match DefaultStream::connect(&address) {
                Ok((stream, _peer)) => {
                    let connection = RustConnection::connect_to_stream_with_auth_info(
                        stream,
                        screen,
                        AUTH_PROTOCOL_NAME.to_vec(),
                        self.cookie.to_vec(),
                    )
                    .map_err(|error| {
                        ComputerUseError::failed(format!(
                            "the virtual display server rejected the connection: {error}"
                        ))
                    })?;
                    return Ok((connection, screen));
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(ComputerUseError::failed(format!(
            "cannot reach the virtual display server on {}: {}",
            self.display,
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "no connect address".to_string())
        )))
    }

    /// Cheap server liveness probe: `try_wait` on the held Xvfb child (reaps
    /// the zombie as a side effect). An errored wait is re-confirmed through
    /// `/proc` before counting as dead.
    ///
    /// A death observation DROPS the held handle: `try_wait` released the
    /// zombie, so the pid is free for kernel recycling and the handle no
    /// longer pins it. Keeping it would let the teardown kills
    /// ([`Self::kill_recorded_processes`] → `terminate_then_kill`) fire by
    /// number against a process that merely inherited the pid. The pidfile
    /// keeps the recorded identity for the crash sweep, which verifies the
    /// role and start time through `/proc` before any signal and skips a
    /// dead pid safely.
    fn server_alive(&mut self) -> bool {
        let dead = match self.xvfb.as_mut() {
            Some(child) => match child.try_wait() {
                // Reaped exit: definitely dead.
                Ok(Some(_)) => true,
                Ok(None) => false,
                // A spurious wait error must not drop the held handle for a
                // LIVE server — dropping it orphaned the real Xvfb (no
                // teardown kill, no pidfile record pointing at it) and the
                // next ensure_server respawned a SECOND server into the same
                // session dir (R12). Re-confirm through /proc; an unreadable
                // entry keeps the old treat-as-dead direction.
                Err(_) => !process_runs(child.id()),
            },
            // No held handle = no live server (the drop happens at the death
            // observation below; callers treat this as the respawn/death
            // contract requires).
            None => true,
        };
        if dead && self.xvfb.is_some() {
            log::warn!("[computer_use] virtual display: the Xvfb server exited");
            self.xvfb = None;
        }
        !dead
    }

    /// Entry check for every action: when the server died since the last
    /// action, attempt ONE lazy respawn with the stored spawn parameters
    /// (at most one attempt per call; a failed respawn answers
    /// `Unavailable` with the reason).
    fn ensure_server(&mut self) -> Result<(), ComputerUseError> {
        if self.server_alive() {
            self.detect_dead_wm();
            return Ok(());
        }
        log::warn!(
            "[computer_use] virtual display: the Xvfb server exited; attempting one restart"
        );
        self.spawn_stack().map_err(|error| {
            ComputerUseError::unavailable(format!(
                "the isolated virtual display could not be restarted: {error}; \
                 the virtual target is unavailable for this action — check that the \
                 `xvfb` package works on this machine and retry"
            ))
        })
    }

    /// A WM that died since the last action must not keep the managed-display
    /// story alive: flip to the WM-less state (the same degradation as an
    /// absent candidate) so `capabilities` stops claiming placement and
    /// decorations. `try_wait` reaps the zombie as a side effect; an errored
    /// wait is re-confirmed through `/proc` before the handle is dropped —
    /// the same spurious-error discipline as [`Self::server_alive`] (a live
    /// WM whose wait errored would otherwise be abandoned running). The
    /// spawn-time counterpart is [`Self::verify_wm_management`].
    fn detect_dead_wm(&mut self) {
        let dead = self
            .wm
            .as_mut()
            .is_some_and(|child| match child.try_wait() {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(_) => !process_runs(child.id()),
            });
        if dead {
            log::warn!(
                "[computer_use] virtual display: the window manager exited; continuing \
                 without a WM (windows will be unmanaged)"
            );
            self.wm = None;
            self.wm_program = None;
            // Mid-session death must reach the model, not only the log: the
            // once-per-session notes list was already spent on the first
            // successful action, so grow the target note by one appended
            // sentence (prefix-stable, the shape the late-delta channel
            // watches) instead of relying on the notes list (R13).
            self.wm_lost.store(true, Ordering::Relaxed);
            self.write_pidfile_warn();
        }
    }

    /// Wrap an action failure: when the Xvfb process is gone, the failure IS
    /// the server death — answer the explicit `Failed` contract (the next
    /// action performs the one lazy respawn). The message also states that
    /// the opened apps died with the server (X clients cannot rely on their
    /// server surviving — mainstream toolkits exit on connection loss), so
    /// the model re-opens what it needs instead of discovering an empty
    /// desktop through screenshots.
    fn classify_failure(&mut self, error: ComputerUseError) -> ComputerUseError {
        if !self.server_alive() {
            return ComputerUseError::failed(format!(
                "{error}; the isolated virtual display server (Xvfb) has exited — \
                 the next action will attempt one automatic restart, and any apps \
                 opened on the display are gone; open them again before interacting"
            ));
        }
        error
    }

    /// Kill everything recorded in the backend (children → WM → Xvfb), reap
    /// the held child handles, and clear the records. Child kills go through
    /// the pid-recycling identity gate (a number alone is not an identity);
    /// the WM/Xvfb kills are exempt because a HELD handle keeps its pid
    /// pinned — the kernel releases the pid only when the zombie is reaped,
    /// and [`Self::server_alive`] drops the handle at that exact moment, so
    /// a handle that reaches this fn was alive at the last observation and
    /// its (unreaped) zombie pins the pid in between. The WM/Xvfb get a
    /// SIGTERM-first wind-down: an X server that exits on SIGTERM removes its
    /// own `/tmp/.X11-unix/X{n}` socket, which a SIGKILLed server cannot (the
    /// SWEEP's recorded Xvfb/WM kills are SIGTERM-first too, via /proc
    /// liveness; the sweep's open_app children are group-SIGKILLed outright
    /// on every path — see the module doc). SIGKILL follows only if the grace
    /// expires. All kills go through
    /// kill(2) (`kill_pid_tree` — group-wide, ESRCH-safe) — never an external
    /// kill binary (architecture guard).
    fn kill_recorded_processes(&mut self) {
        let children = std::mem::take(&mut self.children);
        kill_verified_children(&children);
        if let Some(mut wm) = self.wm.take() {
            terminate_then_kill(&mut wm, TEARDOWN_TERM_GRACE);
        }
        if let Some(mut xvfb) = self.xvfb.take() {
            terminate_then_kill(&mut xvfb, TEARDOWN_TERM_GRACE);
        }
        self.display = String::new();
    }

    /// Run one bounded xdotool call against the virtual display. Never
    /// `.output()` unbounded: the wait is bounded and kills the
    /// process on timeout (xdotool spawns no children, so the group-leader
    /// flag is belt-and-braces for the tree-kill variant).
    fn run_xdotool(&self, args: &[String], timeout: Duration) -> Result<String, ComputerUseError> {
        // The RESOLVED path stored at creation — the binary that answered the
        // probe is the one that drives input (never a PATH substitution).
        let mut command = Command::new(&self.xdotool_path);
        command.args(args);
        command
            .env("DISPLAY", &self.display)
            .env("XAUTHORITY", &self.auth_path)
            // A host Wayland session must not leak into the virtual target.
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET");
        let display = self.display.clone();
        let output = output_with_timeout(command, timeout).map_err(|error| {
            ComputerUseError::failed(format!("xdotool on {display} failed: {error}"))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr: String = stderr.chars().take(STDERR_EXCERPT_CHARS).collect();
            // The error text lands verbatim in the audit JSONL: a `type`
            // invocation carries the typed text (possibly a secret), so the
            // argv is rendered with that argument redacted.
            let args = render_xdotool_args_for_error(args);
            return Err(ComputerUseError::failed(format!(
                "xdotool {args} on {display} exited with status {}: {stderr}",
                output.status.code().unwrap_or(-1)
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Render the xdotool argv for an error message. Execution errors land
/// verbatim in the audit JSONL error field, so for `type` invocations the
/// text argument (potentially a typed secret, one call at a time) is replaced
/// by a length-only marker (`<N chars redacted>`), and for the
/// `key`/`keydown`/`keyup` family the chord string is masked the same way:
/// letters/digits ride it as their own keysym names (`p+a+s+s`), so a chord
/// used to spell out a secret character by character would otherwise leak
/// through a failing execution. The fixed multi-character vocabulary
/// (Return, F5, period, …) stays readable for debugging. Every other command
/// keeps its args visible (coordinates, button numbers — nothing sensitive).
/// Pure so the redaction shape is unit-pinned without a display.
fn render_xdotool_args_for_error(args: &[String]) -> String {
    match args.first().map(String::as_str) {
        Some("type") => render_type_args_for_error(args),
        Some("key") | Some("keydown") | Some("keyup") => args
            .iter()
            .map(|arg| mask_single_char_keysyms(arg))
            .collect::<Vec<_>>()
            .join(" "),
        _ => args.join(" "),
    }
}

/// The `type`-specific half of [`render_xdotool_args_for_error`]: everything
/// after `--` (or, defensively, after the subcommand) collapses to the
/// length-only marker.
fn render_type_args_for_error(args: &[String]) -> String {
    let text_chars: usize = match args.iter().position(|arg| arg == "--") {
        Some(index) => args[index + 1..]
            .iter()
            .map(|arg| arg.chars().count())
            .sum(),
        // Defensive: our `type` shape always carries `--`; without it the
        // whole tail after the subcommand is treated as the text.
        None => args[1..].iter().map(|arg| arg.chars().count()).sum(),
    };
    let head_len = args.iter().position(|arg| arg == "--").map_or(1, |i| i + 1);
    let marker = format!("<{text_chars} chars redacted>");
    let mut parts: Vec<&str> = args[..head_len].iter().map(String::as_str).collect();
    parts.push(&marker);
    parts.join(" ")
}

/// Mask every single-character alphanumeric keysym in a chord string
/// (`p+a+s+s` → `<1 char>+<1 char>+<1 char>+<1 char>`): those are exactly the
/// character-key names that can spell out typed text. Punctuation rides word
/// names (`period`, `exclam`, …) and named keys stay whole.
fn mask_single_char_keysyms(arg: &str) -> String {
    if !arg.contains('+') {
        return mask_keysym_part(arg).to_string();
    }
    arg.split('+')
        .map(mask_keysym_part)
        .collect::<Vec<_>>()
        .join("+")
}

fn mask_keysym_part(part: &str) -> &str {
    let single = part.chars().count() == 1;
    let alphanumeric = part
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if single && alphanumeric {
        "<1 char>"
    } else {
        part
    }
}

/// The backend dies: kill everything recorded, then remove the session dir.
impl Drop for VirtualX11Backend {
    fn drop(&mut self) {
        // Teardown ordering: children → WM → Xvfb, and the
        // session dir (which contains the pidfile) is removed only AFTER
        // every kill is attempted — a crash mid-teardown must leave the
        // pidfile behind so sweep_orphans can finish the job.
        self.kill_recorded_processes();
        // Round-7 review P2: cancel the diagnostic drain workers without
        // joining — a handed-off app may legitimately outlive the backend,
        // so teardown must not block on it; the workers end at their next
        // cancellation check and their handles are dropped detached.
        cancel_stderr_drains_without_join(&self.stderr_drains);
        // A cookie relocated out of the session dir is ours alone to
        // remove; the dir removal below covers the in-dir one. If that
        // removal FAILS, keep the pidfile (inside the session dir) — same
        // contract as the crash-mid-teardown note above — so sweep_orphans
        // retries the cookie and the dir instead of this teardown deleting
        // the only record that names the stranded 0600 secret.
        if self.authority_relocated {
            if let Err(error) = std::fs::remove_file(&self.auth_path) {
                log::warn!(
                    "[computer_use] virtual display: cannot remove the relocated cookie {} \
                     ({error}); leaving the session dir for the sweep to retry",
                    self.auth_path.display()
                );
                return;
            }
        }
        let _ = std::fs::remove_dir_all(&self.session_dir);
    }
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-pinned below)
// ---------------------------------------------------------------------------

/// The session-bus address every opened app is pointed at: a socket path
/// inside the session dir that nothing ever listens on.
fn redirected_session_bus_address(session_dir: &Path) -> String {
    format!("unix:path={}", session_dir.join("bus").display())
}

/// Assemble the child environment for a DIRECTLY spawned `open_app` program:
/// everything in [`apply_open_env_without_bus`], plus the D-Bus session-bus
/// redirection. Pure function of (command, display, auth, session_dir) so
/// the exact key set is unit-pinned.
fn apply_open_env(command: &mut Command, display: &str, auth_path: &Path, session_dir: &Path) {
    apply_open_env_without_bus(command, display, auth_path);
    // Session-bus redirection: without this, children inherit the app host's
    // DBUS_SESSION_BUS_ADDRESS (or resolve it via XDG_RUNTIME_DIR) and the
    // first `notify-send` from an opened app pops a notification on the
    // USER'S real desktop — breaking the isolation promise. The pointed-to
    // socket does not exist at launch, and libdbus/GDBus do NOT autolaunch a
    // private bus for an explicitly-set-but-unusable address (autolaunch
    // applies only when the address is UNKNOWN) — so session-bus-dependent
    // functionality of opened apps fails rather than getting a private bus.
    // That is the deliberate trade: isolation holds either way (nothing
    // reaches the user's real bus). XDG_RUNTIME_DIR is deliberately KEPT
    // (apps need it, e.g. for their own runtime state); the services it
    // hosts that have no env-var redirection (audio via the runtime-dir
    // sockets) are disclosed in the capabilities notes instead.
    command.env(
        "DBUS_SESSION_BUS_ADDRESS",
        redirected_session_bus_address(session_dir),
    );
}

/// The `open_app` environment minus the session-bus redirection: pin the
/// virtual display and force every toolkit to its X11 backend, REMOVE the
/// host Wayland session variables so a GUI app cannot escape onto the user's
/// session. Everything else is inherited. The bus is set separately because
/// a snap launch hands it to the APP only, not to the scope wrapper in front
/// of it ([`snap_scope_command`]).
fn apply_open_env_without_bus(command: &mut Command, display: &str, auth_path: &Path) {
    command.env("DISPLAY", display);
    command.env("XAUTHORITY", auth_path);
    command.env("GDK_BACKEND", "x11");
    command.env("QT_QPA_PLATFORM", "xcb");
    command.env("SDL_VIDEODRIVER", "x11");
    command.env("OZONE_PLATFORM", "x11");
    command.env("ELECTRON_OZONE_PLATFORM_HINT", "x11");
    command.env("LIBGL_ALWAYS_SOFTWARE", "1");
    // Wayland escape hatches: removing the session variables is NOT
    // sufficient by itself — a raw libwayland client with no WAYLAND_DISPLAY
    // falls back to the DEFAULT socket name (`wayland-0`) inside
    // XDG_RUNTIME_DIR, i.e. the user's compositor. The toolkit overrides
    // above (GDK/QT/SDL/OZONE) cover the mainstream stacks;
    // MOZ_ENABLE_WAYLAND and XDG_SESSION_TYPE are removed alongside so a
    // Gecko-based app cannot override the toolkit decision (a Firefox
    // launched with MOZ_ENABLE_WAYLAND=1 inherited would prefer Wayland and
    // land its window on the user's desktop even with the X11 overrides
    // set); a raw-libwayland app could still land a window on the user's
    // desktop. Disclosed in the capabilities notes.
    command.env_remove("WAYLAND_DISPLAY");
    command.env_remove("WAYLAND_SOCKET");
    command.env_remove("MOZ_ENABLE_WAYLAND");
    command.env_remove("XDG_SESSION_TYPE");
}

/// The directories `snap` populates with one launcher per installed snap:
/// Ubuntu's `/snap/bin`, and the snapd package layout used on Fedora/Arch
/// (whose PATH entries resolve `/var/lib/snapd/snap/bin` first).
const SNAP_BIN_DIRS: [&str; 2] = ["/snap/bin", "/var/lib/snapd/snap/bin"];

/// The snap a resolved `open_app` program is, named the way `snap run`
/// names it: `(instance, app)` → the security tag `snap.<instance>.<app>`.
///
/// `<launcher-dir>/<name>` entries are symlinks to `/usr/bin/snap`; the
/// multicall wrapper hands `<name>` to `snap run`, which splits it at the
/// FIRST `.` (`snap.SplitSnapApp`) and defaults the app to the instance name
/// (`chromium` → `snap.chromium.chromium`, `chromium.chromedriver` →
/// `snap.chromium.chromedriver`). The caller resolves a bare program name through
/// the same PATH walk the availability probe uses, and takes a path as given.
/// Anything not directly under one of [`SNAP_BIN_DIRS`] answers `None` — it
/// is not launched through `snap run`, so it needs no tracking scope.
///
/// Known gap, kept out of scope on purpose: a parallel-installed snap
/// (`firefox_roger`) would need `SplitSnapApp`'s `InstanceSnap` instance-key
/// stripping, which is not reimplemented here — such a snap derives a
/// mismatched tag, the scope-skip fails, and the launch dies at the launcher
/// with the early-exit note reporting it.
fn snap_launch_tag(resolved: &Path) -> Option<(String, String)> {
    let parent = resolved.parent()?;
    if !SNAP_BIN_DIRS.iter().any(|dir| parent == Path::new(dir)) {
        return None;
    }
    let name = resolved.file_name().and_then(std::ffi::OsStr::to_str)?;
    if name.is_empty() {
        return None;
    }
    let (instance, app) = name.split_once('.').unwrap_or((name, name));
    if instance.is_empty() || app.is_empty() {
        return None;
    }
    Some((instance.to_string(), app.to_string()))
}

/// The `open_app` command for a snap launcher: a `systemd-run --user --scope`
/// around the program, named after the security tag `snap run` will look for.
///
/// Why the scope: `snap run` (non-root) tracks every app in a transient
/// user scope it creates over the D-Bus SESSION bus before exec'ing the app
/// (`sandbox/cgroup.CreateTransientScopeForTracking`), and on newer snap
/// bases a tracking failure is fatal (the upstream gate sends `core26` and
/// any unlisted base to the fatal branch; the `core22`/`core24` desktop
/// bases log it best-effort) — `snap run` exits 46 "cannot track
/// application process" without ever starting the app. The redirected bus
/// the app must see ([`apply_open_env`]) is dead by design, so a snap handed
/// that environment died at the launcher: Ubuntu's default `chromium` and
/// `firefox` never appeared on the display. `snap run` skips its own scope
/// when the CALLER already sits in one named `snap.<tag>-*.scope`
/// (`ConfirmSystemdAppTracking`), so the engine creates it here — over the
/// engine's own working bus, which only `systemd-run` sees. The dead address
/// reaches the app alone: `env` sets it INSIDE the scope, right before the
/// exec chain that `systemd-run`, `env`, `snap run`, snap-confine and the
/// app all go through in place — `systemd-run --scope` moves its own process
/// into the new scope and execs rather than forking, so the app keeps the
/// one pid `open_app` records, reaps, watches and group-kills like any
/// direct launch. The app is not pointed at the user's bus — the only
/// address in its environment is the dead one — and the live
/// `xvfb_live_snap_app_*` test observes no socket to the real one across
/// the opened app's whole process tree. (A same-uid app that defies the
/// redirect and opens `$XDG_RUNTIME_DIR/bus` itself stays a pre-existing
/// exposure: the runtime dir is inherited by design, as `apply_open_env`
/// already discloses for the direct-spawn path.)
///
/// `None` when `systemd-run` or `env` is not on PATH: the caller then spawns
/// the program directly (the snap dies at its launcher as before, now with
/// the early-exit note saying why).
fn snap_scope_command(
    program: &Path,
    args: &[String],
    display: &str,
    auth_path: &Path,
    session_dir: &Path,
    tag: &(String, String),
    systemd_run: Option<PathBuf>,
    env: Option<PathBuf>,
) -> Option<Command> {
    let systemd_run = systemd_run?;
    let env = env?;
    // The hex tail keeps concurrent launches of one snap in separate scopes.
    let unit = format!("snap.{}.{}-{}", tag.0, tag.1, uuid::Uuid::new_v4().simple());
    let mut command = Command::new(systemd_run);
    command.args(snap_scope_argv(
        &unit,
        &env,
        &redirected_session_bus_address(session_dir),
        program,
        args,
    ));
    // Everything but the bus rides the environment `systemd-run` hands down.
    apply_open_env_without_bus(&mut command, display, auth_path);
    Some(command)
}

/// The argv of [`snap_scope_command`]: `systemd-run` creates the scope
/// named `snap.<tag>-<tail>` (it appends the `.scope` suffix) and runs
/// `env`, which points the app at the dead bus right before the exec chain
/// the launcher and the app go through in place. Pure, so the exact argv is
/// unit-pinned.
fn snap_scope_argv(
    unit: &str,
    env: &Path,
    bus_address: &str,
    program: &Path,
    args: &[String],
) -> Vec<String> {
    let mut argv = vec![
        "--user".to_string(),
        "--scope".to_string(),
        "--quiet".to_string(),
        format!("--unit={unit}"),
        "--".to_string(),
        env.display().to_string(),
        format!("DBUS_SESSION_BUS_ADDRESS={bus_address}"),
        program.display().to_string(),
    ];
    argv.extend(args.iter().cloned());
    argv
}

/// The extra argv a WM candidate needs. `mutter` ≥ 3.30 defaults to its
/// Wayland-compositor mode when invoked bare; `--x11` selects the X11
/// window-manager mode this stack needs (see the spawn-site comment for the
/// full failure shape). Pure so the exact spawn argv is unit-pinned —
/// dropping the flag is what silently disabled WM management on GNOME while
/// every other check stayed green (the display itself keeps working).
fn wm_spawn_args(program: &str) -> &'static [&'static str] {
    match program {
        "mutter" => &["--x11"],
        _ => &[],
    }
}

/// `open_app` program validation, mirroring the tool-layer bounds
/// (tool.rs `parse_action` "open"): non-empty and NUL-free (NUL cannot appear
/// in an argv entry on unix; spawn would fail with an obscure libc error).
fn validate_open_program(program: &str) -> Result<(), ComputerUseError> {
    if program.is_empty() {
        return Err(ComputerUseError::failed(
            "open: program must be a non-empty string (a bare name or an absolute path; \
             it is spawned directly, without a shell)",
        ));
    }
    if program.contains('\0') {
        return Err(ComputerUseError::failed(
            "open: program must not contain NUL characters",
        ));
    }
    Ok(())
}

/// `open_app` args validation (same NUL rule; length/count bounds are the
/// tool layer's job — the backend only rejects what cannot spawn).
fn validate_open_args(args: &[String]) -> Result<(), ComputerUseError> {
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err(ComputerUseError::failed(
            "open: args must not contain NUL characters",
        ));
    }
    Ok(())
}

/// The `Key` → xdotool keysym-name table. xdotool resolves each token via
/// `XStringToKeysym`, so this is the X keysym NAME (e.g. `Prior`, not
/// `PageUp`). Exhaustive over [`Key`] with NO wildcard arm: adding a variant
/// must fail to compile here until the mapping is written.
fn keysym_name(key: Key) -> Result<String, ComputerUseError> {
    let name: String = match key {
        Key::Control => "ctrl".to_string(),
        Key::Alt => "alt".to_string(),
        Key::Shift => "shift".to_string(),
        // macOS Cmd / Windows Win / Linux Super (same target as the Wayland
        // portal's 0xffeb Super_L).
        Key::Meta => "super".to_string(),
        Key::Enter => "Return".to_string(),
        Key::Escape => "Escape".to_string(),
        Key::Tab => "Tab".to_string(),
        Key::Space => "space".to_string(),
        Key::Backspace => "BackSpace".to_string(),
        Key::Delete => "Delete".to_string(),
        Key::Insert => "Insert".to_string(),
        Key::Up => "Up".to_string(),
        Key::Down => "Down".to_string(),
        Key::Left => "Left".to_string(),
        Key::Right => "Right".to_string(),
        Key::Home => "Home".to_string(),
        Key::End => "End".to_string(),
        Key::PageUp => "Prior".to_string(),
        Key::PageDown => "Next".to_string(),
        Key::Function(n) => match n {
            1..=12 => format!("F{n}"),
            _ => {
                return Err(ComputerUseError::unsupported(
                    "input",
                    format!("function key F{n} is out of the mappable range F1-F12"),
                ));
            }
        },
        Key::Char(c) => char_keysym_name(c)?,
    };
    Ok(name)
}

/// Keysym names for single-character keys. xdotool resolves letters/digits by
/// their own name; punctuation has dedicated keysym names. Unsupported
/// characters fail CLOSED without echoing the character: execution errors land
/// verbatim in the audit JSONL error field, so a secret typed one call at a
/// time must not leak through the error text (same rule as the Wayland path).
fn char_keysym_name(c: char) -> Result<String, ComputerUseError> {
    // Letters and digits are valid keysym names in their own right.
    if matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9') {
        return Ok(c.to_string());
    }
    let name = match c {
        '+' => "plus",
        '-' => "minus",
        ',' => "comma",
        '.' => "period",
        '/' => "slash",
        '?' => "question",
        '!' => "exclam",
        '@' => "at",
        '#' => "numbersign",
        '$' => "dollar",
        '%' => "percent",
        '^' => "asciicircum",
        '&' => "ampersand",
        '*' => "asterisk",
        '(' => "parenleft",
        ')' => "parenright",
        '[' => "bracketleft",
        ']' => "bracketright",
        '{' => "braceleft",
        '}' => "braceright",
        '<' => "less",
        '>' => "greater",
        '=' => "equal",
        ':' => "colon",
        ';' => "semicolon",
        '\'' => "apostrophe",
        '"' => "quotedbl",
        '`' => "grave",
        '~' => "asciitilde",
        '\\' => "backslash",
        '|' => "bar",
        '_' => "underscore",
        _ => {
            return Err(ComputerUseError::unsupported(
                "input",
                "this key character has no injectable keysym on the virtual display \
                 (printable ASCII only); use the type action for text input",
            ));
        }
    };
    Ok(name.to_string())
}

/// Build the `xdotool key` / `keydown` argument for a chord: modifiers first
/// (stable order), then the rest, joined with `+` (the form `key` interprets
/// as one combo).
fn format_chord(keys: &[Key]) -> Result<String, ComputerUseError> {
    let mut names = Vec::with_capacity(keys.len());
    for key in keys {
        names.push(keysym_name(*key)?);
    }
    let (modifiers, rest): (Vec<String>, Vec<String>) = names
        .into_iter()
        .partition(|name| matches!(name.as_str(), "ctrl" | "alt" | "shift" | "super"));
    let mut ordered = modifiers;
    ordered.extend(rest);
    Ok(ordered.join("+"))
}

/// Fail-closed charset gate for one already-split text chunk of `type_text`:
/// xdotool resolves each typed character via `XStringToKeysym`, which only
/// knows keysym NAMES — non-ASCII characters would be silently dropped
/// ("fake success"), so they are refused up front (same rationale as the
/// Wayland fail-closed path). Only [`TypeRun::Text`] chunks reach here, and
/// only AFTER `split_type_runs`: newlines/tabs are lifted into explicit
/// Return/Tab key clicks by the split and never see this gate.
fn validate_type_text(text: &str) -> Result<(), ComputerUseError> {
    if text.chars().all(|c| matches!(c, ' '..='~')) {
        return Ok(());
    }
    Err(ComputerUseError::unsupported(
        "input",
        "cannot type this text on the virtual display: xdotool silently drops characters \
         outside printable ASCII, so non-ASCII text would be lost; type ASCII text",
    ))
}

/// The `type_text` acceptance path, pure so the gate ORDER is unit-pinned:
/// split FIRST (newlines/tabs become explicit Return/Tab key-click runs),
/// THEN validate only the [`TypeRun::Text`] chunks against the printable-ASCII
/// gate. Validating the whole text before the split rejected every multi-line
/// input up front, leaving the Return/Tab arms of the executor unreachable —
/// the docs and tests claimed the opposite order.
fn plan_type_runs(text: &str) -> Result<Vec<TypeRun>, ComputerUseError> {
    // Fold CRLF/CR to '\n' first (shared helper, same reason as the physical
    // paths): a raw CR would submit twice.
    let text = normalize_typed_newlines(text);
    let runs = split_type_runs(&text, XDOTOOL_TYPE_CHUNK_CHARS);
    for run in &runs {
        if let TypeRun::Text(chunk) = run {
            validate_type_text(chunk)?;
        }
    }
    Ok(runs)
}

/// Convert one ZPixmap depth-24 GetImage reply (LSBFirst = BGRX bytes per
/// pixel) into RGBA with opaque alpha.
fn bgrx_to_rgba(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ComputerUseError> {
    let stride = width as usize * 4;
    let expected = stride.checked_mul(height as usize).ok_or_else(|| {
        ComputerUseError::failed("virtual display capture size overflows the address space")
    })?;
    if data.len() < expected {
        return Err(ComputerUseError::failed(format!(
            "virtual display capture is truncated: got {} bytes, expected {expected}",
            data.len()
        )));
    }
    let mut out = vec![0u8; expected];
    for y in 0..height as usize {
        let src = &data[y * stride..(y + 1) * stride];
        let dst = &mut out[y * stride..(y + 1) * stride];
        for (pixel, chunk) in src.chunks_exact(4).enumerate() {
            dst[pixel * 4] = chunk[2];
            dst[pixel * 4 + 1] = chunk[1];
            dst[pixel * 4 + 2] = chunk[0];
            dst[pixel * 4 + 3] = 255;
        }
    }
    Ok(out)
}

/// Read the display number Xvfb prints on the displayfd (`"%d\n"` per the
/// Xserver manual; the leading `:` form is accepted defensively). Bounded by
/// [`DISPLAYFD_DEADLINE`]: Xvfb writes the number once its sockets are set up.
fn read_display_number(mut stream: &UnixStream) -> Result<u16, ComputerUseError> {
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|error| {
            ComputerUseError::failed(format!("cannot arm the displayfd read timeout: {error}"))
        })?;
    let deadline = Instant::now() + DISPLAYFD_DEADLINE;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; DISPLAYFD_CHUNK];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buffer.contains(&b'\n') {
                    break;
                }
                return Err(ComputerUseError::unavailable(
                    "the Xvfb process closed the display fd before reporting a display \
                     number (it may have failed to start)",
                ));
            }
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                // Xvfb writes exactly "%d\n"; anything longer than a display
                // number is not a writer we should keep buffering from (the
                // deadline below only fires on WouldBlock/TimedOut, so a
                // newline-less gusher would otherwise grow the buffer
                // unboundedly past it).
                if buffer.len() > DISPLAYFD_MAX_OUTPUT {
                    return Err(ComputerUseError::failed(
                        "the Xvfb displayfd output is unreasonably large; \
                         refusing to buffer it",
                    ));
                }
                if buffer.contains(&b'\n') {
                    break;
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if Instant::now() >= deadline {
                    return Err(ComputerUseError::unavailable(format!(
                        "the Xvfb process did not report a display number within {}s",
                        DISPLAYFD_DEADLINE.as_secs()
                    )));
                }
            }
            Err(error) => {
                return Err(ComputerUseError::failed(format!(
                    "cannot read the Xvfb display number: {error}"
                )));
            }
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let number = text.trim().trim_start_matches(':');
    number.parse::<u16>().map_err(|_| {
        ComputerUseError::failed(format!(
            "the Xvfb displayfd output is not a display number: {:?}",
            text.chars().take(STDERR_EXCERPT_CHARS).collect::<String>()
        ))
    })
}

/// Where the session's cookie file lives: `Xauthority` in the session dir,
/// or `xauth_pinvou3-<session dir name>` under `XDG_RUNTIME_DIR` when that
/// names an existing directory.
///
/// The relocation exists for snap-confined apps (Ubuntu's default `chromium`
/// and `firefox`). Launched on the display they died on "Authorization
/// required" before drawing anything: the session dir is a dot-directory of
/// `$HOME`, which the snap `home` interface denies, and `snap run` copies an
/// unreadable XAUTHORITY to a readable place only when it sits under `/tmp`
/// (`cmd_run.go` `migrateXauthority`). Under the runtime dir the snap `x11`
/// interface allows the `xauth_*` name family, so the same 0600
/// file in the same 0700-protected directory class serves plain and
/// confined clients alike. Without a usable runtime dir (no systemd session)
/// the in-dir file stays: plain apps work as before, confined ones fail
/// with the early-exit note instead of a silent black screen.
///
/// Residue windows (bounded): a crash before the first pidfile write, or a
/// runtime-dir change before a crash sweep, can strand such a cookie where
/// no sweep names it; `/run/user/<uid>` is a tmpfs wiped at logout, which
/// caps the residue's lifetime.
/// Round-2 review (zhuowp P2): resolve the cookie path with a WRITE probe —
/// the runtime dir can pass the [`dir_is_writable`] check yet fail the real
/// write (a full filesystem on the login runtime dir while the session fs is
/// writable), which used to abort the whole display stack for ordinary
/// non-Snap apps. The relocation is optional: a failed probe write falls
/// back to the private in-session path (the probe writes the same
/// placeholder entry the spawn writes first, so the success path is the
/// normal flow; the failure path leaves nothing behind).
/// Writes one Xauthority entry at the preferred (possibly relocated) path;
/// when that write fails and the cookie WAS relocated, retries at the
/// private session path and reports the final `(path, relocated)` state so
/// the caller can keep its authority state consistent. (Round-7 review P2:
/// the relocation's filesystem can fail AFTER the creation-time probe
/// succeeded — a runtime tmpfs filling up, quota — while the private
/// session dir stays writable; the display must fall back instead of
/// failing ordinary non-Snap app startup, and lazy restarts must keep the
/// fallback available through the same helper.)
fn write_xauthority_with_fallback(
    preferred: &Path,
    authority_relocated: bool,
    session_dir: &Path,
    entry: &[u8],
) -> Result<(PathBuf, bool), ComputerUseError> {
    write_xauthority_with_fallback_using(
        preferred,
        authority_relocated,
        session_dir,
        entry,
        crate::platform::filesystem::atomic_write_private,
    )
}

/// Write seam for [`write_xauthority_with_fallback`]: the production call
/// passes [`crate::platform::filesystem::atomic_write_private`], while tests
/// can fail only the preferred write to pin the fallback cleanup call site.
fn write_xauthority_with_fallback_using<F>(
    preferred: &Path,
    authority_relocated: bool,
    session_dir: &Path,
    entry: &[u8],
    write: F,
) -> Result<(PathBuf, bool), ComputerUseError>
where
    F: Fn(&Path, &[u8]) -> std::io::Result<()>,
{
    match write(preferred, entry) {
        Ok(()) => Ok((preferred.to_path_buf(), authority_relocated)),
        Err(preferred_error) if authority_relocated => {
            let in_dir = session_dir.join(AUTHORITY_FILE_NAME);
            write(&in_dir, entry).map_err(|fallback_error| {
                ComputerUseError::failed(format!(
                    "cannot write the virtual display Xauthority file: preferred \
                     {preferred_error}; session fallback {fallback_error}"
                ))
            })?;
            log::warn!(
                "[computer_use] virtual display: relocated cookie write failed \
                 ({preferred_error}); the display cookie falls back to {}",
                in_dir.display()
            );
            // A prior successful write can leave the stale relocated cookie
            // behind; the session now tracks only the in-dir path, so Drop
            // and the crash sweep would never reclaim the old 0600 file.
            // Best-effort removal here (failure is a disclosed residue, not
            // a fallback failure). Unlike Drop and sweep_orphans, which keep
            // the pidfile so a later pass retries the unlink, this path drops
            // the stale location from session state; a failed unlink is
            // unrecoverable by design and the file remains until the runtime
            // tmpfs is cleared at logout.
            cleanup_stale_relocated_cookie(preferred);
            Ok((in_dir, false))
        }
        Err(error) => Err(ComputerUseError::failed(format!(
            "cannot write the virtual display Xauthority file: {error}"
        ))),
    }
}

fn cleanup_stale_relocated_cookie(preferred: &Path) {
    match std::fs::remove_file(preferred) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            // No sweeper reclaims this path after the pidfile points at the
            // in-dir cookie; it is cleared only when the runtime tmpfs goes
            // away at logout, not by any later cleanup pass.
            log::warn!(
                "[computer_use] virtual display: cannot remove stale relocated cookie {} \
                 after fallback ({error}); it remains until the runtime tmpfs is cleared \
                 at logout",
                preferred.display()
            );
        }
    }
}

fn resolve_authority_path(session_dir: &Path, hostname: &str, cookie: &[u8]) -> (PathBuf, bool) {
    let in_dir = session_dir.join(AUTHORITY_FILE_NAME);
    let relocated = authority_file_path(session_dir);
    if relocated == in_dir {
        return (in_dir, false);
    }
    let probe = build_xauthority_entry(
        FAMILY_LOCAL,
        hostname.as_bytes(),
        b"",
        AUTH_PROTOCOL_NAME,
        cookie,
    );
    match crate::platform::filesystem::atomic_write_private(&relocated, &probe) {
        Ok(()) => (relocated, true),
        Err(error) => {
            log::warn!(
                "[computer_use] virtual display: cannot write the relocated cookie {} ({error});                  using the private session path instead",
                relocated.display()
            );
            (in_dir, false)
        }
    }
}

fn authority_file_path(session_dir: &Path) -> PathBuf {
    let in_session_dir = session_dir.join(AUTHORITY_FILE_NAME);
    let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return in_session_dir;
    };
    let runtime_dir = PathBuf::from(runtime_dir);
    // Never created on demand: a runtime dir this process would have to
    // make is not the login session's, and the sweep could not tell its
    // cookie files from anyone else's. And only one this process can write:
    // an unwritable runtime dir would fail the cookie write, and with it the
    // whole display stack — the in-dir cookie keeps plain apps working there.
    // XDG also requires an absolute path: a relative one would make every
    // consumer (cookie write, `-auth`, Drop, the sweep's parent compare)
    // resolve against the engine's CWD, which is nobody's contract.
    if !runtime_dir.is_absolute() || !runtime_dir.is_dir() || !dir_is_writable(&runtime_dir) {
        return in_session_dir;
    }
    // The dir name is `vd-<millis>-<counter>` by construction (a valid file
    // name); a non-UTF-8 or rootless name keeps the in-dir file.
    let Some(name) = session_dir.file_name().and_then(std::ffi::OsStr::to_str) else {
        return in_session_dir;
    };
    runtime_dir.join(format!("{RELOCATED_AUTHORITY_PREFIX}{name}"))
}

/// Whether this process may create files in the existing directory `dir`
/// (`access(2)` with the real uid/gid, so a set-id host does not fool it).
fn dir_is_writable(dir: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated C string that outlives the
    // call; access(2) only inspects path metadata and touches no memory.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// Whether `path` is a cookie file this module could have relocated: a
/// direct child of the CURRENT `XDG_RUNTIME_DIR` carrying the relocation
/// prefix. The sweep acts on a path read back from disk, so it deletes only
/// what matches this shape — a pidfile that names any other file is left
/// for its owner.
fn is_relocated_authority_path(path: &Path) -> bool {
    let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    if path.parent() != Some(Path::new(&runtime_dir)) {
        return false;
    }
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|name| {
            name.len() > RELOCATED_AUTHORITY_PREFIX.len()
                && name.starts_with(RELOCATED_AUTHORITY_PREFIX)
        })
}

/// Create `~/.pinvou3/computer-use/vd/<uniq>/` with 0700.
fn fresh_session_dir() -> Result<PathBuf, ComputerUseError> {
    let mut root = pinvou3_home();
    for part in VD_ROOT_SUBPATH {
        root.push(part);
    }
    std::fs::create_dir_all(&root).map_err(|error| {
        ComputerUseError::failed(format!("cannot create {}: {error}", root.display()))
    })?;
    // The root itself gets 0700 too (best-effort): a umask-0 host would
    // otherwise leave it world-listable, exposing the session dir NAMES
    // (timestamp + counter — no cookie/pidfile content, those live in the
    // 0700 leaf). Cosmetic hardening, not a content boundary.
    let _ = try_make_private_dir(&root);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_millis())
        .unwrap_or(0);
    for _ in 0..16 {
        let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("vd-{millis}-{counter:04x}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                try_make_private_dir(&dir).map_err(|error| {
                    // A chmod failure must not leak the empty dir: Drop never
                    // runs for an unconstructed backend and the sweep
                    // deliberately skips pidfile-less dirs, so nothing else
                    // would ever remove it (the leak class the constructor
                    // comment names).
                    let _ = std::fs::remove_dir(&dir);
                    ComputerUseError::failed(format!(
                        "cannot restrict the virtual display session dir: {error}"
                    ))
                })?;
                return Ok(dir);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(ComputerUseError::failed(format!(
                    "cannot create the virtual display session dir: {error}"
                )));
            }
        }
    }
    Err(ComputerUseError::failed(
        "cannot create the virtual display session dir: name collisions persisted \
         (the clock is not advancing?)",
    ))
}

// ---------------------------------------------------------------------------
// Backend trait implementation
// ---------------------------------------------------------------------------

/// The model-facing `Capabilities.target_note` string, assembled by a pure
/// helper so the test module can pin the real text the model receives (the
/// macOS/Windows stack shape). The raw-Wayland escape sentence in
/// particular was only pinned by the env-gated live test before — deleting
/// it used to pass every non-live CI leg silently.
fn capability_target_note(display: &str) -> String {
    format!(
        "isolated virtual display (Xvfb {display}): screenshots and input stay inside \
         the virtual screen, and apps (via open) stay inside it too unless such \
         an app speaks raw Wayland directly (beyond the redirected toolkits), \
         in which case its window could reach the user's compositor; stopping \
         the session closes the apps opened on it, and those apps run with \
         normal user file and network access and may reach shared session \
         services (e.g. audio and camera) unless their environment is \
         scrubbed"
    )
}

/// The target note plus the mid-session WM-death disclosure. Pure so the
/// test module can pin the appended sentence; the tool layer's late-delta
/// channel delivers it to the model on the next action when
/// [`VirtualX11Backend::detect_dead_wm`] flips the flag mid-session (the
/// same shape as the macOS stack's `park_failed` append).
fn capability_target_note_with(wm_lost: bool, display: &str) -> String {
    let mut note = capability_target_note(display);
    if wm_lost {
        note.push_str(
            "; the window manager that was managing this display has \
             exited mid-session — application windows now appear without \
             decorations and are no longer placed or managed",
        );
    }
    note
}

/// The model-facing isolation-disclosure note: stopping winds down the
/// opened apps (with the group-escape exception), unredirectable shared
/// session services, the disconnected D-Bus session bus, and the
/// raw-Wayland escape. Pure so the test module can pin the real text —
/// the R10 review corrected the group-escape wording: ANY app that leaves
/// its launched process group escapes the group kill, not only a
/// double-fork daemon (a shell's job-control setpgid does too), and the
/// pin keeps the sentence from regressing to the narrower claim.
fn capability_isolation_notes() -> String {
    "stopping the session (Stop button, grant revoke, master switch off) winds \
     down the apps opened on the virtual display — they are ended as a \
     group without a grace period, so unsaved work inside them is lost — \
     except an app that leaves \
     its launched process group (a double-fork daemon, or a shell's \
     job-control setpgid) escapes even that group kill; \
     apps opened there may still reach shared session services of the user's \
     login session that the environment cannot redirect (e.g. audio and \
     camera via the runtime-dir sockets), their D-Bus session bus is disconnected \
     (bus-dependent features fail rather than getting a private bus) while the \
     machine-wide D-Bus system bus stays reachable (polkit still gates \
     privileged operations), and an \
     app speaking raw Wayland (beyond the redirected toolkits) could still \
     reach the user's compositor through the default runtime-dir socket"
        .to_string()
}

impl ComputerUseBackend for VirtualX11Backend {
    fn capabilities(&self) -> Capabilities {
        let mut notes = Vec::new();
        if self.wm_program.is_none() {
            notes.push(format!(
                "no window manager on the virtual display (candidates: {}): applications \
                 appear without decorations and are not placed or managed",
                WM_CANDIDATES.join(", ")
            ));
        }
        notes.push(
            "ui_tree and element actions are unavailable: the accessibility stack does \
             not target the virtual display; use screenshots and coordinates"
                .to_string(),
        );
        // Isolation disclosures (truthful residuals) — assembled by the pure
        // helper so the test module can pin the real text (same shape as the
        // target note below).
        notes.push(capability_isolation_notes());
        Capabilities {
            screenshot: true,
            input: true,
            ui_tree: false,
            notes: notes.join("; "),
            target: DisplayTarget::Virtual,
            target_note: capability_target_note_with(
                self.wm_lost.load(Ordering::Relaxed),
                if self.display.is_empty() {
                    "screen"
                } else {
                    &self.display
                },
            ),
        }
    }

    fn capture(&mut self) -> Result<Capture, ComputerUseError> {
        self.ensure_server()?;
        self.capture_inner()
            .map_err(|error| self.classify_failure(error))
    }

    fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
        self.ensure_server()?;
        let result = self.cursor_position_inner();
        result.map_err(|error| self.classify_failure(error))
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        let result = self
            .run_xdotool(
                &[
                    "mousemove".to_string(),
                    "--sync".to_string(),
                    x.to_string(),
                    y.to_string(),
                ],
                INPUT_TIMEOUT,
            )
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        // count: 1 = single, 2 = double, 3 = triple (trait contract).
        let repeat = count.max(1).to_string();
        let result = self
            .run_xdotool(
                &[
                    "click".to_string(),
                    "--repeat".to_string(),
                    repeat,
                    "--delay".to_string(),
                    MULTI_CLICK_DELAY_MS.to_string(),
                    xdotool_button(button).to_string(),
                ],
                INPUT_TIMEOUT,
            )
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn mouse_down(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        let result = self
            .run_xdotool(
                &["mousedown".to_string(), xdotool_button(button).to_string()],
                INPUT_TIMEOUT,
            )
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        // Emergency cleanup posts MouseUp control requests for unpressed
        // buttons; on a dead server those must stay the harmless no-op that
        // contract promises — lazily respawning a whole Xvfb stack (seconds
        // of spawn work, on a detached thread) to deliver an up for a button
        // a fresh server cannot have held helps nothing. A live server keeps
        // the normal path (including the dead-WM flip in the entry check).
        if !self.server_alive() {
            return Ok(());
        }
        self.ensure_server()?;
        let result = self
            .run_xdotool(
                &["mouseup".to_string(), xdotool_button(button).to_string()],
                INPUT_TIMEOUT,
            )
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        self.move_to(from.0, from.1)?;
        self.run_xdotool(&["mousedown".to_string(), "1".to_string()], INPUT_TIMEOUT)
            .map(|_| ())
            .map_err(|error| self.classify_failure(error))?;
        // Let the press land before the interpolated motion starts (shared
        // settle budget, same shape as the other backends).
        std::thread::sleep(Duration::from_millis(DRAG_PRESS_SETTLE_MS));
        // The button must be released at the end no matter what happened
        // midway (same guarantee as the physical backends).
        let cancel = self.cancel.clone();
        let mut result = Ok(());
        for (x, y) in drag_waypoints(from, to, DRAG_STEPS) {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                result = Err(ComputerUseError::unavailable(
                    "drag was cancelled (caller timeout or stop); the button is \
                     released and the pointer stays at the last waypoint",
                ));
                break;
            }
            if let Err(error) = self.run_xdotool(
                &[
                    "mousemove".to_string(),
                    "--sync".to_string(),
                    x.to_string(),
                    y.to_string(),
                ],
                INPUT_TIMEOUT,
            ) {
                result = Err(error);
                break;
            }
            std::thread::sleep(Duration::from_millis(DRAG_STEP_DELAY_MS));
        }
        let release = self
            .run_xdotool(&["mouseup".to_string(), "1".to_string()], INPUT_TIMEOUT)
            .map(|_| ());
        combine_drag_errors(result, release).map_err(|error| self.classify_failure(error))
    }

    fn scroll(&mut self, direction: ScrollDirection, clicks: u32) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        // amount 0 = no-op (a spin of the wheel by zero detents must not cost
        // a subprocess; same convention as the physical backends).
        if clicks == 0 {
            return Ok(());
        }
        let clicks = clicks.min(MAX_SCROLL_CLICKS);
        let result = self
            .run_xdotool(
                &[
                    "click".to_string(),
                    "--repeat".to_string(),
                    clicks.to_string(),
                    "--delay".to_string(),
                    MULTI_CLICK_DELAY_MS.to_string(),
                    scroll_button(direction).to_string(),
                ],
                INPUT_TIMEOUT,
            )
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn type_text(&mut self, text: &str) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        // Acceptance first (pure, unit-pinned order): split into chunked text
        // runs and explicit Return/Tab key clicks, then gate the text chunks
        // — multi-line text is admitted, non-ASCII text chunks still refused.
        let runs = plan_type_runs(text)?;
        let cancel = self.cancel.clone();
        let mut result = Ok(());
        for run in &runs {
            // Chunked injection: a request the caller already abandoned stops
            // at the next chunk boundary (upper bound of zombie injection =
            // one ≤200-char chunk).
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                result = Err(ComputerUseError::unavailable(
                    "type was cancelled (caller timeout or stop); the text typed so \
                     far stays on the virtual display",
                ));
                break;
            }
            let call = match run {
                TypeRun::Text(chunk) => vec![
                    "type".to_string(),
                    "--delay".to_string(),
                    TYPE_DELAY_MS.to_string(),
                    "--".to_string(),
                    chunk.clone(),
                ],
                TypeRun::Return => vec!["key".to_string(), "Return".to_string()],
                TypeRun::Tab => vec!["key".to_string(), "Tab".to_string()],
            };
            if let Err(error) = self.run_xdotool(&call, TYPE_TIMEOUT) {
                result = Err(error);
                break;
            }
        }
        result.map_err(|error| self.classify_failure(error))
    }

    fn key_chord(&mut self, keys: &[Key]) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        let chord = format_chord(keys)?;
        let result = self
            .run_xdotool(&["key".to_string(), chord], INPUT_TIMEOUT)
            .map(|_| ());
        result.map_err(|error| self.classify_failure(error))
    }

    fn hold_key(&mut self, keys: &[Key], ms: u64) -> Result<(), ComputerUseError> {
        self.ensure_server()?;
        // keydown takes the keysyms as separate argv entries; keyup releases
        // them in reverse (enigo parity: press order = chord order).
        let mut names = Vec::with_capacity(keys.len());
        for key in keys {
            names.push(keysym_name(*key)?);
        }
        let keydown_args: Vec<String> = std::iter::once("keydown".to_string())
            .chain(names.iter().cloned())
            .collect();
        let mut released = names.clone();
        released.reverse();
        let keyup_args: Vec<String> = std::iter::once("keyup".to_string())
            .chain(released)
            .collect();
        self.run_xdotool(&keydown_args, INPUT_TIMEOUT)
            .map_err(|error| self.classify_failure(error))?;
        // Hold in 100ms cancel-checked slices (shared HOLD_CANCEL_POLL_MS);
        // the keys are ALWAYS released below.
        let cancel = self.cancel.clone();
        let mut cancelled = false;
        let mut remaining = ms;
        while remaining > 0 {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                cancelled = true;
                break;
            }
            let slice = remaining.min(HOLD_CANCEL_POLL_MS);
            std::thread::sleep(Duration::from_millis(slice));
            remaining -= slice;
        }
        let release = self.run_xdotool(&keyup_args, INPUT_TIMEOUT).map(|_| ());
        let hold_result = if cancelled {
            // The base verdict carries only the cancel fact; the combine below
            // appends the truthful release outcome.
            Err(ComputerUseError::unavailable(
                "hold_key was cancelled (caller timeout or stop)",
            ))
        } else {
            Ok(())
        };
        // Merge truthfully (held-key twin of the drag merge): a
        // `Result::and`-style merge kept the FIRST error, so a cancel plus a
        // failed release reported "the keys are released" while the release
        // had actually failed — stranded keys undisclosed. The combine keeps
        // both facts and replaces the all-clear with "the keys may still be
        // held down" when the release failed.
        combine_hold_errors(hold_result, release).map_err(|error| self.classify_failure(error))
    }

    fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
        Err(ComputerUseError::unsupported(
            "ui_tree",
            "the isolated virtual display has no accessibility tree (AT-SPI does not \
             target it); use screenshots and coordinates",
        ))
    }

    fn element_at_point(
        &mut self,
        _x: i32,
        _y: i32,
    ) -> Result<Option<ElementInfo>, ComputerUseError> {
        Err(ComputerUseError::unsupported(
            "element_at_point",
            "the isolated virtual display has no accessibility tree (AT-SPI does not \
             target it); use screenshots and coordinates",
        ))
    }

    fn set_cancel_flag(&mut self, flag: Option<Arc<std::sync::atomic::AtomicBool>>) {
        self.cancel = flag;
    }

    /// Triggered by the command layer when the user revokes the grant / hits
    /// Stop / flips the master switch off. The virtual target has no
    /// OS-level authorization grant to revoke (all input stays inside our
    /// private X server behind our private cookie) — what Stop must undo is
    /// the apps the agent OPENED on the display: they are killed tree-wide
    /// here (`kill_pid_tree`), while Xvfb and the WM stay alive so the
    /// backend honors the trait contract (the next action — including a
    /// re-granted session — still works without any respawn). The WM is not
    /// in the recorded children list at all (only `wm_pid`), so a release
    /// cannot touch it; Xvfb/WM themselves are torn down only by Drop
    /// (backend destruction / session end).
    fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
        let children = std::mem::take(&mut self.children);
        let killed = kill_verified_children(&children);
        // Round-7 review P2: own the diagnostic drain workers at Stop too —
        // an early-exiting launcher's quiet successor (or a handed-off app
        // whose leader was reaped) otherwise keeps a detached drain thread
        // and pipe alive across Stop. Each worker exits within one bounded
        // pass of the flag, so the join below never waits unboundedly.
        // Round-9 review P2: the backend is intentionally reusable (the
        // release contract keeps Xvfb/WM alive for the next grant), so Stop
        // ROTATES to a fresh open registry instead of leaving the closed
        // one in place — a legitimate handoff registered after a
        // re-grant would otherwise arrive cancelled and close its stderr
        // reader (SIGPIPE again, past the first Stop). Rotation happens
        // BEFORE the old sweep: late registrations of the old generation
        // land on the old Arc during this window and are fenced by its
        // closed flag; simply reopening the old registry would revive the
        // late-registration race. The rotation is also the capacity
        // model's "session generation retires" arm: every outstanding
        // open-capacity reservation of the old generation (admitted
        // launches between admission and their handoff, plus published
        // workers) is retired wholesale with the registry — the fresh
        // generation starts at load 0, and the old Arc's closed fence
        // turns every late handoff release/publish into a no-op /
        // cancel-on-arrival.
        let old_drains = std::mem::replace(
            &mut self.stderr_drains,
            Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
        );
        cancel_and_join_stderr_drains(&old_drains);
        // Empty the recorded list in the pidfile: the pids are dead by our
        // own hand, so a crash sweep must never consider them (pid recycling).
        self.write_pidfile_warn();
        log::info!(
            "[computer_use] virtual display: released the virtual grant — {killed} of {} \
             opened app(s) wound down; the display itself stays usable",
            children.len()
        );
        Ok(())
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn open_app(&mut self, program: &str, args: &[String]) -> Result<u32, ComputerUseError> {
        self.ensure_server()?;
        validate_open_program(program)?;
        validate_open_args(args)?;
        self.ensure_open_capacity()?;
        // Deliberately no clearing of a stranded advisory at this gate: the
        // tool layer drains the pocket after every executed action (renders
        // on success, discards on error), so a leftover can only exist when
        // a drain was skipped — and the take_warnings contract for that
        // residual is that it rides the NEXT executed action's receipt.
        // Clearing here would turn that documented misattribution into a
        // silent loss.
        let mut command = open_command(
            program,
            args,
            &self.display,
            Path::new(&self.auth_path),
            &self.session_dir,
        );
        // Stdio hygiene (the Xvfb/WM/xdotool spawns all bound theirs): an
        // opened app holding the engine's inherited stdout/stderr write end
        // would delay upstream EOF/liveness detection indefinitely and a
        // verbose app would write into the engine's journal. stderr alone is
        // a pipe to THIS process — what the early-exit note quotes — and the
        // reaper thread keeps it drained for the app's whole life, so a
        // verbose app never blocks on a full pipe.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // GUI apps expect the home directory as their working directory, not
        // wherever the engine happened to start; relative arguments resolve
        // against it.
        command.current_dir(crate::platform::paths::user_home_dir());
        std_process_group_leader(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                // The launch never materialized: the admission reservation
                // converted into nothing, so it is released here.
                release_stderr_drain_slot(&self.stderr_drains);
                // The program name is model free text — never echo it into an
                // error (it lands in the audit log with the record; same contract
                // as the chord/typed-text redaction).
                return Err(ComputerUseError::failed(format!(
                    "open: cannot spawn the requested program: {error}"
                )));
            }
        };
        let pid = child.id();
        // Read the kill identity BEFORE anything can reap the Child: the
        // held, unreaped handle pins the pid (this file's own held-handle
        // invariant), so the start time read here belongs to OUR child. The
        // post-hand-off read raced the reaper — an immediately-exiting child
        // reaped inside that window freed the pid, and a recycled pid's
        // start time was recorded as ours, making every later identity gate
        // verify and group-kill an unrelated process (R12). The early-exit
        // watch below reaps on exit too, hence the read comes first.
        let starttime = process_starttime(pid).unwrap_or(0);
        let mut stderr = child.stderr.take();
        if let Some(stderr) = stderr.as_mut() {
            set_fd_nonblocking(stderr.as_raw_fd());
        }
        // Early-exit watch. A GUI launch that is going to fail fails fast —
        // a launcher refusing the environment, a missing display, an
        // unknown flag — and the old receipt ("spawned … (pid N)") plus a
        // black screenshot said nothing about it: one Ubuntu snap browser
        // was re-launched 22 times in a single session that way. Bounded by
        // OPEN_EARLY_EXIT_WINDOW and cut short by a cancel; the worker
        // thread polls, it never blocks on the app.
        let launched = Instant::now();
        let mut tail = Vec::new();
        let mut early_exit = None;
        while launched.elapsed() < OPEN_EARLY_EXIT_WINDOW {
            drain_available(&mut stderr, &mut tail);
            match child.wait_timeout(OPEN_WATCH_POLL) {
                Ok(Some(status)) => {
                    early_exit = Some((status, launched.elapsed()));
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
            if self
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                break;
            }
        }
        if let Some((status, elapsed)) = early_exit {
            // The app is reaped already and was never recorded, so the
            // identity gates and the pidfile have nothing to forget. The
            // writer is gone unless the app handed its stderr on; let the
            // pipe settle briefly so the note carries the whole tail.
            let settle = Instant::now() + OPEN_STDERR_SETTLE;
            while drain_available(&mut stderr, &mut tail) && Instant::now() < settle {
                std::thread::sleep(OPEN_WATCH_POLL);
            }
            log::info!(
                "[computer_use] virtual display: {} on {} (pid {pid}) exited {} ms after \
                 launch with {status}",
                logged_program(program),
                self.display,
                elapsed.as_millis()
            );
            // The receipt, not an Err: the note quotes the app's own output,
            // which may echo its model-supplied name and arguments, and the
            // audit log stores error text verbatim. The tool layer renders
            // this on the success receipt (which it does not audit).
            self.warnings.push(early_exit_note(elapsed, status, &tail));
            if stderr.is_some() {
                // A lingering writer still holds the other end: keep the
                // pipe drained for as long as it lives — inside an OWNED
                // worker now (round-7 review P2): the early branch returns
                // without record_child, so an unowned worker here would sit
                // outside both Stop and the live-app accounting; the
                // registry gives the diagnostics bounded ownership across
                // repeated opens (finished workers are pruned on every
                // push) and Stop (cancel + join).
                match spawn_stderr_drain_worker(stderr.take()) {
                    Ok((cancel, worker)) => {
                        record_stderr_drain(
                            &self.stderr_drains,
                            StderrDrain {
                                cancel,
                                worker: Some(worker),
                            },
                        );
                    }
                    Err(error) => {
                        // No worker will exist, so the handoff releases the
                        // admission reservation. The failed spawn dropped the
                        // closure, and with it the read end: the straggler gets
                        // EPIPE on its next write. Its parent — the app that
                        // was opened — is gone already, so nothing that was
                        // launched for the model is lost.
                        release_stderr_drain_slot(&self.stderr_drains);
                        log::warn!(
                            "[computer_use] virtual display: cannot spawn the open_app stderr \
                             drain thread ({error}); a process that inherited the exited app's \
                             stderr will fail on its next write to it"
                        );
                    }
                }
            } else {
                // Every writer already exited inside the settle window: the
                // pipe is gone, nothing is retained, and the admission
                // reservation is released.
                release_stderr_drain_slot(&self.stderr_drains);
            }
            return Ok(pid);
        }
        // Detached reaper (the pidfile contract needs the pid, which
        // spawn_detached_and_reap does not return, so this mirrors its
        // reaper-thread pattern instead of calling it): ownership of the
        // Child moves into the thread, so the app is reaped whenever it exits
        // and the worker thread never blocks on it. The same thread drains
        // the app's stderr until every writer is gone.
        self.record_child(program, pid, starttime);
        let mut killed_by_fallback = false;
        let stderr_drains = Arc::clone(&self.stderr_drains);
        if let Err(error) = std::thread::Builder::new()
            .name("cu-vd-app-reaper".to_string())
            .spawn(move || reap_and_drain(child, stderr, stderr_drains))
        {
            // Thread-spawn failure dropped the closure that owned the Child
            // handle: without this fallback the app pid lingers as an
            // unreaped zombie forever. Kill it and reap with a BOUNDED wait
            // (a SIGKILL-unresponsive D-state child must not park the
            // session's worker thread; the leftover zombie is harmless —
            // the init reaper collects it when this process exits).
            log::warn!(
                "[computer_use] virtual display: cannot spawn the open_app reaper thread \
                 ({error}); killing and reaping the app synchronously"
            );
            kill_pid_tree(pid);
            killed_by_fallback = true;
            let deadline = Instant::now() + REAP_GRACE;
            while Instant::now() < deadline {
                // SAFETY: WNOHANG waitpid reaps OUR child after the SIGKILL
                // above; the status pointer is null (ignored), no memory is
                // touched. A non-zero return means "not reaped yet".
                if unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) } > 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // The record written above is dead weight now: drop it and
            // rewrite the pidfile, as if the app had never been recorded.
            self.prune_dead_children();
            self.write_pidfile_warn();
        }
        if killed_by_fallback {
            // The reaper-failure path just killed this app, and no reaper
            // thread exists to make the handoff decision — the dropped
            // closure took the stderr read end with it — so the admission
            // reservation is released here. Nothing of the launch stays
            // recorded (a dead pid in the recorded-children list is
            // dead weight — every identity gate would only ever skip it) and
            // the log states the real outcome instead of "launched" for an
            // app we killed (R16). The RECEIPT must not claim a running pid
            // either (R18): a success would make the model judge the
            // follow-up screenshot against a desktop it believes holds the
            // app.
            release_stderr_drain_slot(&self.stderr_drains);
            log::warn!(
                "[computer_use] virtual display: killed and reaped {} on {} \
                 (pid {pid}) after the reaper-thread failure",
                logged_program(program),
                self.display
            );
            return Err(ComputerUseError::unavailable(
                "open: the app was terminated right after launch because \
                 its cleanup tracker could not be started; it is not \
                 running, so use the follow-up screenshot to confirm the \
                 desktop state and try again",
            ));
        }
        // The program text is model-supplied; it renders ONLY through
        // `logged_program` (Debug escaping keeps a control character from
        // forging subsequent log lines — the redaction contract, pinned by
        // `recorded_program_names_never_render_plain_in_logs`).
        log::info!(
            "[computer_use] virtual display: launched {} on {} (pid {pid})",
            logged_program(program),
            self.display
        );
        Ok(pid)
    }
}

/// Bounded-poll read-and-discard on the app's stderr until every writer is
/// gone (EOF) or `cancel` fires. Owned by the backend's drain registry (the
/// early-exit handoff and the post-reap handoff alike): EOF releases the
/// worker on its own, Stop's cancellation ends it within one bounded pass,
/// and [`drain_available`]'s per-pass chunk budget keeps a fast writer from
/// starving the cancellation check. Generic over the reader so the pass
/// semantics stay unit-testable without a real `ChildStderr`.
fn drain_stderr_bounded<R: std::io::Read>(
    mut stderr: Option<R>,
    cancel: &std::sync::atomic::AtomicBool,
) {
    let mut sink = Vec::new();
    loop {
        // Stop's cancellation ends the worker between passes (and the
        // cancellable pass ends early between chunks, so a slow writer
        // cannot stretch one pass past Stop's bounded join). EOF or hard
        // error: no writer can produce more bytes, the worker is done on
        // its own. "Still open" keeps it polling (and draining) until the
        // writers finish.
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if !drain_available_cancellable(&mut stderr, &mut sink, Some(cancel)) {
            return;
        }
        std::thread::sleep(OPEN_WATCH_POLL);
    }
}

/// The detached reaper for one opened app: poll-reap the leader while
/// draining its stderr in BOUNDED passes, never blocking on the pipe's EOF.
/// Round-2 review (zhuowp P2 + J P2): the old drain-to-EOF-first order made
/// the reap depend on every stderr writer dying — a launcher that exits
/// while a descendant holds the descriptor stayed a zombie with a retained
/// thread and pipe per launch, accumulating across launches (the live-app
/// cap and Stop skip an already-exited leader). Polling reaps the leader as
/// soon as it exits regardless of who holds the fd; the bounded passes keep
/// the pipe from filling the worker's time. The retained-tail cap bounds
/// memory.
/// Round-7 review (zhuowp P2 + J P2, the SIGPIPE handoff): leader exit must
/// NOT retract the read end — an ordinary GUI launcher can survive the
/// startup watch, hand stderr on to the real application, and exit, and the
/// app's next diagnostic write to a closed read end terminates it with
/// SIGPIPE. After the leader is reaped the reader moves into an OWNED
/// bounded drain worker (the backend's registry): the surviving writer
/// keeps a safe sink until every writer is gone (EOF) or Stop cancels the
/// worker, and the pipe/thread resources stay bounded and joined by Stop
/// instead of dangling detached.
fn reap_and_drain(
    mut child: Child,
    mut stderr: Option<ChildStderr>,
    drains: Arc<std::sync::Mutex<StderrDrainRegistry>>,
) {
    if let Some(stderr) = stderr.as_mut() {
        set_fd_nonblocking(stderr.as_raw_fd());
    }
    let mut sink = Vec::new();
    loop {
        drain_available(&mut stderr, &mut sink);
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
        std::thread::sleep(OPEN_WATCH_POLL);
    }
    let _ = child.wait();
    // The handoff decision point: the launch's open-capacity reservation is
    // settled HERE, by the only party that knows whether a worker will be
    // published. A published worker converts the reservation (the count does
    // not change); every no-worker outcome releases it, so the leader-death
    // -> worker-publish window stays covered by exactly one reservation.
    if stderr.is_some() {
        match spawn_stderr_drain_worker(stderr) {
            Ok((cancel, worker)) => {
                record_stderr_drain(
                    &drains,
                    StderrDrain {
                        cancel,
                        worker: Some(worker),
                    },
                );
            }
            Err(error) => {
                // No worker will exist: release the admission reservation.
                // The failed spawn dropped the closure, and with it the
                // read end: the straggler gets EPIPE on its next write.
                // Its parent — the app that was opened — is reaped already,
                // so nothing that was launched for the model is lost.
                release_stderr_drain_slot(&drains);
                log::warn!(
                    "[computer_use] virtual display: cannot spawn the post-reap stderr \
                     drain worker ({error}); a process that inherited the exited app's \
                     stderr will fail on its next write to it"
                );
            }
        }
    } else {
        // The pipe hit EOF inside the poll loop (every writer gone): no
        // worker will exist, so the handoff releases the admission
        // reservation.
        release_stderr_drain_slot(&drains);
    }
}

/// Read whatever the app's stderr holds right now into `tail` (kept to the
/// last [`OPEN_STDERR_TAIL_BYTES`]). Returns whether the pipe is still
/// open: at EOF and on a hard error alike the reader is dropped, since
/// neither will ever yield more bytes.
fn drain_available<R: std::io::Read>(stderr: &mut Option<R>, tail: &mut Vec<u8>) -> bool {
    drain_available_cancellable(stderr, tail, None)
}

/// Cancellation-aware variant: an OWNED drain worker (round-7 review P2)
/// checks its Stop flag between chunks, so a slow writer cannot stretch one
/// budgeted pass (up to DRAIN_PASS_MAX_CHUNKS reads at the writer's own
/// cadence) past Stop's bounded join. The reaper/launch paths pass `None`
/// and keep the plain per-pass budget semantics.
fn drain_available_cancellable<R: std::io::Read>(
    stderr: &mut Option<R>,
    tail: &mut Vec<u8>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> bool {
    let Some(reader) = stderr else {
        return false;
    };
    let mut buf = [0u8; 4096];
    // Round-2 review (J P2 + zhuowp P2): a per-pass chunk budget bounds the
    // WORK, not just the retained tail — an always-ready producer could
    // otherwise keep this pass reading forever and starve the caller's
    // launch-deadline, settling-window and cancellation checks. When the
    // budget runs out the pass returns "pipe still open" and KEEPS the
    // reader: the next poll (or the reaper) continues from there.
    let mut chunks = 0usize;
    loop {
        if let Some(cancel) = cancel {
            if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                return true;
            }
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                tail.extend_from_slice(&buf[..read]);
                let overflow = tail.len().saturating_sub(OPEN_STDERR_TAIL_BYTES);
                if overflow > 0 {
                    tail.drain(..overflow);
                }
                chunks += 1;
                if chunks >= DRAIN_PASS_MAX_CHUNKS {
                    return true;
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    *stderr = None;
    false
}

/// `O_NONBLOCK` on a just-opened stderr pipe, so the watch loop's reads
/// never park the worker thread.
fn set_fd_nonblocking(fd: std::os::unix::io::RawFd) {
    // SAFETY: `fd` is a live fd owned by the caller's `ChildStderr`; the two
    // fcntl calls only read and set that fd's status flags.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags != -1 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// The model-facing note for an app that exited inside the watch window:
/// when, with what status, and the tail of what it wrote to stderr — the
/// launcher's own words are what make the failure actionable ("cannot track
/// application process", "Authorization required", an unknown flag). A
/// non-zero exit claims the display is empty; an exit-0 claims nothing — it
/// is just as likely a wrapper that handed off (`sh -c 'app &'`, a daemon
/// launcher) as a legitimate quick exit, so the note only reports the exit
/// and defers the verdict to the follow-up screenshot. The excerpt is
/// whitespace-collapsed, control-character-free and capped at
/// [`STDERR_EXCERPT_CHARS`]; it rides the success receipt only (see
/// `open_app`).
fn early_exit_note(elapsed: Duration, status: ExitStatus, tail: &[u8]) -> String {
    let head = if status.success() {
        format!(
            "the program exited {} ms after launch (exit status: 0); if it was a \
             launcher or wrapper, what it started may still be running, so use the \
             follow-up screenshot to confirm the desktop state",
            elapsed.as_millis()
        )
    } else {
        format!(
            "the program exited {} ms after launch ({status}) and is not running on the \
             display",
            elapsed.as_millis()
        )
    };
    match stderr_excerpt(tail) {
        Some(excerpt) => format!("{head}. Its last output: {excerpt}"),
        None => format!("{head} (it printed nothing)"),
    }
}

/// `text` without its ANSI escape sequences: CSI (`ESC [ … final byte
/// 0x40-0x7E`), OSC (`ESC ] … BEL` or `ESC \\`) and the two-character
/// escapes. Anything malformed is dropped up to the point it is recognised
/// in — this only feeds a capped excerpt, it is not a terminal. An ESC that
/// does not terminate an OSC (no ST backslash follows) starts the next
/// sequence, so the outer loop re-reads it instead of letting the ST
/// backslash or the next introducer leak through as text.
fn strip_ansi_escapes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\x1b' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        match chars.get(i) {
            Some('[') => {
                i += 1;
                while i < chars.len() && !('\x40'..='\x7e').contains(&chars[i]) {
                    i += 1;
                }
                // Consume the final byte; at EOF there is nothing left.
                i += 1;
            }
            Some(']') => {
                i += 1;
                while i < chars.len() {
                    match chars[i] {
                        '\x07' => {
                            i += 1;
                            break;
                        }
                        '\x1b' if chars.get(i + 1) == Some(&'\\') => {
                            i += 2;
                            break;
                        }
                        // An ESC that is not an ST belongs to the next
                        // sequence: leave it for the outer loop.
                        '\x1b' => break,
                        _ => i += 1,
                    }
                }
            }
            // Two-character escape: the ESC is consumed above.
            _ => {}
        }
    }
    out
}

/// The last [`STDERR_EXCERPT_CHARS`] of `tail` as one line: newlines, tabs
/// and control characters collapse to single spaces (a control character
/// must not forge structure in the receipt), as do the invisible-formatting
/// characters the consent-label sanitizers already treat as structure-forging
/// (bidi overrides, zero-width marks — the same classes
/// `helpers::is_invisible_formatting` enumerates), ANSI colour codes vanish
/// whole (a colourising launcher must not spend the cap on them), as do
/// bytes that are not valid UTF-8 (lossy-decoded to U+FFFD — a binary writer
/// has nothing quotable); a leading ellipsis marks a cut. `None` when
/// nothing printable was written.
fn stderr_excerpt(tail: &[u8]) -> Option<String> {
    let mut collapsed = String::new();
    let mut pending_space = false;
    for ch in strip_ansi_escapes(&String::from_utf8_lossy(tail)).chars() {
        let ch = if ch == '\t'
            || ch == '\u{FFFD}'
            || is_line_breaking(ch)
            || is_invisible_formatting(ch)
        {
            ' '
        } else {
            ch
        };
        if ch == ' ' {
            pending_space = !collapsed.is_empty();
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(ch);
    }
    if collapsed.is_empty() {
        return None;
    }
    let count = collapsed.chars().count();
    if count <= STDERR_EXCERPT_CHARS {
        return Some(collapsed);
    }
    let kept: String = collapsed
        .chars()
        .skip(count - STDERR_EXCERPT_CHARS)
        .collect();
    Some(format!("…{kept}"))
}

/// The command `open_app` spawns: the program itself, or — for a snap
/// launcher — the tracking scope around it ([`snap_scope_command`]). The
/// resolved program is only consulted for that decision; a direct spawn
/// still execs `program` exactly as given.
fn open_command(
    program: &str,
    args: &[String],
    display: &str,
    auth_path: &Path,
    session_dir: &Path,
) -> Command {
    open_command_with(
        program,
        args,
        display,
        auth_path,
        session_dir,
        find_on_path_full,
        find_on_path_full,
    )
}

/// [`open_command`] with the two PATH walks injected (the production
/// caller passes the one probe-and-spawn resolver for both): `resolve`
/// maps a bare program name to its executable, `tool` locates the scope
/// wrapper's two binaries. A program containing a path separator is taken
/// as given, like the spawn does.
fn open_command_with(
    program: &str,
    args: &[String],
    display: &str,
    auth_path: &Path,
    session_dir: &Path,
    resolve: impl Fn(&str) -> Option<PathBuf>,
    tool: impl Fn(&str) -> Option<PathBuf>,
) -> Command {
    let resolved = if program.contains('/') {
        Some(PathBuf::from(program))
    } else {
        resolve(program)
    };
    if let Some(resolved) = resolved {
        if let Some(tag) = snap_launch_tag(&resolved) {
            let scoped = snap_scope_command(
                &resolved,
                args,
                display,
                auth_path,
                session_dir,
                &tag,
                tool("systemd-run"),
                tool("env"),
            );
            if let Some(scoped) = scoped {
                return scoped;
            }
        }
    }
    let mut command = Command::new(program);
    command.args(args);
    apply_open_env(&mut command, display, auth_path, session_dir);
    command
}

impl VirtualX11Backend {
    /// Full-root GetImage on a fresh connection, BGRX → RGBA.
    fn capture_inner(&self) -> Result<Capture, ComputerUseError> {
        let (connection, screen) = self.try_connect()?;
        let setup = connection.setup();
        let screen_info = setup.roots.get(screen).ok_or_else(|| {
            ComputerUseError::failed(format!(
                "the virtual display server reported no screen {screen}"
            ))
        })?;
        let width = u32::from(screen_info.width_in_pixels);
        let height = u32::from(screen_info.height_in_pixels);
        let root = screen_info.root;
        // The byte-layout below assumes LSBFirst ZPixmap (BGRX per pixel);
        // MSBFirst X servers would produce reversed bytes — refuse instead of
        // returning wrong colors.
        if setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(ComputerUseError::unsupported(
                "screenshot",
                "the virtual display server uses a big-endian image byte order; the \
                 capture path only implements little-endian ZPixmap",
            ));
        }
        if screen_info.root_depth != 24 {
            return Err(ComputerUseError::failed(format!(
                "the virtual display root window has depth {} (expected 24)",
                screen_info.root_depth
            )));
        }
        let reply = connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                root,
                0,
                0,
                width as u16,
                height as u16,
                u32::MAX,
            )
            .map_err(|error| {
                ComputerUseError::failed(format!("virtual display GetImage failed: {error}"))
            })?
            .reply()
            .map_err(|error| {
                ComputerUseError::failed(format!("virtual display GetImage failed: {error}"))
            })?;
        let rgba = bgrx_to_rgba(&reply.data, width, height)?;
        Ok(Capture {
            rgba,
            width,
            height,
            origin_x: 0,
            origin_y: 0,
            input_scale_x: 1.0,
            input_scale_y: 1.0,
            input_aligned: true,
        })
    }

    fn cursor_position_inner(&self) -> Result<(i32, i32), ComputerUseError> {
        let output = self.run_xdotool(
            &["getmouselocation".to_string(), "--shell".to_string()],
            INPUT_TIMEOUT,
        )?;
        let mut x = None;
        let mut y = None;
        for line in output.lines() {
            if let Some(value) = line.strip_prefix("X=") {
                x = value.trim().parse::<i32>().ok();
            }
            if let Some(value) = line.strip_prefix("Y=") {
                y = value.trim().parse::<i32>().ok();
            }
        }
        match (x, y) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(ComputerUseError::failed(
                "xdotool getmouselocation --shell did not report an X=/Y= position",
            )),
        }
    }
}

/// xdotool button numbers: left=1 middle=2 right=3 (X button mapping).
fn xdotool_button(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "1",
        MouseButton::Middle => "2",
        MouseButton::Right => "3",
    }
}

/// Wheel/horizontal scroll buttons: 4/5 = wheel up/down, 6/7 = wheel
/// left/right (classic X wheel button numbering).
fn scroll_button(direction: ScrollDirection) -> &'static str {
    match direction {
        ScrollDirection::Up => "4",
        ScrollDirection::Down => "5",
        ScrollDirection::Left => "6",
        ScrollDirection::Right => "7",
    }
}

// ---------------------------------------------------------------------------
// Creation + crash sweep (dispatch entry points)
// ---------------------------------------------------------------------------

/// Build the virtual backend (called by the shared dispatch after the one-time
/// target decision). Runs on the computer_use worker thread.
pub(crate) fn create_backend() -> Result<Box<dyn ComputerUseBackend>, ComputerUseError> {
    let backend = VirtualX11Backend::new()?;
    Ok(Box::new(backend))
}

fn stat_state_and_starttime(bytes: &[u8]) -> Option<(u8, u64)> {
    // Cross-feature note: `features/browser/platform/linux_automation.rs`
    // carries its own `/proc/<pid>/stat` starttime parser built on
    // `read_to_string` — which fails on a non-UTF-8 `comm` (the process's
    // own prctl name) and silently skips a live process's identity gate.
    // That is exactly the defect this byte-lossy parser fixed in R9 (pinned
    // by `stat_parsing_survives_non_utf8_and_paren_comm`). One shared
    // reader belongs in `platform/os` per the cross-feature-primitive
    // boundary; extraction is tracked for a separate PR (touching the
    // browser feature from this one would be a smuggled change).
    let text = String::from_utf8_lossy(bytes);
    let after_comm = text.get(text.rfind(')')? + 2..)?;
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?.as_bytes().first().copied()?;
    // Fields AFTER comm: state(3) ppid(4) … starttime(22) — index 19 of the
    // whitespace split that starts at the state field.
    let starttime = fields.nth(18)?.parse::<u64>().ok()?;
    Some((state, starttime))
}

/// True while `pid` still names a live process: the /proc entry exists and its
/// state is not `Z` (a zombie is dead, merely awaiting its detached reaper
/// thread). Linux-only file: this module compiles under `cfg(target_os = "linux")`.
fn process_runs(pid: u32) -> bool {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/stat")) else {
        return false;
    };
    matches!(
        stat_state_and_starttime(&bytes),
        Some((state, _)) if state != b'Z'
    )
}

/// /proc/<pid>/stat field 22: the process start time in clock ticks after
/// boot. A pid number can be recycled; the start time cannot (it advances
/// monotonically with the kernel's boot time). None when the entry is gone
/// or unparsable.
fn process_starttime(pid: u32) -> Option<u64> {
    let bytes = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    stat_state_and_starttime(&bytes).map(|(_, starttime)| starttime)
}

/// File-name part of a program argument ("xmessage" stays "xmessage",
/// "/usr/bin/xmessage" becomes "xmessage") — the argv[0] identity the kill
/// gate compares. Splitting on '/' only: this module spawns plain binaries.
fn basename_of(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// The pid-recycling identity gate for one recorded `open_app` child: the
/// pid must still run and its kernel start time must still match the
/// recorded one. The start time IS the identity — it advances monotonically
/// with boot time, so a recycled pid can never reproduce the recorded value,
/// while a child that exec'd into a different image (a shell's tail-exec, a
/// shebang re-exec, a wrapper script) keeps both pid and start time and must
/// still be wound down when the session ends. That exec shape is why the
/// recorded program name is a DIAGNOSTIC here, not a veto: `bash -c 'app'`
/// ends up running argv[0] `app` under the shell's recorded pid, and skipping
/// its kill because the basename changed would leave the app alive past Stop
/// (the capabilities notes promise wind-down). Killing by number alone could
/// take out an unrelated process — the start-time match is what makes the
/// kill safe (its whole group goes, via `kill_pid_tree`'s group kill).
fn child_identity_matches(record: &ChildRecord) -> bool {
    child_identity_matches_with(record, process_argv0)
}

/// The gate with an injected argv[0] lookup (the sweep's testable shape;
/// the start-time lookup always reads the real /proc).
fn child_identity_matches_with(
    record: &ChildRecord,
    argv0_of: impl Fn(u32) -> Option<String>,
) -> bool {
    if !process_runs(record.pid) {
        return false;
    }
    if process_starttime(record.pid) != Some(record.starttime) {
        return false;
    }
    // Diagnostic only (see the fn doc): a changed basename is logged so the
    // wind-down log stays explainable, never a reason to skip the kill.
    if let Some(argv0) = argv0_of(record.pid) {
        if basename_of(&argv0) != record.program {
            log::debug!(
                "[computer_use] virtual display: recorded child pid {} changed program \
                 ('{}' -> '{}'); killing by its exact start-time identity",
                record.pid,
                logged_program(&record.program),
                logged_program(&argv0)
            );
        }
    }
    true
}

/// Kill the recorded `open_app` children whose identity still verifies;
/// skip-and-log the rest (dead or recycled). Shared by the teardown
/// (`kill_recorded_processes`) and the release path so EVERY in-process
/// kill of a recorded child passes the same gate the crash sweep uses.
/// Returns the number of children actually killed (skipped records are
/// not counted, so the caller's wind-down log stays truthful).
///
/// Residual (accepted, disclosed): the identity read and the `kill(2)` are
/// not atomic — a recorded pid that exits and is recycled INSIDE the
/// check-to-kill window could still be signaled. This is the same
/// microseconds-wide, same-uid, sequential-pid-allocation race the crash
/// sweep's wide 500 ms grace window mitigates with its post-grace
/// re-verification; these narrow windows have no re-check. `pidfd_open` +
/// `pidfd_send_signal` would close the class structurally; deferred until
/// there is a reason to touch the kill paths again (R12 review note).
fn kill_verified_children(children: &[ChildRecord]) -> usize {
    let mut killed = 0;
    for record in children {
        if child_identity_matches(record) {
            kill_pid_tree(record.pid);
            killed += 1;
        } else if process_runs(record.pid) {
            log::warn!(
                "[computer_use] virtual display: recorded child pid {} (program '{}') \
                 no longer matches its recorded identity (pid recycled?); skipping \
                 the kill",
                record.pid,
                logged_program(&record.program)
            );
        } else {
            log::debug!(
                "[computer_use] virtual display: recorded child pid {} (program '{}') \
                 already exited; nothing to wind down",
                record.pid,
                logged_program(&record.program)
            );
        }
    }
    killed
}

/// Graceful wind-down for a HELD child handle (the WM / Xvfb at teardown):
/// SIGTERM first — an X server exiting on SIGTERM removes its own
/// `/tmp/.X11-unix/X{n}` socket, which a SIGKILLed server cannot — then
/// SIGKILL via `kill_pid_tree` only if the grace expires. The caller's
/// invariant: a held handle whose death has been OBSERVED (reaped) is
/// dropped by [`VirtualX11Backend::server_alive`], so any handle reaching
/// this fn was alive at the last observation; until its zombie is reaped
/// (here, by `try_wait`) the kernel still pins the pid, and the signal
/// targets our own child — never a recycled number.
fn terminate_then_kill(child: &mut Child, grace: Duration) {
    // SAFETY: plain kill(2) with a constant signal on our own recorded
    // child (see the caller invariant above); ESRCH (already gone) is fine
    // to ignore.
    let _ = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    kill_pid_tree(child.id());
    let _ = child.wait_timeout(REAP_GRACE);
}

/// SIGTERM-first wind-down for a sweep kill (external-process context, so
/// liveness is observed via /proc instead of a held Child handle — same
/// discipline as [`terminate_then_kill`]): an X server exiting on SIGTERM
/// removes its own `/tmp/.X11-unix/X{n}` socket, which a SIGKILLed server
/// cannot, and the sweep also runs against still-live sessions at app exit.
/// `kill_pid_tree` (SIGKILL, group-wide) follows only if the grace expires.
/// Callers MUST have verified both identity halves (role + recorded start
/// time) before firing this, and the post-grace SIGKILL re-verifies the
/// recorded start time: the grace loop only re-checks liveness, so an
/// orphan that exits mid-grace and has its pid recycled before the
/// deadline would otherwise hand the group kill to an innocent process.
fn term_then_kill_orphan(pid: u32, recorded_starttime: Option<u64>) {
    // SAFETY: plain kill(2) with a constant signal on a role- and
    // start-time-verified recorded pid; ESRCH (already gone) is fine.
    let _ = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    let deadline = Instant::now() + SWEEP_TERM_GRACE;
    while Instant::now() < deadline {
        if !process_runs(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if recorded_starttime.is_none() || process_starttime(pid) != recorded_starttime {
        log::warn!(
            "[computer_use] virtual display: recorded pid {pid} no longer matches its \
             recorded kernel start time after the SIGTERM grace (pid recycled?); \
             skipping the kill",
        );
        return;
    }
    kill_pid_tree(pid);
}

/// The argv[0] of a pid — the FIRST NUL-terminated token of
/// `/proc/<pid>/cmdline` — or `None` when the process is gone, /proc is
/// unreadable, or argv[0] is EMPTY (a process that deliberately blanks
/// argv[0] presents no name: `None` keeps the sweep's role gate fail-closed
/// instead of falling through to a later argv entry). The kernel delimits
/// argv with NULs, so a path containing a space (`/opt/My App/bin/app`)
/// stays one token; splitting the joined string on spaces would corrupt
/// exactly those programs.
fn process_argv0(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let first = raw.split(|byte: &u8| *byte == 0).next()?;
    if first.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(first).into_owned())
}

/// Crash-orphan sweep, called at app setup AND in the exit/restart harvest
/// (idempotent — the recorded-identity gate makes a second pass over the
/// same pidfiles harmless): every
/// `~/.pinvou3/computer-use/vd/*/pidfile.json` written by a previous (crashed)
/// run gets its recorded trees killed (`kill_pid_tree` — kill(2), ESRCH-safe,
/// never an external kill binary) and its dir removed. Directories without a
/// readable pidfile of ours are NEVER touched (they are not ours), and a
/// malformed pidfile is left in place with a warning instead of guessed at.
pub(crate) fn sweep_orphans() {
    sweep_orphans_with(process_argv0);
}

/// The role side of the sweep's argv[0] gate (pure, unit-pinned): the
/// recorded server pid must still run a program named `Xvfb`; the recorded
/// WM pid must run one of [`WM_CANDIDATES`] (the only programs `spawn_wm`
/// ever records there) — and a WM candidate does NOT satisfy the server
/// role, nor vice versa. The roles are never interchangeable because the
/// recorded pid and its role come from the same pidfile write.
fn role_matches(program: &str, role: &str) -> bool {
    if role == "wm" {
        WM_CANDIDATES.contains(&program)
    } else {
        program == role
    }
}

/// Testable core of [`sweep_orphans`]: the argv[0] lookup is injected so the
/// pid-recycling identity gate is pinable with live fixtures (a real `sleep`
/// child must survive a stale pidfile that claims it as the Xvfb).
fn sweep_orphans_with(argv0_of: impl Fn(u32) -> Option<String>) {
    let mut root = pinvou3_home();
    for part in VD_ROOT_SUBPATH {
        root.push(part);
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let pidfile_path = dir.join(PIDFILE_NAME);
        let Ok(text) = std::fs::read_to_string(&pidfile_path) else {
            // No pidfile of ours inside → not ours; leave it alone.
            continue;
        };
        let Ok(file) = serde_json::from_str::<PidFile>(&text) else {
            log::warn!(
                "[computer_use] virtual display: unreadable pidfile at {}; leaving it alone",
                dir.display()
            );
            continue;
        };
        // Pid-recycling identity gate (MINOR-1, two halves): the recorded
        // server/WM pids are killed only when (a) their argv[0] still names
        // the recorded role — "Xvfb" as the file name of the server's
        // argv[0], one of our WM candidates for the WM (the only programs
        // `spawn_wm` ever records there); and (b) their kernel start time
        // still matches the recorded one. The role check alone cannot make
        // the kill safe: after a crash + pid wraparound, a DIFFERENT
        // same-named process (the user's own `Xvfb` test server, or a user
        // session WM literally named `mutter`) satisfies (a), and the group
        // kill would take the user's process down with it. The start time is
        // the same recycling-proof identity `children_detail` uses. `None`
        // (an older build's pidfile, or unreadable at record time) cannot be
        // verified: skip, the safe direction. Dead pids fail both halves
        // (no /proc entry) and are skipped too — killing them would be a
        // no-op anyway.
        let matches_role = |pid: u32, role: &str| -> bool {
            let Some(argv0) = argv0_of(pid) else {
                return false;
            };
            role_matches(basename_of(&argv0), role)
        };
        let mut gated: Vec<(u32, &str, Option<u64>)> =
            vec![(file.xvfb_pid, "Xvfb", file.xvfb_starttime)];
        if let Some(wm_pid) = file.wm_pid {
            gated.push((wm_pid, "wm", file.wm_starttime));
        }
        for (pid, role, recorded_starttime) in gated {
            if !matches_role(pid, role) {
                log::warn!(
                    "[computer_use] virtual display: recorded {role} pid {pid} does not \
                     match its role in /proc (pid recycled or already dead?); skipping \
                     the kill",
                );
                continue;
            }
            if recorded_starttime.is_none() || process_starttime(pid) != recorded_starttime {
                log::warn!(
                    "[computer_use] virtual display: recorded {role} pid {pid} has no \
                     verifiable kernel start time (older pidfile, or the recorded \
                     value no longer matches /proc); skipping the kill",
                );
                continue;
            }
            term_then_kill_orphan(pid, recorded_starttime);
        }
        // The open_app children carry per-child identity since the pidfile
        // gained `children_detail`: the kill fires on the verified KERNEL
        // START TIME — the recorded basename is diagnostic only (an exec'd
        // shell child keeps its pid and start time through exec, so a
        // changed name is logged but never skips the kill). A pidfile from
        // an older build
        // (children without detail) cannot be verified — those kills are
        // SKIPPED, the safe direction: killing by number alone could take
        // out an unrelated recycled process. Unverifiable dirs still get
        // consumed below; the recorded apps' staleness is otherwise handled
        // at the source by the respawn pruning.
        if file.children_detail.is_empty() {
            if !file.children.is_empty() {
                log::warn!(
                    "[computer_use] virtual display: pidfile lists {} child pid(s) \
                     without kill identity (older build); skipping their kill",
                    file.children.len()
                );
            }
        } else {
            for record in &file.children_detail {
                if child_identity_matches_with(record, &argv0_of) {
                    kill_pid_tree(record.pid);
                } else {
                    log::warn!(
                        "[computer_use] virtual display: recorded child pid {} \
                         (program '{}') does not match its recorded identity (pid \
                         recycled or already dead?); skipping the kill",
                        record.pid,
                        logged_program(&record.program)
                    );
                }
            }
        }
        // A cookie file the dead session relocated out of its dir is not
        // covered by the dir removal below. Only the shape this module
        // writes is touched (the pidfile is read back from disk).
        let auth_path = Path::new(&file.auth_path);
        if !auth_path.starts_with(&dir) && is_relocated_authority_path(auth_path) {
            // Round-2 review (zhuowp P3): a FAILED unlink must keep the
            // ownership record — sweeping the dir/pidfile here would lose
            // the retry owner and strand the relocated cookie forever (the
            // same contract the Drop path already honors). Leave the record
            // for the next sweep pass, which retries the cookie first.
            if let Err(error) = std::fs::remove_file(auth_path) {
                // Round-2 review (J P3): an ALREADY-ABSENT cookie is finished
                // cleanup, not a failure — a prior pass may have removed the
                // cookie but failed the dir removal. Accept NotFound and keep
                // consuming the record; other errors keep the retry owner.
                if error.kind() != ErrorKind::NotFound {
                    log::warn!(
                        "[computer_use] virtual display: cannot remove the relocated cookie {}: {error}; keeping the session record for a retry sweep",
                        auth_path.display()
                    );
                    continue;
                }
            }
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                log::info!(
                    "[computer_use] virtual display: swept orphan session dir {}",
                    dir.display()
                );
            }
            Err(error) => {
                log::warn!(
                    "[computer_use] virtual display: cannot remove the swept session dir \
                     {}: {error}",
                    dir.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod test_support {
    use super::*;

    /// Isolates `PINVOU3_HOME` for the duration of a test (the backend reads
    /// it once at creation; the sweep reads it per call). ENV_LOCK is held for
    /// the whole lifetime so in-process env writes stay serialized.
    pub(super) struct IsolatedHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
        pub home: PathBuf,
    }

    impl IsolatedHome {
        pub(super) fn take(tag: &str) -> Self {
            let lock = crate::platform::paths::tests::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = std::env::var_os("PINVOU3_HOME");
            let home = std::env::temp_dir().join(format!(
                "pinvou3-cu-vd-{tag}-{}-{}",
                std::process::id(),
                crate::platform::paths::tests::unique_suffix()
            ));
            std::fs::create_dir_all(&home).expect("create isolated PINVOU3_HOME");
            // SAFETY: ENV_LOCK is held by this struct; env writes are
            // serialized in-process.
            unsafe { std::env::set_var("PINVOU3_HOME", &home) };
            Self {
                _lock: lock,
                previous,
                home,
            }
        }

        /// The `computer-use/vd` root inside the isolated home.
        pub(super) fn vd_root(&self) -> PathBuf {
            let mut root = self.home.clone();
            for part in VD_ROOT_SUBPATH {
                root.push(part);
            }
            root
        }
    }

    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
            // SAFETY: ENV_LOCK is still held by this struct.
            unsafe {
                match self.previous.take() {
                    Some(value) => std::env::set_var("PINVOU3_HOME", value),
                    None => std::env::remove_var("PINVOU3_HOME"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use test_support::IsolatedHome;

    /// The Xauthority entry is byte-exact: `u16be family | u16be len | bytes`
    /// for each of address/number/name/data after the family word. This pins
    /// the exact file bytes every Xlib client (xdotool, open_app children)
    /// parses.
    #[test]
    fn xauthority_entry_is_byte_exact() {
        let entry =
            build_xauthority_entry(256, b"host7", b"42", b"MIT-MAGIC-COOKIE-1", &[0xab_u8; 16]);
        let mut expected = Vec::new();
        expected.extend_from_slice(&256_u16.to_be_bytes()); // family = FamilyLocal
        expected.extend_from_slice(&5_u16.to_be_bytes()); // address len
        expected.extend_from_slice(b"host7"); // address
        expected.extend_from_slice(&2_u16.to_be_bytes()); // number len
        expected.extend_from_slice(b"42"); // number
        expected.extend_from_slice(&18_u16.to_be_bytes()); // name len
        expected.extend_from_slice(b"MIT-MAGIC-COOKIE-1"); // name
        expected.extend_from_slice(&16_u16.to_be_bytes()); // data len
        expected.extend_from_slice(&[0xab_u8; 16]); // data (raw bytes)
        assert_eq!(entry, expected);
    }

    /// The cookie generator returns exactly 16 bytes and never repeats
    /// (statistically impossible for independent /dev/urandom draws).
    #[test]
    fn cookie_is_16_urandom_bytes() {
        let first = generate_cookie().expect("cookie");
        let second = generate_cookie().expect("cookie");
        assert_eq!(first.len(), 16);
        assert_ne!(first, second, "two urandom draws must differ");
    }

    /// The keysym table covers EVERY `Key` variant — the real guard is the
    /// wildcard-free `keysym_name` match, whose compile break on a new
    /// variant must be resolved by ADDING the variant's mapping (adding a
    /// `_ =>` wildcard arm would silence the compile break AND this test's
    /// error-arm asserts at once) — and pins representative values,
    /// including the non-obvious ones (xdotool resolves X keysym NAMES:
    /// Prior/Next/BackSpace, super for Meta).
    #[test]
    fn keysym_table_covers_every_key_variant() {
        let mut variants = vec![
            Key::Control,
            Key::Alt,
            Key::Shift,
            Key::Meta,
            Key::Enter,
            Key::Escape,
            Key::Tab,
            Key::Space,
            Key::Backspace,
            Key::Delete,
            Key::Insert,
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Char('a'),
            Key::Char('Z'),
            Key::Char('0'),
            Key::Char('+'),
            Key::Char('?'),
            Key::Char('_'),
        ];
        variants.extend((1..=12).map(|n| Key::Function(n)));
        for key in &variants {
            let name = keysym_name(*key)
                .unwrap_or_else(|error| panic!("{key:?} must map to a keysym: {error}"));
            assert!(!name.is_empty(), "{key:?} mapped to an empty keysym");
        }
        assert_eq!(keysym_name(Key::Control).as_deref().ok(), Some("ctrl"));
        assert_eq!(keysym_name(Key::Meta).as_deref().ok(), Some("super"));
        assert_eq!(keysym_name(Key::Enter).as_deref().ok(), Some("Return"));
        assert_eq!(
            keysym_name(Key::Backspace).as_deref().ok(),
            Some("BackSpace")
        );
        assert_eq!(keysym_name(Key::PageUp).as_deref().ok(), Some("Prior"));
        assert_eq!(keysym_name(Key::PageDown).as_deref().ok(), Some("Next"));
        assert_eq!(keysym_name(Key::Function(1)).as_deref().ok(), Some("F1"));
        assert_eq!(keysym_name(Key::Function(12)).as_deref().ok(), Some("F12"));
        assert_eq!(
            keysym_name(Key::Char('?')).as_deref().ok(),
            Some("question")
        );
        assert_eq!(
            keysym_name(Key::Char('(')).as_deref().ok(),
            Some("parenleft")
        );
        // Out-of-range function keys and unsupported characters fail closed,
        // and the error text never echoes the character (audit-log rule).
        assert!(keysym_name(Key::Function(13)).is_err());
        let error = keysym_name(Key::Char('é')).unwrap_err().to_string();
        assert!(!error.contains('é'), "error echoed the character: {error}");
    }

    /// Chord formatting puts modifiers first (xdotool holds them around the
    /// rest) and joins with `+` (the single-combo form of `key`).
    #[test]
    fn format_chord_orders_modifiers_first() {
        let chord = format_chord(&[Key::Char('s'), Key::Control]).expect("chord");
        assert_eq!(chord, "ctrl+s");
        // Stable partition: modifiers keep their input order.
        let chord = format_chord(&[Key::Shift, Key::Alt, Key::Function(5)]).expect("chord");
        assert_eq!(chord, "shift+alt+F5");
        let chord = format_chord(&[Key::Enter]).expect("chord");
        assert_eq!(chord, "Return");
    }

    /// The open_app child env pins the EXACT key set: the 8 toolkit/backend
    /// overrides with their exact values, the redirected session-bus address
    /// (a set-but-unusable address: libdbus/GDBus do NOT autolaunch a private
    /// bus for it, so bus-dependent features simply see a disconnected bus
    /// instead of reaching the user's real one), and exactly 4 removals
    /// (the host Wayland session variables and the Gecko/session-type
    /// overrides); anything else (PATH etc.) is
    /// inherited, so the override map must contain nothing beyond the pinned
    /// keys. XDG_RUNTIME_DIR is deliberately NOT removed (apps need it).
    #[test]
    fn open_env_pins_exact_keys() {
        let mut command = Command::new("true");
        apply_open_env(
            &mut command,
            ":42",
            Path::new("/tmp/vd-auth"),
            Path::new("/tmp/vd-session"),
        );
        let mut set: Vec<(String, String)> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        for (key, value) in command.get_envs() {
            let key = key.to_string_lossy().into_owned();
            match value {
                Some(value) => set.push((key, value.to_string_lossy().into_owned())),
                None => removed.push(key),
            }
        }
        let expected: Vec<(String, String)> = [
            ("DISPLAY", ":42"),
            ("XAUTHORITY", "/tmp/vd-auth"),
            ("GDK_BACKEND", "x11"),
            ("QT_QPA_PLATFORM", "xcb"),
            ("SDL_VIDEODRIVER", "x11"),
            ("OZONE_PLATFORM", "x11"),
            ("ELECTRON_OZONE_PLATFORM_HINT", "x11"),
            ("LIBGL_ALWAYS_SOFTWARE", "1"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/vd-session/bus"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        for pair in &expected {
            assert!(
                set.contains(pair),
                "open env must set {}={}",
                pair.0,
                pair.1
            );
        }
        assert_eq!(
            set.len(),
            expected.len(),
            "open env must not set anything beyond the pinned keys: {set:?}"
        );
        removed.sort();
        assert_eq!(
            removed,
            vec![
                "MOZ_ENABLE_WAYLAND",
                "WAYLAND_DISPLAY",
                "WAYLAND_SOCKET",
                "XDG_SESSION_TYPE"
            ]
        );
    }

    /// Audit-redaction pin (MAJOR-A): a failed `type` invocation reports the
    /// text argument length-only — the typed text itself (a possible secret)
    /// must never appear in the error text, which lands verbatim in the audit
    /// JSONL. The `key`/`keydown`/`keyup` family masks single-character
    /// alphanumeric keysyms the same way (a chord can spell out a secret one
    /// character at a time) while keeping the fixed vocabulary readable.
    /// Other commands keep their args visible (coordinates, button
    /// numbers — nothing sensitive).
    #[test]
    fn xdotool_error_renders_typed_text_redacted() {
        // The exact shape type_text builds: `type --delay 12 -- <chunk>`.
        let args = vec![
            "type".to_string(),
            "--delay".to_string(),
            "12".to_string(),
            "--".to_string(),
            "s3cret-p4ssword".to_string(),
        ];
        let rendered = render_xdotool_args_for_error(&args);
        assert!(
            rendered.starts_with("type --delay 12 -- "),
            "the non-text args must stay visible: {rendered}"
        );
        assert!(
            rendered.contains("<15 chars redacted>"),
            "the redaction marker must carry the length: {rendered}"
        );
        assert!(
            !rendered.contains("s3cret"),
            "the typed text must not reach the error: {rendered}"
        );
        // Non-type commands are NOT redacted.
        let mouse = vec![
            "mousemove".to_string(),
            "--sync".to_string(),
            "10".to_string(),
            "20".to_string(),
        ];
        assert_eq!(
            render_xdotool_args_for_error(&mouse),
            "mousemove --sync 10 20"
        );
        // The key family masks single-character alphanumeric keysyms (they
        // can spell out typed text) but keeps the fixed vocabulary whole.
        let key = vec!["key".to_string(), "ctrl+s".to_string()];
        let rendered = render_xdotool_args_for_error(&key);
        assert_eq!(rendered, "key ctrl+<1 char>", "{rendered}");
        assert!(
            !rendered.contains('s'),
            "the chord letter leaked: {rendered}"
        );
        // keydown/keyup (hold_key's argv shape) mask identically; a
        // multi-character name like Return or period stays readable.
        let keydown = vec![
            "keydown".to_string(),
            "p".to_string(),
            "a".to_string(),
            "Return".to_string(),
        ];
        assert_eq!(
            render_xdotool_args_for_error(&keydown),
            "keydown <1 char> <1 char> Return"
        );
        let keyup = vec![
            "keyup".to_string(),
            "Return".to_string(),
            "a".to_string(),
            "p".to_string(),
        ];
        assert_eq!(
            render_xdotool_args_for_error(&keyup),
            "keyup Return <1 char> <1 char>"
        );
        let punctuation = vec!["key".to_string(), "period".to_string()];
        assert_eq!(render_xdotool_args_for_error(&punctuation), "key period");
    }

    /// Acceptance-order pin (MAJOR-B): the type_text acceptance path splits
    /// FIRST, so multi-line text is admitted (newlines/tabs become explicit
    /// Return/Tab runs — the executor's Return/Tab arms are reachable) while
    /// the printable-ASCII gate still refuses non-ASCII inside a text chunk.
    #[test]
    fn type_acceptance_splits_newlines_before_the_charset_gate() {
        let runs = plan_type_runs("hello\nworld\tend").expect("multi-line text must be accepted");
        assert_eq!(
            runs,
            vec![
                TypeRun::Text("hello".to_string()),
                TypeRun::Return,
                TypeRun::Text("world".to_string()),
                TypeRun::Tab,
                TypeRun::Text("end".to_string()),
            ]
        );
        // A trailing newline (a form-submit style type) is accepted too.
        assert_eq!(
            plan_type_runs("yes\n").expect("trailing newline"),
            vec![TypeRun::Text("yes".to_string()), TypeRun::Return]
        );
        // CRLF folds before the split (one Return, not two).
        assert_eq!(
            plan_type_runs("a\r\nb").expect("crlf"),
            vec![
                TypeRun::Text("a".to_string()),
                TypeRun::Return,
                TypeRun::Text("b".to_string())
            ]
        );
        // The gate still refuses non-ASCII text chunks, without echoing them.
        let error = plan_type_runs("ok\nhéllo").unwrap_err().to_string();
        assert!(!error.contains("héllo"), "error echoed the text: {error}");
        // Empty text plans to no runs at all (a no-op type).
        assert!(plan_type_runs("").expect("empty").is_empty());
    }

    /// open program/args validation mirrors the tool layer: non-empty,
    /// NUL-free.
    #[test]
    fn open_validation_rejects_empty_and_nul() {
        assert!(validate_open_program("xmessage").is_ok());
        assert!(validate_open_program("/usr/bin/xmessage").is_ok());
        assert!(validate_open_program("").is_err());
        assert!(validate_open_program("a\0b").is_err());
        assert!(validate_open_args(&[]).is_ok());
        assert!(validate_open_args(&["ok".to_string()]).is_ok());
        assert!(validate_open_args(&["ok".to_string(), "bad\0".to_string()]).is_err());
    }

    /// The type charset gate accepts printable ASCII (newlines/tabs are lifted
    /// into Return/Tab runs by split_type_runs before the gate) and refuses
    /// anything else WITHOUT echoing the rejected text (audit-log rule).
    #[test]
    fn type_validation_is_printable_ascii_only() {
        assert!(validate_type_text("hello world 123!@#").is_ok());
        assert!(validate_type_text("").is_ok());
        assert!(validate_type_text("héllo").is_err());
        assert!(validate_type_text("中文").is_err());
        let error = validate_type_text("passé").unwrap_err().to_string();
        assert!(!error.contains("passé"), "error echoed the text: {error}");
    }

    /// Type runs are capped at 200 characters per chunk, with
    /// newlines as separate Return runs between chunks.
    #[test]
    fn type_runs_are_chunked_at_200_chars() {
        let text = "x".repeat(450);
        let runs = split_type_runs(&text, XDOTOOL_TYPE_CHUNK_CHARS);
        let text_runs: Vec<&String> = runs
            .iter()
            .filter_map(|run| match run {
                TypeRun::Text(chunk) => Some(chunk),
                _ => None,
            })
            .collect();
        assert_eq!(text_runs.len(), 3);
        assert_eq!(text_runs[0].chars().count(), 200);
        assert_eq!(text_runs[1].chars().count(), 200);
        assert_eq!(text_runs[2].chars().count(), 50);
        let mixed = split_type_runs("ab\ncd", XDOTOOL_TYPE_CHUNK_CHARS);
        assert_eq!(
            mixed,
            vec![
                TypeRun::Text("ab".to_string()),
                TypeRun::Return,
                TypeRun::Text("cd".to_string())
            ]
        );
    }

    /// The pidfile JSON shape is frozen (the startup sweep reads files from
    /// previous builds): the documented fields, with the optional identity
    /// fields skipped when unrecorded so legacy files stay byte-stable.
    #[test]
    fn pidfile_json_shape_is_pinned() {
        let file = PidFile {
            xvfb_pid: 11,
            wm_pid: Some(12),
            display: ":42".to_string(),
            auth_path: "/tmp/x/Xauthority".to_string(),
            children: vec![13, 14],
            children_detail: vec![
                ChildRecord {
                    pid: 13,
                    program: "xmessage".to_string(),
                    starttime: 4_096,
                },
                ChildRecord {
                    pid: 14,
                    program: "xclock".to_string(),
                    starttime: 4_097,
                },
            ],
            xvfb_starttime: Some(4_094),
            wm_starttime: Some(4_095),
            started_at: 1_730_000_000,
        };
        let value: serde_json::Value = serde_json::to_value(&file).expect("serialize");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "auth_path",
                "children",
                "children_detail",
                "display",
                "started_at",
                "wm_pid",
                "wm_starttime",
                "xvfb_pid",
                "xvfb_starttime"
            ]
        );
        assert_eq!(value["xvfb_pid"], 11);
        assert_eq!(value["wm_pid"], 12);
        assert_eq!(value["display"], ":42");
        assert_eq!(value["children"][1], 14);
        assert_eq!(value["children_detail"][1]["program"], "xclock");
        assert_eq!(value["children_detail"][1]["starttime"], 4_097);
        assert_eq!(value["xvfb_starttime"], 4_094);
        assert_eq!(value["wm_starttime"], 4_095);
        // Round-trip (the sweep's reader).
        let parsed: PidFile =
            serde_json::from_str(&serde_json::to_string(&file).unwrap()).expect("deserialize");
        assert_eq!(parsed, file);
        // The WM-less shape serializes wm_pid as null.
        let value: serde_json::Value = serde_json::to_value(PidFile {
            wm_pid: None,
            wm_starttime: None,
            ..file.clone()
        })
        .expect("serialize");
        assert!(value["wm_pid"].is_null());
        assert!(value.get("wm_starttime").is_none());
        // The legacy shape (empty detail, no start times) drops every
        // optional key.
        let legacy = PidFile {
            children: vec![],
            children_detail: vec![],
            xvfb_starttime: None,
            wm_starttime: None,
            ..file
        };
        let value: serde_json::Value = serde_json::to_value(&legacy).expect("serialize");
        let keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 6, "optional keys must be skipped: {keys:?}");
        assert!(!keys.contains(&"children_detail"));
        assert!(!keys.contains(&"xvfb_starttime"));
        assert!(!keys.contains(&"wm_starttime"));
        // An OLD build's pidfile (no children_detail, no start times) parses:
        // the fields default, and the sweep will skip those kills.
        let legacy_json = r#"{"xvfb_pid":11,"wm_pid":null,"display":"","auth_path":"/x","children":[9],"started_at":1}"#;
        let parsed: PidFile = serde_json::from_str(legacy_json).expect("old pidfile parses");
        assert!(parsed.children_detail.is_empty());
        assert_eq!(parsed.children, vec![9]);
        assert_eq!(parsed.xvfb_starttime, None);
        assert_eq!(parsed.wm_starttime, None);
    }

    /// The probe verdict lists every missing binary and names the distro
    /// packages; a green lookup answers Available.
    #[test]
    fn probe_missing_binaries_name_the_packages() {
        let detail = missing_required_binaries(|_| false).expect("both missing");
        assert!(detail.contains("Xvfb") && detail.contains("xdotool"));
        assert!(detail.contains("`xvfb`") && detail.contains("`xdotool`"));
        let detail = missing_required_binaries(|name| name != "Xvfb").expect("one missing");
        assert!(detail.contains("Xvfb") && !detail.contains("missing: xdotool"));
        // The dynamic `missing: {}` segment must actually name the missing
        // binary (the positive needles above are also satisfied by the
        // unconditional static sentence, so they cannot see the list).
        assert!(
            detail.contains("missing: Xvfb"),
            "the one-missing verdict must name the missing binary: {detail}"
        );
        assert!(
            missing_required_binaries(|_| false)
                .expect("both missing")
                .contains("missing: Xvfb, xdotool"),
            "the both-missing verdict must list both binaries"
        );
        assert!(missing_required_binaries(|_| true).is_none());
    }

    /// The PATH probe finds a well-known binary and rejects nonsense (no
    /// spawning, no shell involvement).
    #[test]
    fn find_on_path_walks_path_without_spawning() {
        assert!(find_on_path("sh"), "a POSIX sh must be on PATH");
        assert!(!find_on_path(""));
        assert!(!find_on_path("/absolute/path"));
        assert!(!find_on_path("pinvou3-no-such-binary-xyz"));
    }

    /// The BGRX→RGBA conversion is pinned on a 2x1 frame: X ZPixmap depth-24
    /// bytes are B,G,R,x per pixel (LSBFirst).
    #[test]
    fn bgrx_to_rgba_conversion_is_pinned() {
        let bgrx = [
            0x10, 0x20, 0x30, 0x00, // pixel 0: B=10 G=20 R=30
            0xFF, 0x80, 0x01, 0x00, // pixel 1
        ];
        let rgba = bgrx_to_rgba(&bgrx, 2, 1).expect("conversion");
        assert_eq!(rgba, vec![0x30, 0x20, 0x10, 0xFF, 0x01, 0x80, 0xFF, 0xFF]);
        assert!(bgrx_to_rgba(&bgrx[..6], 2, 1).is_err(), "truncated input");
    }

    /// The displayfd parser accepts both wire forms ("N\n" per the Xserver
    /// manual, ":N\n" defensively) and rejects garbage, all without spawning.
    #[test]
    fn displayfd_parser_accepts_both_wire_forms() {
        let (read, mut write) = UnixStream::pair().expect("socketpair");
        write.write_all(b"42\n").expect("write");
        assert_eq!(read_display_number(&read).expect("parse"), 42);

        let (read, mut write) = UnixStream::pair().expect("socketpair");
        write.write_all(b":7\n").expect("write");
        assert_eq!(read_display_number(&read).expect("parse"), 7);

        let (read, mut write) = UnixStream::pair().expect("socketpair");
        write.write_all(b"nan\n").expect("write");
        assert!(read_display_number(&read).is_err());

        // EOF before any data = the server died before reporting.
        let (read, write) = UnixStream::pair().expect("socketpair");
        drop(write);
        let error = read_display_number(&read).unwrap_err();
        assert!(error.to_string().contains("closed the display fd"));
    }

    // ---- WM lifecycle pins (spawn argv + dead-WM wind-down) ----

    /// Panic-safety guard for the live `sleep` fixtures: the sweep tests
    /// spawn real `sleep 30` group leaders and clean them up at the end of
    /// the test body — an assertion failure would otherwise leak the live
    /// process past the test binary. The guard's kill is ESRCH-safe, so the
    /// tests' own end-of-body `kill_pid_tree` + `wait` stay untouched.
    struct KillOnDrop(u32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            kill_pid_tree(self.0);
        }
    }

    /// The `open` cap pin (R8 minor): a cap of admitted launches must
    /// refuse another launch with the count-only error, and one freed slot
    /// must pass — removing the gate from `ensure_open_capacity` (or the
    /// call in `open_app`) fails the first assertion. The cap counts the
    /// drain registry's reservations (one taken per admission, held from
    /// admission through the handoff), so the fill is MAX_OPEN_CHILDREN
    /// admissions and freeing a slot is exactly the handoff's release
    /// decision.
    #[test]
    fn open_capacity_refuses_past_the_cap_and_passes_below() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-open-cap-")
            .tempdir()
            .expect("temp session dir");
        let mut backend = backend_with_wm(None, dir.path());
        for _ in 0..MAX_OPEN_CHILDREN {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load, MAX_OPEN_CHILDREN,
                "each admission must hold exactly one reservation"
            );
        }
        let error = backend
            .ensure_open_capacity()
            .err()
            .expect("the cap must refuse another launch");
        assert!(
            error.to_string().contains("32 apps recorded as running"),
            "the cap error must carry the count-only wording (no program text): {error}"
        );
        // One slot freed (the handoff decided no worker will exist) → the
        // gate passes, and the passing gate itself takes the new launch's
        // reservation.
        release_stderr_drain_slot(&backend.stderr_drains);
        backend
            .ensure_open_capacity()
            .expect("below the cap the gate passes");
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load, MAX_OPEN_CHILDREN,
                "the freed slot is back to one held reservation for the new launch"
            );
        }
    }

    /// Round-9 review P2: outstanding diagnostic drains are load the cap
    /// must see — a cap full of reservations where two have already been
    /// converted into still-active drain workers must REFUSE the next
    /// launch (pre-fix the retained work was unaccounted), the refusal
    /// names the retained drains, and once the drains complete their
    /// reservations are released with the prune so the same gate passes
    /// without touching the diagnostics of anything still running.
    #[test]
    fn open_capacity_counts_retained_diagnostic_drains_toward_the_cap() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-open-drains-")
            .tempdir()
            .expect("temp session dir");
        let mut backend = backend_with_wm(None, dir.path());
        // Two retained drain workers, each behind its own admission (the
        // handoff's conversion: publishing a worker spends its launch's
        // reservation, it does not add another). They sleep on their own
        // cancel tokens (a real worker sleeps on it between bounded passes).
        let mut cancels = Vec::new();
        for _ in 0..2 {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let loop_cancel = Arc::clone(&cancel);
            let worker = std::thread::Builder::new()
                .spawn(move || {
                    while !loop_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        std::thread::sleep(OPEN_WATCH_POLL);
                    }
                })
                .expect("test worker");
            cancels.push(Arc::clone(&cancel));
            record_stderr_drain(
                &backend.stderr_drains,
                StderrDrain {
                    cancel,
                    worker: Some(worker),
                },
            );
        }
        for _ in 0..MAX_OPEN_CHILDREN - 2 {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        let error = backend
            .ensure_open_capacity()
            .err()
            .expect("a cap full of reservations with two retained drains must refuse");
        assert!(
            error.to_string().contains("retained diagnostic drains"),
            "the combined refusal must name the retained drains: {error}"
        );
        // The drains complete (their writers exited): the next gate pass
        // prunes them, releases their reservations, and passes. Nothing was
        // cancelled before that.
        for cancel in &cancels {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if prune_finished_drains(&backend.stderr_drains) == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the finished drains must prune promptly"
            );
            std::thread::sleep(OPEN_WATCH_POLL);
        }
        backend
            .ensure_open_capacity()
            .expect("with the retained drains completed the gate passes");
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert!(
                registry.workers.is_empty() && registry.load == MAX_OPEN_CHILDREN - 1,
                "the finished drains' reservations were released and the passing \
                 gate took one for the new launch"
            );
        }
    }

    /// The prune half of the open gate (R11: the cap fixture's records are
    /// all live, so removing `prune_dead_children` used to survive it),
    /// updated for the reservation model: dead records are still pruned —
    /// the kill/pidfile bookkeeping stays truthful and live verified
    /// records survive — but pruning no longer FREES capacity. The dead
    /// leader's admission reservation holds until the reaper handoff
    /// decides (the release below), so a cap-full session refuses even
    /// with a prunable record in the list: "dead means uncounted" became
    /// "released at the handoff decision" (round-9 review P2 window).
    #[test]
    fn open_capacity_prunes_dead_records_before_the_gate() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-open-prune-")
            .tempdir()
            .expect("temp session dir");
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep fixture");
        let pid = sleeper.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("read the fixture's start time");
        let mut dead = exited_child();
        let dead_pid = dead.id();
        // Wait for the exit so the prune observes the zombie deterministically.
        for _ in 0..200 {
            if matches!(dead.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = dead.wait();
        let mut backend = backend_with_wm(None, dir.path());
        // A cap full of admissions beside the children list: cap-1 live
        // records (all the same verified fixture pid) + 1 dead record.
        for _ in 0..MAX_OPEN_CHILDREN {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        let mut children: Vec<ChildRecord> = (0..MAX_OPEN_CHILDREN - 1)
            .map(|_| ChildRecord {
                pid,
                program: "sleep".to_string(),
                starttime,
            })
            .collect();
        children.push(ChildRecord {
            pid: dead_pid,
            program: "true".to_string(),
            starttime: process_starttime(dead_pid).unwrap_or(0),
        });
        backend.children = children;
        // The gate prunes the dead record (kill bookkeeping) but must still
        // REFUSE: the dead-but-unhandoffed leader's reservation holds.
        let error = backend
            .ensure_open_capacity()
            .err()
            .expect("the dead leader's reservation must hold until its handoff decides");
        assert!(
            error.to_string().contains("32 apps recorded as running"),
            "the refusal carries the count-only wording (no published drain): {error}"
        );
        assert_eq!(
            backend.children.len(),
            MAX_OPEN_CHILDREN - 1,
            "the prune must drop the dead record"
        );
        assert!(
            backend.children.iter().all(|record| record.pid == pid),
            "only the live verified records remain"
        );
        // The handoff decision — no writer survived the reap — releases the
        // reservation, and the same gate passes (the live records stay
        // untouched by the reservation accounting).
        release_stderr_drain_slot(&backend.stderr_drains);
        backend
            .ensure_open_capacity()
            .expect("the handoff's release frees the slot");
        assert_eq!(
            backend.children.len(),
            MAX_OPEN_CHILDREN - 1,
            "the live records stay untouched by the reservation accounting"
        );
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }

    /// The discriminating pin for the round-9 P2 handoff window: between
    /// the leader's death (reaped — its children record is prunable) and
    /// the reaper thread publishing the drain worker, the launch was
    /// visible to NEITHER old observation, so an open at the cap boundary
    /// read an under-count and over-admitted. Under the reservation model
    /// the admission reservation covers exactly this window: a cap-full
    /// gate refuses while the dead leader's handoff has not decided, and
    /// the handoff's release decision reopens the slot immediately.
    #[test]
    fn open_reservation_holds_through_the_handoff_window() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-open-window-")
            .tempdir()
            .expect("temp session dir");
        // The window state as a fixture: a leader that is already reaped
        // (its /proc entry is gone, so the gate's prune drops its record)
        // while no drain worker is published yet.
        let mut dead = exited_child();
        let dead_pid = dead.id();
        // Wait for the exit so the prune observes the zombie deterministically.
        for _ in 0..200 {
            if matches!(dead.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = dead.wait();
        let mut backend = backend_with_wm(None, dir.path());
        // Fill the cap through the admissions themselves: each takes
        // exactly one reservation in the same critical section that checked
        // the cap (pre-fix these passes left no state behind).
        for _ in 0..MAX_OPEN_CHILDREN {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        // The leader died after admission, before its handoff: its record
        // sits in children, prunable by the next gate pass.
        backend.children = vec![ChildRecord {
            pid: dead_pid,
            program: "true".to_string(),
            starttime: process_starttime(dead_pid).unwrap_or(0),
        }];
        // Pre-fix this gate read `pruned children (0) + published workers
        // (0)` and ADMITTED past a full cap; the reservation model must
        // refuse while the handoff has not decided.
        let error = backend
            .ensure_open_capacity()
            .err()
            .expect("the reservation must hold through the handoff window");
        assert!(
            error.to_string().contains("32 apps recorded as running"),
            "the refusal carries the count-only wording (no published drain): {error}"
        );
        // The handoff decision — no writer survived the reap — releases the
        // reservation, and the same gate admits again.
        release_stderr_drain_slot(&backend.stderr_drains);
        backend
            .ensure_open_capacity()
            .expect("the handoff's release frees the slot immediately");
    }

    /// The reservation's release arm for completed work: a published drain
    /// worker keeps the slot its launch took (the handoff conversion must
    /// not double-count), the gate stays shut while the work runs, and the
    /// prune that observes the finished worker releases the reservation —
    /// the same gate then passes.
    #[test]
    fn open_reservation_releases_when_the_drain_work_finishes() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-open-release-")
            .tempdir()
            .expect("temp session dir");
        let mut backend = backend_with_wm(None, dir.path());
        // A full cap minus one of plain admissions, then the last slot
        // admitted and converted into a still-active drain worker (the
        // reaper handoff's shape).
        for _ in 0..MAX_OPEN_CHILDREN - 1 {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        backend
            .ensure_open_capacity()
            .expect("the last slot admits");
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loop_cancel = Arc::clone(&cancel);
        let worker = std::thread::Builder::new()
            .spawn(move || {
                while !loop_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
            })
            .expect("test worker");
        record_stderr_drain(
            &backend.stderr_drains,
            StderrDrain {
                // The gate assertions and the finish signal below still need
                // a handle of their own: Arc is not Copy, and the registry
                // takes ownership of its clone.
                cancel: Arc::clone(&cancel),
                worker: Some(worker),
            },
        );
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert!(
                registry.workers.len() == 1 && registry.load == MAX_OPEN_CHILDREN,
                "the handoff conversion must spend the launch's reservation, \
                 never add a second"
            );
        }
        let error = backend
            .ensure_open_capacity()
            .err()
            .expect("a retained drain at the cap must refuse the next launch");
        assert!(
            error.to_string().contains("retained diagnostic drains"),
            "the combined refusal must name the retained drains: {error}"
        );
        // The work finishes (its writer exited): the prune that observes it
        // releases the reservation, and the same gate passes.
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if prune_finished_drains(&backend.stderr_drains) == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the finished drain must prune promptly"
            );
            std::thread::sleep(OPEN_WATCH_POLL);
        }
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load,
                MAX_OPEN_CHILDREN - 1,
                "the finished worker's reservation is released with the prune"
            );
        }
        backend
            .ensure_open_capacity()
            .expect("the released slot admits again");
    }

    /// The just-spawned WM must be recorded in the pidfile BEFORE the
    /// management grace (R11 minor: a crash inside the up-to-3 s grace used
    /// to leave the WM invisible to the startup sweep, because the only
    /// `wm_pid`-bearing write ran after the grace). Drives
    /// `record_spawned_wm` directly with a real sleeping child.
    #[test]
    fn record_spawned_wm_writes_the_pidfile_immediately() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-wm-record-")
            .tempdir()
            .expect("temp session dir");
        let wm = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep fixture");
        let pid = wm.id();
        let _leak_guard = KillOnDrop(pid);
        let mut backend = backend_with_wm(Some(wm), dir.path());
        assert!(
            backend.record_spawned_wm(),
            "a writable session dir must record the WM"
        );
        let raw = std::fs::read_to_string(dir.path().join(PIDFILE_NAME)).expect("pidfile");
        let file: PidFile = serde_json::from_str(&raw).expect("parse pidfile");
        assert_eq!(
            file.wm_pid,
            Some(pid),
            "the just-spawned WM must be in the pidfile before the grace"
        );
        let _ = backend.wm.as_mut().expect("wm held").kill();
        let _ = backend.wm.take().expect("wm held").wait();
    }

    /// The failure leg of the same contract: when the pidfile cannot be
    /// written, the just-spawned WM would be unsweepable — the WM is wound
    /// down (the held handle pins the pid) and the managed-display claim
    /// dropped, instead of stranding an invisible WM.
    #[test]
    fn record_spawned_wm_failure_winds_the_wm_down() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-wm-record-fail-")
            .tempdir()
            .expect("temp dir root");
        // A session_dir that is a FILE: the atomic-write parent dir exists
        // but the pidfile path's parent is not a directory, so the write
        // fails deterministically.
        let blocker = dir.path().join("session");
        std::fs::write(&blocker, b"not a dir").expect("write blocker file");
        let wm = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep fixture");
        let pid = wm.id();
        let _leak_guard = KillOnDrop(pid);
        let mut backend = backend_with_wm(Some(wm), &blocker);
        assert!(
            !backend.record_spawned_wm(),
            "a failed pidfile write must refuse the record"
        );
        assert!(backend.wm.is_none(), "the unwritable WM must be wound down");
        assert_eq!(
            backend.wm_program, None,
            "the unwritable WM must not keep the managed-display claim"
        );
    }

    /// Wiring pin: `spawn_wm` must record the WM BEFORE the management
    /// grace — the whole point of the early write is crash-window
    /// visibility, so reordering (or dropping the call) must fail here.
    #[test]
    fn spawn_wm_records_the_wm_before_the_grace() {
        let prod = production_source();
        let record = prod
            .find("if !self.record_spawned_wm() {")
            .expect("spawn_wm must call record_spawned_wm before the grace");
        let verify = prod
            .find("self.verify_wm_management(program);")
            .expect("spawn_wm must still verify management");
        assert!(
            record < verify,
            "the pidfile record must run before the management grace"
        );
    }

    /// The production half of this file (everything above the test
    /// module), so source-shape pins assert against shipped code and not
    /// against their own assert strings.
    fn production_source() -> &'static str {
        let src = include_str!("linux_virtual.rs");
        let tests_start = src.find("mod tests {").expect("tests module marker");
        &src[..tests_start]
    }

    /// R15 mutation pin: the release/teardown kill wiring must stay
    /// identity-gated. The gate helper and the sweep have live fixtures,
    /// but the two CALL SITES (`kill_verified_children` in
    /// `kill_recorded_processes` and `release_os_grant`) were only
    /// exercised by the opt-in live suite — a CI-only revert of either
    /// site to raw-pid killing passed every leg. The definition plus both
    /// call sites must exist in the production source.
    #[test]
    fn child_kills_stay_identity_gated_on_release_and_teardown() {
        let src = production_source();
        assert_eq!(
            src.matches("kill_verified_children(").count(),
            3,
            "the definition and BOTH call sites (teardown + release) must \
             exist; deleting either call site reverts that path to raw-pid \
             killing, which only the opt-in live suite catches otherwise"
        );
    }

    /// Mutation pin (R12): an errored `try_wait` must be RE-CONFIRMED
    /// through `/proc` before a held handle is dropped — treating the error
    /// as death used to orphan a LIVE Xvfb (no teardown kill, no pidfile
    /// record) and let the lazy respawn create a second server in the same
    /// session dir (`server_alive`), and abandon a live WM
    /// (`detect_dead_wm`). The re-confirmation shape must exist at exactly
    /// the three sites; reverting any to unconditional-death removes it
    /// and fails here. The third site (R14) is `verify_wm_management`'s
    /// in-grace poll: a spurious wait error on a LIVE WM used to abandon
    /// it unrecorded and drop the managed-display claim.
    #[test]
    fn wait_errors_are_reconfirmed_through_proc_before_death() {
        let prod = production_source();
        assert_eq!(
            prod.matches("Err(_) => !process_runs(child.id())").count(),
            3,
            "all held-handle liveness probes (server_alive, detect_dead_wm, \
             verify_wm_management) must re-confirm a wait error through /proc"
        );
    }

    /// R18: the parser test feeds bytes straight into
    /// `stat_state_and_starttime`, so it cannot see a revert of the READ
    /// SITES back to `read_to_string` — the exact R9 defect (a child whose
    /// prctl comm is non-UTF-8 fails the whole read, and every
    /// identity-gated kill skips a LIVE app with a false "already exited"
    /// log) silently returning while every other test stays green. The
    /// byte-read call shape must exist at both sites.
    #[test]
    fn identity_reads_stay_lossy_byte_reads() {
        let prod = production_source();
        assert_eq!(
            prod.matches(r#"std::fs::read(format!("/proc/{pid}/stat"))"#)
                .count(),
            2,
            "process_runs and process_starttime must both read the stat file \
             as BYTES (lossy-converted in the parser) — a read_to_string \
             revert fails the read on non-UTF-8 comm and skips live apps \
             from every identity-gated kill"
        );
    }

    /// R18: the grace-expiry wind-down arm of `verify_wm_management` was
    /// pinned nowhere — a live WM that never publishes the EWMH marker must
    /// be terminated, its claim dropped, and its pidfile record pruned when
    /// the grace expires (neither the died-before-managing arm nor the
    /// mid-session arm covers it; deleting the whole arm left every leg
    /// green while production misclaimed a managed display and stranded a
    /// live recorded WM). Real child process, real pidfile assertions; no
    /// X server, so the EWMH check answers false every tick and the grace
    /// (3 s) runs out deterministically.
    #[test]
    fn unmanaging_wm_is_wound_down_at_grace_expiry() {
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-wm-grace-")
            .tempdir()
            .expect("temp session dir");
        let wm = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep fixture");
        let _leak_guard = KillOnDrop(wm.id());
        let mut backend = backend_with_wm(Some(wm), dir.path());
        std::fs::write(dir.path().join(PIDFILE_NAME), "{}").expect("seed pidfile");
        backend.verify_wm_management("mutter");
        assert!(
            backend.wm.is_none(),
            "a live WM that never takes management must be wound down at \
             grace expiry"
        );
        assert!(
            backend.wm_program.is_none(),
            "the managed-display claim must be dropped at grace expiry"
        );
        let file: PidFile = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(PIDFILE_NAME)).expect("pidfile"),
        )
        .expect("parse pidfile");
        assert_eq!(
            file.wm_pid, None,
            "the wound-down WM's record must be pruned from the pidfile"
        );
    }

    /// Mutation pin (R11 M2): recorded/model-supplied program names must
    /// render ONLY through `logged_program`'s Debug escaping — a plain
    /// `{}` / `{name:?}` format revert at any of the five sites would re-open the
    /// newline log-forgery channel the R9/R10 fix closed (until this pin,
    /// that revert passed the whole suite). The static WM-candidate sites
    /// (`'{program}'` in spawn_wm/verify_wm_management) print constant
    /// candidate names and are deliberately not covered here.
    #[test]
    fn recorded_program_names_never_render_plain_in_logs() {
        let prod = production_source();
        // EXACT call-site counts: a revert at any single site (back to the
        // bare `'{:?}'` + positional-arg shape the sites shipped before the
        // R9/R10 fix) lowers the count and fails here — the shape a plain
        // substring assert cannot see.
        assert_eq!(
            prod.matches("logged_program(&record.program)").count(),
            4,
            "all four recorded-child log sites must render through logged_program"
        );
        assert_eq!(
            prod.matches("logged_program(&argv0)").count(),
            1,
            "the child-controlled argv0 must render through logged_program"
        );
        assert_eq!(
            prod.matches("logged_program(program)").count(),
            3,
            "all three model-supplied program log sites — the launch log, the \
             early-exit log AND the reaper-failure kill log (R16) — must render \
             through logged_program"
        );
        assert!(
            prod.contains("virtual display: launched {} on"),
            "the launch log must render the program via a helper argument"
        );
        assert!(
            prod.contains("killed and reaped {} on"),
            "the reaper-failure kill log must render the program via a helper \
             argument too (it is the same model-supplied text)"
        );
        assert!(
            !prod.contains("launched {program:?}") && !prod.contains("launched {program}"),
            "the launch log must not interpolate the model-supplied program name directly"
        );
    }

    /// The open spawn-failure error keeps the generic redacted message
    /// (R7 rule, source pin — the path needs a live server to drive).
    #[test]
    fn open_spawn_failure_error_names_no_program() {
        let prod = production_source();
        assert!(
            prod.contains("open: cannot spawn the requested program"),
            "the spawn failure must keep the generic redacted message"
        );
        assert!(
            !prod.contains("cannot spawn the requested program: {program}"),
            "the spawn failure must not interpolate the model-supplied program name"
        );
    }

    /// Test-side drain sweep over a backend's registry: prune the finished
    /// workers (releasing their capacity reservations with them) and return
    /// the count of the still-active ones — the same locked pass the open
    /// gate performs.
    fn prune_finished_drains(drains: &std::sync::Mutex<StderrDrainRegistry>) -> usize {
        let mut registry = lock_stderr_drains(drains);
        prune_finished_and_release_locked(&mut registry)
    }

    /// An already-exited child (exits within milliseconds of spawn; the
    /// verify loop's 100 ms ticks absorb the exec window).
    fn exited_child() -> Child {
        Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn true")
    }

    fn backend_with_wm(child: Option<Child>, dir: &Path) -> VirtualX11Backend {
        VirtualX11Backend {
            session_dir: dir.to_path_buf(),
            cookie: [0u8; 16],
            hostname: "host".to_string(),
            auth_path: dir.join("auth"),
            authority_relocated: false,
            display: ":99".to_string(),
            xvfb: None,
            wm: child,
            wm_program: Some("mutter"),
            children: Vec::new(),
            stderr_drains: Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
            xdotool_path: PathBuf::from("/usr/bin/xdotool"),
            wm_lost: std::sync::atomic::AtomicBool::new(false),
            warnings: Vec::new(),
            cancel: None,
        }
    }

    /// The spawn argv is pinned per candidate: mutter — and only mutter —
    /// gets `--x11` (its ≥3.30 bare default is the Wayland-compositor mode,
    /// which never manages this display on an X host and nests against the
    /// user's session on a Wayland host). Dropping the flag is the exact
    /// regression that silently disabled WM management on GNOME while every
    /// other check stayed green.
    #[test]
    fn wm_spawn_args_pin_the_x11_flag_for_mutter_only() {
        assert_eq!(wm_spawn_args("mutter"), &["--x11"]);
        for candidate in ["openbox", "xfwm4", "marco", "fluxbox", "i3"] {
            assert!(
                wm_spawn_args(candidate).is_empty(),
                "{candidate} must not gain flags meant for mutter"
            );
        }
    }

    /// A WM that dies BEFORE taking management must be wound down and the
    /// managed-display claim dropped: `wm_program` back to None, the held
    /// handle released, and the pidfile rewrite must stop listing the WM —
    /// the same honest WM-less degradation as an absent candidate.
    #[test]
    fn verify_wm_management_winds_down_a_wm_that_died_before_managing() {
        let home = IsolatedHome::take("wm-winddown");
        let dir = home.vd_root().join("wm-winddown-session");
        std::fs::create_dir_all(&dir).expect("session dir");
        let mut backend = backend_with_wm(Some(exited_child()), &dir);
        backend.verify_wm_management("mutter");
        assert_eq!(
            backend.wm_program, None,
            "a dead WM must not keep the managed-display claim"
        );
        assert!(backend.wm.is_none(), "the dead WM handle must be dropped");
        let raw = std::fs::read_to_string(dir.join(PIDFILE_NAME)).expect("pidfile");
        let file: PidFile = serde_json::from_str(&raw).expect("parse pidfile");
        assert_eq!(
            file.wm_pid, None,
            "the wound-down WM must disappear from the pidfile"
        );
    }

    /// A WM that died between actions flips the claim at the entry check
    /// too (`detect_dead_wm`): same honest degradation, same pidfile prune.
    #[test]
    fn detect_dead_wm_flips_the_claim_and_prunes_the_pidfile() {
        let home = IsolatedHome::take("wm-dead-flip");
        let dir = home.vd_root().join("wm-dead-session");
        std::fs::create_dir_all(&dir).expect("session dir");
        let mut backend = backend_with_wm(Some(exited_child()), &dir);
        // The child exits within milliseconds of spawn; wait for the exit so
        // the single-shot dead-check below observes it deterministically.
        for _ in 0..200 {
            if matches!(
                backend.wm.as_mut().expect("wm held").try_wait(),
                Ok(Some(_))
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        backend.detect_dead_wm();
        assert_eq!(backend.wm_program, None);
        assert!(backend.wm.is_none());
        let raw = std::fs::read_to_string(dir.join(PIDFILE_NAME)).expect("pidfile");
        let file: PidFile = serde_json::from_str(&raw).expect("parse pidfile");
        assert_eq!(file.wm_pid, None);
        // The death must be model-visible, not log-only: the flag flips and
        // the target note grows by the appended sentence — append-only
        // (prefix-stable over the base note), the shape the tool layer's
        // late-delta channel watches (R13).
        assert!(
            backend.wm_lost.load(Ordering::Relaxed),
            "detect_dead_wm must flip the mid-session death flag"
        );
        let after = backend.capabilities().target_note;
        let base = capability_target_note(&backend.display);
        assert!(
            after.starts_with(&base),
            "the note must stay prefix-stable with the base note: {after}"
        );
        assert!(
            after.contains("exited mid-session"),
            "the death sentence must ride the target note: {after}"
        );
    }

    /// The dead-server `mouse_up` stays the harmless no-op the
    /// emergency-cleanup contract promises — the release/stop paths lean on
    /// it after a server crash, and an up for a button a fresh server cannot
    /// have held must not lazily respawn the whole Xvfb stack (seconds of
    /// spawn work on a detached thread). Mutation pin (R6): removing the
    /// `server_alive` short-circuit turns this into a respawn attempt, and
    /// the session dir below deliberately does not exist so that attempt
    /// answers the explicit session-dir-gone error instead of booting a real
    /// server inside a unit test.
    #[test]
    fn mouse_up_on_a_dead_server_is_a_noop_without_a_respawn() {
        let home = IsolatedHome::take("mouseup-dead-server");
        let mut backend = VirtualX11Backend {
            session_dir: home.vd_root().join("vanished-session"),
            cookie: [0u8; 16],
            hostname: "host".to_string(),
            auth_path: home.vd_root().join("vanished-auth"),
            authority_relocated: false,
            display: ":99".to_string(),
            xvfb: Some(exited_child()),
            wm: None,
            wm_program: None,
            children: Vec::new(),
            stderr_drains: Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
            xdotool_path: PathBuf::from("/usr/bin/xdotool"),
            wm_lost: std::sync::atomic::AtomicBool::new(false),
            warnings: Vec::new(),
            cancel: None,
        };
        // The child exits within milliseconds of spawn; wait for the exit so
        // the dead-server short-circuit below observes it deterministically.
        for _ in 0..200 {
            if matches!(
                backend.xvfb.as_mut().expect("server held").try_wait(),
                Ok(Some(_))
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = backend.mouse_up(MouseButton::Left);
        assert!(
            result.is_ok(),
            "the emergency-cleanup up must stay a harmless no-op: {result:?}"
        );
        assert!(
            !backend.server_alive(),
            "the dead server must not have been respawned by mouse_up"
        );
        // R7: the death observation dropped the reaped handle, so no later
        // kill path can fire by number against a recycled pid.
        assert!(
            backend.xvfb.is_none(),
            "a reaped Xvfb handle must not stay held (pid no longer pinned)"
        );
    }

    /// Mutation pin (R7 MAJOR-1): once a death observation reaps the Xvfb
    /// zombie, the held handle no longer pins the pid — the kernel released
    /// it for recycling. `server_alive` must drop the handle at that exact
    /// moment so [`Self::kill_recorded_processes`]'s by-number wind-down can
    /// never signal a pid an unrelated process now owns. Before the fix, the
    /// handle stayed `Some` here and the teardown kills fired on it blindly.
    #[test]
    fn server_alive_drops_a_reaped_xvfb_handle() {
        let home = IsolatedHome::take("reaped-handle-drop");
        let mut backend = VirtualX11Backend {
            session_dir: home.vd_root().join("vanished-session"),
            cookie: [0u8; 16],
            hostname: "host".to_string(),
            auth_path: home.vd_root().join("vanished-auth"),
            authority_relocated: false,
            display: ":99".to_string(),
            xvfb: Some(exited_child()),
            wm: None,
            wm_program: None,
            children: Vec::new(),
            stderr_drains: Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
            xdotool_path: PathBuf::from("/usr/bin/xdotool"),
            wm_lost: std::sync::atomic::AtomicBool::new(false),
            warnings: Vec::new(),
            cancel: None,
        };
        // Wait for the exit so the first observation deterministically reaps.
        for _ in 0..200 {
            if matches!(
                backend.xvfb.as_mut().expect("server held").try_wait(),
                Ok(Some(_))
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !backend.server_alive(),
            "the reaped server must be observed dead"
        );
        assert!(
            backend.xvfb.is_none(),
            "the reaped handle must be dropped, not kept for the kill paths"
        );
        // And the answer stays stable (no handle, no respawn attempt here).
        assert!(!backend.server_alive());
    }

    // ---- crash-orphan sweep (fixture: fake dirs + real child processes) ----

    fn write_pidfile(dir: &Path, file: &PidFile) {
        std::fs::write(
            dir.join(PIDFILE_NAME),
            serde_json::to_string(file).expect("serialize pidfile"),
        )
        .expect("write pidfile");
    }

    /// A pidfile with a huge (nonexistent, out-of-i32-range) pid is swept as a
    /// no-op: the identity gate finds no cmdline (the process is gone) and
    /// skips the kill, and the dir is still removed.
    #[test]
    fn sweep_handles_a_nonexistent_pid_as_noop_and_removes_the_dir() {
        let home = IsolatedHome::take("sweep-noop");
        let session = home.vd_root().join("vd-dead");
        std::fs::create_dir_all(&session).expect("create session dir");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_000, // > i32::MAX: kill_pid_tree refuses
                wm_pid: None,
                display: ":1".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans();
        assert!(!session.exists(), "the swept dir must be removed");
    }

    /// Pid-recycling pin (MINOR-1), live fixture: a stale pidfile claiming a
    /// live `sleep` process as the Xvfb must NOT get it killed — the identity
    /// gate reads /proc/<pid>/cmdline, sees `sleep` instead of the recorded
    /// "Xvfb" role, and skips-and-logs. Without the gate, killing by number
    /// alone could take out the unrelated process that recycled the pid. The
    /// pidfile records the fixture's REAL kernel start time, so the skip is
    /// attributable to the role half of the gate alone (an unrecorded start
    /// time would make the starttime-None arm skip regardless — the
    /// dead-arm shape the R17 review mutation-proved). The stale session
    /// dir itself is still consumed.
    #[test]
    fn sweep_skips_a_recorded_pid_whose_cmdline_does_not_match_the_role() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-mismatch");
        let session = home.vd_root().join("vd-recycled");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: pid,
                xvfb_starttime: process_starttime(pid),
                wm_pid: None,
                display: ":3".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans(); // real /proc lookup: sleep ≠ the recorded "Xvfb" role
        // Give an (incorrect) async group kill no chance to hide, then check
        // via the held Child handle (a SIGKILLed child shows up as reaped).
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a recorded pid whose cmdline does not name Xvfb must be untouched"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        // Clean up the fixture via the sanctioned tree kill.
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// The WM arm of the role gate, live fixture: a stale pidfile claiming a
    /// live `sleep` process as the WM (`wm_pid`) must NOT get it killed —
    /// the gate reads /proc/<pid>/cmdline, sees a basename outside
    /// WM_CANDIDATES, and skips-and-logs. As with the server fixture, the
    /// pidfile records the fixture's REAL start time so the skip is
    /// attributable to the role half alone (the R17 dead-arm shape is
    /// closed). The dir is still consumed.
    #[test]
    fn sweep_skips_a_recorded_wm_whose_cmdline_is_not_a_wm() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-wm-mismatch");
        let session = home.vd_root().join("vd-wm");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_005,
                wm_pid: Some(pid),
                wm_starttime: process_starttime(pid),
                display: ":7".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans(); // real /proc lookup: sleep is not a WM candidate
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a recorded wm pid whose cmdline names no WM candidate must be untouched"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// The role-matching table itself: the server role matches only "Xvfb",
    /// the WM role matches exactly the spawn candidates, and neither role
    /// accepts the other side's programs (a real WM is not an Xvfb; Xvfb is
    /// not a WM candidate).
    #[test]
    fn sweep_role_gate_pins_xvfb_and_wm_membership() {
        assert!(role_matches("Xvfb", "Xvfb"), "the server role matches Xvfb");
        assert!(
            !role_matches("sleep", "Xvfb"),
            "an unrelated basename must not satisfy the server role"
        );
        for candidate in WM_CANDIDATES {
            assert!(
                role_matches(candidate, "wm"),
                "every spawn candidate must satisfy the wm role: {candidate}"
            );
        }
        assert!(
            !role_matches("mutter", "Xvfb"),
            "a WM candidate must not satisfy the server role"
        );
        assert!(
            !role_matches("Xvfb", "wm"),
            "the server must not satisfy the wm role"
        );
        assert!(
            !role_matches("not-a-wm", "wm"),
            "an unrelated basename must not satisfy the wm role"
        );
    }

    /// The matching side of the identity gate for the SERVER role: with an
    /// argv[0] lookup that REPORTS the recorded role for the fixture pid, a
    /// live process recorded as the pidfile's Xvfb (a `sleep` process as
    /// group leader — a real Xvfb cannot be spawned in a unit test) must die
    /// when the sweep reads its pid from a pidfile, and its dir must be
    /// removed. The child-ROLE arm of the same gate is pinned separately by
    /// `sweep_kills_a_recorded_child_whose_identity_matches`, and the gate
    /// INSIDE `kill_verified_children` itself by
    /// `kill_verified_children_decides_on_recorded_identity` (R16).
    #[test]
    fn sweep_kills_a_live_recorded_server_whose_argv0_matches() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-live");
        let session = home.vd_root().join("vd-live");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: pid,
                display: ":2".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                xvfb_starttime: Some(starttime),
                started_at: 0,
                ..Default::default()
            },
        );
        // The fake lookup simulates the genuine Xvfb argv[0] for the fixture
        // pid (a real Xvfb cannot be spawned in a unit test); everything else
        // uses the real /proc. The recorded start time is the fixture's real
        // one, so BOTH identity halves verify.
        sweep_orphans_with(|p| {
            if p == pid {
                Some("Xvfb".to_string())
            } else {
                process_argv0(p)
            }
        });
        // Poll for the group kill to take effect (SIGKILL is async). The
        // death is observed via the held Child handle: a SIGKILLed child
        // lingers as an unreaped zombie, where kill(pid, 0) still succeeds.
        let mut gone = false;
        for _ in 0..60 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "the recorded child must be dead after the sweep");
        assert!(!session.exists(), "the swept dir must be removed");
        let _ = child.wait();
    }

    /// The start-time half of the server/WM gate, live fixture: a stale
    /// pidfile whose recorded pid satisfies the ROLE check (injected argv[0]
    /// = "Xvfb") but whose recorded start time no longer matches /proc (the
    /// recycle shape — a different same-named process now owns the pid)
    /// must NOT be killed.
    #[test]
    fn sweep_skips_an_xvfb_record_whose_starttime_does_not_match() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-xvfb-stale");
        let session = home.vd_root().join("vd-xvfb-stale");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: pid,
                display: ":8".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                xvfb_starttime: Some(starttime.wrapping_add(1)),
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans_with(|p| {
            if p == pid {
                Some("Xvfb".to_string())
            } else {
                process_argv0(p)
            }
        });
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a recorded pid whose start time no longer matches must be untouched even \
             when the role matches"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// The legacy arm of the server/WM gate: an older build's pidfile records
    /// no start time at all (`None`), which cannot be verified — the kill is
    /// SKIPPED even with a matching role, the safe direction.
    #[test]
    fn sweep_skips_an_xvfb_record_without_a_recorded_starttime() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-xvfb-nostart");
        let session = home.vd_root().join("vd-xvfb-nostart");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: pid,
                display: ":9".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![],
                children_detail: vec![],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans_with(|p| {
            if p == pid {
                Some("Xvfb".to_string())
            } else {
                process_argv0(p)
            }
        });
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a pidfile without a recorded start time must not be killed by role alone"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// A live `sleep` fixture recorded as an open_app child WITH full kill
    /// identity (program "sleep" + its real /proc starttime) must die when
    /// the sweep fires — the matching arm of the children gate, mirroring
    /// the Xvfb-role pins above.
    #[test]
    fn sweep_kills_a_recorded_child_whose_identity_matches() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-child-match");
        let session = home.vd_root().join("vd-child");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_001,
                wm_pid: None,
                display: ":4".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![pid],
                children_detail: vec![ChildRecord {
                    pid,
                    program: "sleep".to_string(),
                    starttime,
                }],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans();
        let mut gone = false;
        for _ in 0..60 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "an identity-verified child must be killed");
        assert!(!session.exists(), "the swept dir must be removed");
        let _ = child.wait();
    }

    /// R16: the identity gate must hold INSIDE `kill_verified_children`'s
    /// body, not only at the sweep layer. The ==3 call-site pin covers
    /// call-site deletion and the sweep fixtures cover `sweep_orphans`' use
    /// of the gate — but a CI-only revert inside the body
    /// (`child_identity_matches` → `true`, i.e. unconditional
    /// `kill_pid_tree`) kept the call-site count and passed every leg. A
    /// live fixture recorded with a deliberately WRONG start time must
    /// SURVIVE the call (and report zero kills); the same record with the
    /// CORRECT start time must die.
    #[test]
    fn kill_verified_children_decides_on_recorded_identity() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        let wrong = ChildRecord {
            pid,
            program: "sleep".to_string(),
            starttime: starttime.wrapping_add(999_999),
        };
        let killed = kill_verified_children(&[wrong]);
        assert_eq!(
            killed, 0,
            "an identity-mismatched record must not be counted as killed"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a live child recorded under a WRONG start time must survive the \
             verified kill — the gate lives in kill_verified_children's body, \
             not only in the sweep"
        );
        let right = ChildRecord {
            pid,
            program: "sleep".to_string(),
            starttime,
        };
        let killed = kill_verified_children(&[right]);
        assert_eq!(killed, 1, "an identity-verified record must be killed");
        let mut gone = false;
        for _ in 0..60 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "the verified child must actually die");
        let _ = child.wait();
    }

    /// The exec arm of the children gate: a child that kept its pid and
    /// kernel start time but changed its program image (the `bash -c 'app'`
    /// tail-exec shape — recorded as `xmessage` here, running as something
    /// else) must STILL be killed by the sweep. The start time is the
    /// recycling-proof identity; the program name is a diagnostic only.
    #[test]
    fn sweep_kills_a_child_that_changed_program_but_keeps_its_starttime() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-child-exec");
        let session = home.vd_root().join("vd-child2");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_002,
                wm_pid: None,
                display: ":5".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![pid],
                children_detail: vec![ChildRecord {
                    pid,
                    // Deliberately wrong: the exec'd image's argv[0] no longer
                    // matches what was recorded at spawn time.
                    program: "xmessage".to_string(),
                    starttime,
                }],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans();
        let mut gone = false;
        for _ in 0..60 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            gone,
            "a start-time-verified child must be killed even when its program name changed"
        );
        assert!(!session.exists(), "the swept dir must be removed");
        let _ = child.wait();
    }

    /// The recycling arm of the children gate: the same pid recorded with a
    /// start time that NO LONGER matches /proc (the recycled process's kernel
    /// start time can never reproduce the recorded value) must survive the
    /// sweep — killing by number alone could take out an unrelated process.
    #[test]
    fn sweep_skips_a_recorded_child_whose_starttime_does_not_match() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-child-mismatch");
        let session = home.vd_root().join("vd-child2b");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        let starttime = process_starttime(pid).expect("fixture /proc stat readable");
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_002,
                wm_pid: None,
                display: ":5".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![pid],
                children_detail: vec![ChildRecord {
                    pid,
                    program: "sleep".to_string(),
                    starttime: starttime.wrapping_add(1),
                }],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "a child whose start time no longer matches the record must be untouched"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// An old build's pidfile (children listed WITHOUT kill identity) cannot
    /// be verified, so the sweep must SKIP those kills — the safe direction
    /// when a pid number may have been recycled. The dir itself is consumed.
    #[test]
    fn sweep_skips_children_listed_without_identity_detail() {
        if Command::new("sleep").arg("0").status().is_err() {
            eprintln!("skipping: no `sleep` binary on this platform");
            return;
        }
        let home = IsolatedHome::take("sweep-child-nodetail");
        let session = home.vd_root().join("vd-child3");
        std::fs::create_dir_all(&session).expect("create session dir");
        let mut command = Command::new("sleep");
        command.arg("30");
        std_process_group_leader(&mut command);
        let mut child = command.spawn().expect("spawn sleep fixture");
        let pid = child.id();
        let _leak_guard = KillOnDrop(pid);
        write_pidfile(
            &session,
            &PidFile {
                xvfb_pid: 4_000_000_003,
                wm_pid: None,
                display: ":6".to_string(),
                auth_path: session.join(AUTHORITY_FILE_NAME).display().to_string(),
                children: vec![pid],
                children_detail: vec![],
                started_at: 0,
                ..Default::default()
            },
        );
        sweep_orphans();
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "children without kill identity must not be killed by number alone"
        );
        assert!(!session.exists(), "the stale session dir is still consumed");
        kill_pid_tree(pid);
        let _ = child.wait();
    }

    /// The stat parser reads BYTES with lossy text conversion: a process
    /// that renamed itself (prctl PR_SET_NAME) to non-UTF-8 bytes must not
    /// fail the identity gate — the R9 review found a `read_to_string`
    /// here made a live renamed child unverifiable, so every identity-gated
    /// kill skipped it with a false "already exited" log. Also pins the
    /// comm-with-parens/spaces anchoring and the strict malformed shape.
    #[test]
    fn stat_parsing_survives_non_utf8_and_paren_comm() {
        // comm holds spaces, a ')', and a raw 0xFF byte; after the LAST ')'
        // follow state (index 0) and 18 filler fields before starttime
        // (index 19).
        let stat = b"42 (my) we\xff name) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 22"
            .as_slice();
        assert_eq!(
            stat_state_and_starttime(stat),
            Some((b'R', 12345)),
            "comm with parens/spaces/non-UTF-8 bytes must not break the parse"
        );
        // A zombie is reported so `process_runs` can treat it as dead.
        let zombie = b"7 (zombie) Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99 22".as_slice();
        assert_eq!(stat_state_and_starttime(zombie), Some((b'Z', 99)));
        // Malformed shapes fail closed (None), never panic or guess.
        assert_eq!(stat_state_and_starttime(b"42 (unclosed"), None);
        assert_eq!(stat_state_and_starttime(b"42 (x) R"), None);
        assert_eq!(stat_state_and_starttime(b""), None);
    }

    /// The model-facing target note must keep its residuals (the pure
    /// helper rides the REAL string, so deleting a sentence fails this
    /// test instead of passing every non-live CI leg — the raw-Wayland
    /// escape sentence previously rode only the env-gated live test).
    #[test]
    fn target_note_discloses_the_isolation_residuals() {
        let note = capability_target_note("screen");
        assert!(
            note.contains("raw Wayland"),
            "the raw-Wayland compositor escape must be disclosed to the model"
        );
        assert!(
            note.contains("stopping the session closes the apps opened on it"),
            "the Linux wind-down contract must be stated"
        );
        assert!(
            note.contains("normal user file and network access"),
            "opened apps run with the account's normal access — disclosed"
        );
        assert!(
            note.contains("audio and camera"),
            "the shared-session-service residual must be disclosed"
        );
    }

    /// The mid-session WM-death sentence rides the target note (the
    /// late-delta channel's only current Linux producer), and the healthy
    /// note must stay free of it. Pin both legs of
    /// [`capability_target_note_with`] so the sentence cannot regress to
    /// log-only (R13) or leak into a healthy session's note.
    #[test]
    fn target_note_wm_death_leg_is_gated_on_the_flag() {
        let healthy = capability_target_note_with(false, ":99");
        assert!(
            !healthy.contains("exited mid-session"),
            "a healthy session must not carry the WM-death sentence: {healthy}"
        );
        let dead = capability_target_note_with(true, ":99");
        assert!(
            dead.starts_with(&healthy),
            "the death disclosure must append (prefix-stable) for the delta channel"
        );
        assert!(
            dead.contains("exited mid-session") && dead.contains("without decorations"),
            "the WM-death sentence must state the observable consequence: {dead}"
        );
    }

    /// The isolation note must keep its residuals — and the group-escape
    /// exception must state the REAL escape class: any app that leaves its
    /// launched process group (double-fork daemon OR job-control setpgid),
    /// not only the double-fork shape (the R10 review corrected the
    /// wording; narrowing it back must fail here on a normal CI leg).
    #[test]
    fn isolation_notes_disclose_the_wind_down_and_escapes() {
        let notes = capability_isolation_notes();
        assert!(
            notes.contains("winds down the apps opened on the virtual display"),
            "the Stop wind-down contract must be stated"
        );
        // R15: the wind-down is a group SIGKILL with no TERM-first grace —
        // the note must state the abruptness (unsaved work is lost), not
        // just "winds down".
        assert!(
            notes.contains("ended as a group without a grace period"),
            "the wind-down abruptness (unsaved work is lost) must be stated"
        );
        assert!(
            notes.contains("leaves its launched process group"),
            "the group-escape exception must state the process-group escape \
                 class, not a narrower double-fork-only claim"
        );
        assert!(
            notes.contains("setpgid"),
            "the job-control setpgid escape shape must be named"
        );
        assert!(
            notes.contains("audio and camera"),
            "the unredirectable shared-service residual must be disclosed"
        );
        assert!(
            notes.contains("session bus is disconnected"),
            "the dead session-bus address behavior must be disclosed"
        );
        assert!(
            notes.contains("raw Wayland"),
            "the raw-Wayland compositor escape must be disclosed here too"
        );
    }

    /// The identity pieces are pure and locally pinable: basename_of strips
    /// paths, and the start-time reader returns the same monotonic value on
    /// repeated reads of a live pid (and None for a nonsense pid).
    #[test]
    fn identity_helpers_pin_basename_and_starttime() {
        assert_eq!(basename_of("xmessage"), "xmessage");
        assert_eq!(basename_of("/usr/bin/xmessage"), "xmessage");
        assert_eq!(basename_of(""), "");
        let mine = process_starttime(std::process::id()).expect("own /proc stat readable");
        assert!(mine > 0, "a real start time is a positive tick count");
        assert_eq!(
            process_starttime(std::process::id()),
            Some(mine),
            "start time is stable across reads"
        );
        assert_eq!(process_starttime(4_000_000_004), None);
    }

    /// The start time is the verdict; the program name is a diagnostic. A
    /// start-time-matching child must be killed regardless of what its
    /// argv[0] says now (the tail-exec/shebang shapes), while a start-time
    /// mismatch is skipped no matter how well the name matches. The pure
    /// `basename_of` space-safety is pinned separately below — it still
    /// backs the diagnostic log and the sweep's Xvfb/WM role gate, which
    /// read argv[0] at the kernel's NUL boundary so `/opt/My App/bin/app`
    /// stays one token.
    #[test]
    fn identity_gate_decides_on_starttime_not_program_name() {
        let mine = std::process::id();
        let record = ChildRecord {
            pid: mine,
            program: "app".to_string(),
            starttime: process_starttime(mine).expect("own /proc stat readable"),
        };
        assert!(
            child_identity_matches_with(&record, |_| { Some("/opt/My App/bin/app".to_string()) }),
            "a start-time match decides the kill; argv[0] is only logged"
        );
        assert!(
            child_identity_matches_with(&record, |_| { Some("/usr/bin/other".to_string()) }),
            "a changed basename must not veto a start-time match (exec'd child)"
        );
        assert!(
            child_identity_matches_with(&record, |_| None),
            "an unreadable argv[0] must not veto a start-time match either"
        );
        let stale = ChildRecord {
            pid: mine,
            program: "app".to_string(),
            starttime: process_starttime(mine)
                .expect("own /proc stat readable")
                .wrapping_add(1),
        };
        assert!(
            !child_identity_matches_with(&stale, |_| { Some("/opt/My App/bin/app".to_string()) }),
            "a start-time mismatch is skipped even with a matching name"
        );
        assert_eq!(
            basename_of("/opt/My App/bin/app"),
            "app",
            "basename_of splits on '/' only, so spaces in the path stay one token"
        );
    }

    /// Directories without OUR pidfile are never touched, and a malformed
    /// pidfile is left in place (never guessed at).
    #[test]
    fn sweep_never_touches_dirs_without_our_pidfile() {
        let home = IsolatedHome::take("sweep-skip");
        let no_pidfile = home.vd_root().join("not-ours");
        std::fs::create_dir_all(&no_pidfile).expect("create dir");
        std::fs::write(no_pidfile.join("unrelated.txt"), b"keep").expect("write marker");
        let malformed = home.vd_root().join("malformed");
        std::fs::create_dir_all(&malformed).expect("create dir");
        std::fs::write(malformed.join(PIDFILE_NAME), b"{not json").expect("write pidfile");
        sweep_orphans();
        assert!(
            no_pidfile.exists(),
            "a dir without our pidfile must survive"
        );
        assert!(
            malformed.exists(),
            "a dir with a malformed pidfile must survive"
        );
    }
}

/// LIVE tests for the full virtual-display lifecycle. These spawn a REAL Xvfb
/// server, drive it with the backend, and verify input EXTERNALLY (a second
/// xdotool run with the same DISPLAY/XAUTHORITY, so the assertions cannot be
/// fooled by anything inside the process). They are `#[ignore]` + env-gated
/// (double opt-in, x11_live_tests conventions) and must run single-threaded:
///
/// ```text
/// cd pinvou3-app/src-tauri
/// PINVOU3_CU_XVFB_LIVE=1 cargo test --lib computer_use -- --ignored --test-threads=1
/// ```
///
/// WM presence is machine state, not a test given: the tests run on BOTH
/// shapes — a WM-less box exercises the optional-WM path, a WM-equipped box
/// additionally asserts the recorded `wm_pid` dies with the session. They
/// skip (early return, not fail) when the gate is unset or Xvfb/xdotool are
/// missing; the app-dependent assertions additionally skip without
/// `xmessage`, while the teardown/residue assertions always run.
#[cfg(test)]
mod xvfb_live_tests {
    use super::test_support::IsolatedHome;
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// The live gate: `#[ignore]` is only the conventional guard; this env
    /// variable is the explicit opt-in (the tests spawn a real display server
    /// and inject real input into it).
    fn live_enabled() -> bool {
        std::env::var("PINVOU3_CU_XVFB_LIVE").ok().as_deref() == Some("1")
    }

    /// Skip unless the gate is on AND the machine has the required binaries.
    fn live_ready(home: &IsolatedHome) -> bool {
        if !live_enabled() {
            eprintln!("skipping: PINVOU3_CU_XVFB_LIVE is not set to 1");
            return false;
        }
        // The probe reads PATH only; the isolated home affects nothing here.
        let _ = home;
        if let VirtualAvailability::Unavailable { detail } = probe() {
            eprintln!("skipping: the virtual display stack is unavailable: {detail}");
            return false;
        }
        true
    }

    /// EXTERNAL ground truth: run xdotool against the virtual display with
    /// the same DISPLAY/XAUTHORITY the backend published (not through the
    /// backend, so a backend-side bug cannot hide).
    fn external_xdotool(display: &str, auth_path: &Path, args: &[&str]) -> String {
        let output = Command::new("xdotool")
            .env("DISPLAY", display)
            .env("XAUTHORITY", auth_path)
            .args(args)
            .output()
            .expect("spawn the external xdotool");
        assert!(
            output.status.success(),
            "external xdotool {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Pointer position as the X server itself reports it (`--shell` form:
    /// lines `X=…` / `Y=…`).
    fn external_pointer(display: &str, auth_path: &Path) -> (i32, i32) {
        let output = external_xdotool(display, auth_path, &["getmouselocation", "--shell"]);
        let mut x = None;
        let mut y = None;
        for line in output.lines() {
            if let Some(value) = line.strip_prefix("X=") {
                x = value.trim().parse::<i32>().ok();
            }
            if let Some(value) = line.strip_prefix("Y=") {
                y = value.trim().parse::<i32>().ok();
            }
        }
        (
            x.expect("external getmouselocation reported X"),
            y.expect("reported Y"),
        )
    }

    /// Sorted names in `/tmp/.X11-unix` (empty when the dir is absent) —
    /// behind the session-scoped socket-residue assertion: the SIGTERM-first
    /// wind-down must let the server remove its own `X{n}` socket, so the
    /// teardown must leave none of THIS session's sockets behind (other
    /// concurrent X servers on the host are not this assertion's concern).
    fn x11_unix_sockets() -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir("/tmp/.X11-unix")
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// True once the pid no longer RUNS anything: either the process entry is
    /// gone (ESRCH) or it is a zombie (state `Z` — a SIGKILLed child we hold
    /// a Child handle for, or an open_app child its detached reaper thread
    /// has not gotten to yet, stays kill(pid, 0)-addressable until reaped).
    /// Delegates to the production check (same semantics the respawn pruning
    /// uses), so the live assertions cannot drift from the real logic.
    fn gone_or_zombie(pid: u32) -> bool {
        !process_runs(pid)
    }

    /// Poll until the recorded pid runs nothing (SIGKILL is async; see
    /// [`gone_or_zombie`]). The pid must be one WE recorded, never our own.
    fn wait_until_gone(pid: u32, what: &str) {
        for _ in 0..60 {
            // SAFETY: kill with sig=0 only probes liveness; no memory touched.
            if unsafe { libc::kill(pid as i32, 0) } != 0 || gone_or_zombie(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|stat| stat.chars().take(120).collect::<String>())
            .unwrap_or_else(|error| format!("unreadable: {error}"));
        panic!("{what} (pid {pid}) is still alive after teardown; /proc stat: {stat}");
    }

    /// Poll a condition for up to ~3 s (60 × 50 ms) — the generic shape the
    /// fixed sleeps used to approximate; a loaded machine gets the same
    /// budget without a hard-coded floor.
    fn wait_until(mut condition: impl FnMut() -> bool, what: &str) -> bool {
        for _ in 0..60 {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!("warning: timed out waiting for {what}");
        false
    }

    fn read_pidfile(session_dir: &Path) -> PidFile {
        let text =
            std::fs::read_to_string(session_dir.join(PIDFILE_NAME)).expect("read the pidfile");
        serde_json::from_str(&text).expect("parse the pidfile")
    }

    /// Teardown + residue assertions shared by the full-cycle test and its
    /// xmessage-less skip path: process death (Xvfb, recorded WM, optional
    /// app), session dir + cookie removal, and the own-socket pin. The
    /// app-independent assertions MUST run on every machine shape — a
    /// machine without `xmessage` would otherwise never exercise them.
    fn assert_teardown_leaves_no_residue(
        backend: VirtualX11Backend,
        pidfile: &PidFile,
        app_pid: Option<u32>,
    ) {
        let session_dir = backend.session_dir.clone();
        let auth_path = backend.auth_path.clone();
        let xvfb_pid = pidfile.xvfb_pid;
        let wm_pid = pidfile.wm_pid;
        let own_socket = format!("X{}", backend.display.trim_start_matches(':'));
        drop(backend);
        wait_until_gone(xvfb_pid, "the Xvfb server");
        if let Some(wm) = wm_pid {
            wait_until_gone(wm, "the window manager");
        }
        if let Some(app) = app_pid {
            wait_until_gone(app, "the opened xmessage");
        }
        assert!(
            !session_dir.exists(),
            "the session dir must be removed on drop"
        );
        assert!(!auth_path.exists(), "the cookie file must be gone");
        // Socket residue: the teardown's SIGTERM-first wind-down must let the
        // server clean its own `/tmp/.X11-unix/X{n}` — the session's socket
        // must be gone after the drop. Scoped to THIS session's socket: the
        // whole-directory snapshot before/after shape failed spuriously
        // whenever unrelated X churn hit the same host mid-run (another
        // live-suite lane, the user's own Xwayland), which is noise, not
        // residue (R8 minor).
        let sockets_after = x11_unix_sockets();
        assert!(
            !sockets_after.contains(&own_socket),
            "teardown must remove the session's own X11 unix socket {own_socket}: \
             after {sockets_after:?}"
        );
    }

    /// Full cycle: probe → spawn → readiness → open `xmessage ok` →
    /// screenshot (1280x800, non-black) → move + click verified via an
    /// EXTERNAL xdotool against the same display/auth → scroll → type →
    /// chord → hold → drag → teardown asserting process death, session-dir
    /// removal, pidfile removal AND removal of this session's own
    /// `/tmp/.X11-unix` socket (the assertion is scoped to the session's
    /// socket — see the residue check above). Runs
    /// on BOTH machine shapes: WM-less boxes exercise the optional-WM path,
    /// WM-equipped boxes additionally assert the recorded `wm_pid` dies with
    /// the session (a path no other test observes).
    #[test]
    #[ignore]
    fn xvfb_live_full_cycle() {
        let home = IsolatedHome::take("live-full");
        if !live_ready(&home) {
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");

        // Capabilities record the virtual target.
        let capabilities = backend.capabilities();
        assert!(capabilities.screenshot && capabilities.input && !capabilities.ui_tree);
        assert_eq!(capabilities.target, DisplayTarget::Virtual);
        assert!(
            capabilities.target_note.contains("Xvfb"),
            "{}",
            capabilities.target_note
        );
        assert!(
            capabilities
                .target_note
                .contains("stay inside the virtual screen")
        );

        // Session dir artifacts: pidfile (immediately after spawn), 0600
        // Xauthority, no WM on this machine.
        let session_dir = backend.session_dir.clone();
        assert!(session_dir.is_dir());
        let auth_path = backend.auth_path.clone();
        let auth_mode = std::fs::metadata(&auth_path)
            .expect("auth file exists")
            .permissions()
            .mode();
        assert_eq!(auth_mode & 0o777, 0o600, "the Xauthority file must be 0600");
        let pidfile = read_pidfile(&session_dir);
        assert!(
            pidfile.display.starts_with(':'),
            "pidfile display = {:?}",
            pidfile.display
        );
        assert!(pidfile.xvfb_pid > 0);
        // Portability: WM presence is machine state, not a test given — the
        // WM-dependent EXPECTATION (`wm_pid` must be None) is gated on the
        // flag below, but the app lifecycle, capture, input and teardown
        // assertions run on BOTH machine shapes: the WM teardown path (a
        // recorded `wm_pid` dies on drop) is otherwise asserted nowhere on
        // any machine state, and the external-pointer pins are server state
        // a WM does not touch.
        let has_wm = pidfile.wm_pid.is_some();
        if has_wm {
            eprintln!("a WM candidate IS installed here: running the WM-equipped cycle");
        } else {
            assert_eq!(pidfile.wm_pid, None, "no WM is installed on this machine");
        }
        assert!(pidfile.children.is_empty(), "no app children yet");

        // open an app into the virtual display (xmessage is WM-less-safe).
        // Portability: xmessage may be missing (no `x11-apps` package) — the
        // app-dependent assertions skip, but the teardown + residue
        // assertions below are app-independent and MUST still run.
        if !find_on_path("xmessage") {
            eprintln!(
                "skipping: xmessage is not installed on this machine; running the \
                 app-independent teardown + residue assertions only"
            );
            let pidfile = read_pidfile(&session_dir);
            assert_eq!(
                pidfile.children,
                Vec::<u32>::new(),
                "no app children without an open"
            );
            assert_teardown_leaves_no_residue(backend, &pidfile, None);
            return;
        }
        let app_pid = backend
            .open_app("xmessage", &["ok".to_string()])
            .expect("open xmessage");
        assert!(app_pid > 0);
        // Poll for the app window instead of a fixed sleep (a loaded machine
        // maps the window later than 1.2s).
        wait_until(
            || {
                read_pidfile(&session_dir)
                    .children
                    .first()
                    .is_some_and(|&pid| pid == app_pid)
            },
            "open_app to record its pid",
        );
        let pidfile = read_pidfile(&session_dir);
        assert_eq!(
            pidfile.children,
            vec![app_pid],
            "open_app must record its pid"
        );

        // Capture: full screen, correct contract values, xmessage visible.
        let shot = backend.capture().expect("capture");
        assert_eq!(shot.width, 1280);
        assert_eq!(shot.height, 800);
        assert_eq!(shot.rgba.len(), (1280 * 800 * 4) as usize);
        assert_eq!(shot.origin_x, 0);
        assert_eq!(shot.origin_y, 0);
        assert_eq!(shot.input_scale_x, 1.0);
        assert_eq!(shot.input_scale_y, 1.0);
        assert!(shot.input_aligned);
        // The xmessage window is white: some RED byte must be bright (RGBA
        // layout, so step_by(4) walks the R bytes). Poll with FRESH captures
        // (the window maps on the server's own schedule).
        assert!(
            wait_until(
                || {
                    backend
                        .capture()
                        .map(|frame| frame.rgba.iter().step_by(4).any(|&red| red > 16))
                        .unwrap_or(false)
                },
                "the capture to show the xmessage window",
            ),
            "the capture must not be an all-black frame with xmessage open"
        );

        // Input, verified against the X server itself (external xdotool).
        backend.move_to(100, 200).expect("move_to");
        assert_eq!(external_pointer(&pidfile.display, &auth_path), (100, 200));
        backend.move_to(640, 400).expect("move_to center");
        backend.click(MouseButton::Left, 1).expect("click");
        // click must not move the pointer.
        assert_eq!(external_pointer(&pidfile.display, &auth_path), (640, 400));
        // The backend's own cursor report agrees with the server's.
        assert_eq!(
            backend.cursor_position().expect("cursor_position"),
            (640, 400)
        );

        backend.scroll(ScrollDirection::Down, 2).expect("scroll");
        backend.type_text("hello pinvou").expect("type_text");
        backend
            .key_chord(&[Key::Control, Key::Char('a')])
            .expect("key_chord");
        backend
            .hold_key(&[Key::Shift, Key::Char('x')], 50)
            .expect("hold_key");
        backend.drag((100, 100), (300, 300)).expect("drag");

        // Teardown: drop → children/WM/Xvfb killed, session dir + pidfile
        // removed, no process residue. The WM (when this machine has one)
        // must die with the session too — recorded `wm_pid`, SIGTERM-first
        // wind-down.
        assert_teardown_leaves_no_residue(backend, &pidfile, Some(app_pid));
    }

    /// Respawn-after-server-kill: kill the Xvfb under the backend; the NEXT
    /// backend call performs the ONE lazy respawn and the capture recovers on
    /// a fresh server (new pid, refreshed pidfile).
    #[test]
    #[ignore]
    fn xvfb_live_respawn_after_server_kill() {
        let home = IsolatedHome::take("live-respawn");
        if !live_ready(&home) {
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let first = backend.capture().expect("initial capture");
        assert_eq!((first.width, first.height), (1280, 800));

        let session_dir = backend.session_dir.clone();
        let pidfile = read_pidfile(&session_dir);
        let old_pid = pidfile.xvfb_pid;

        // Kill the server out from under the backend (direct kill(2) — the
        // sanctioned syscall path, never an external kill binary).
        // SAFETY: direct kill(2) on a pid WE spawned; no memory touched.
        assert_eq!(unsafe { libc::kill(old_pid as i32, libc::SIGKILL) }, 0);
        wait_until_gone(old_pid, "the killed Xvfb (pre-respawn)");

        // The next call attempts one lazy respawn and must recover.
        let second = backend
            .capture()
            .expect("capture must recover via the one lazy respawn after a server kill");
        assert_eq!((second.width, second.height), (1280, 800));
        let pidfile = read_pidfile(&session_dir);
        assert_ne!(
            pidfile.xvfb_pid, old_pid,
            "a respawned server must have a fresh pid"
        );
        assert!(
            pidfile.display.starts_with(':'),
            "the respawned pidfile must carry a display: {:?}",
            pidfile.display
        );

        // Teardown of the respawned stack is equally complete.
        let new_pid = pidfile.xvfb_pid;
        drop(backend);
        wait_until_gone(new_pid, "the respawned Xvfb");
        assert!(!session_dir.exists());
    }

    /// release_os_grant pin (MAJOR-D, live): Stop/revoke/master-off on the
    /// virtual target kills the RECORDED children (the apps the agent opened)
    /// while Xvfb — and the WM when present — stay alive, empties the pidfile
    /// children list, and the backend keeps working (the trait contract: the
    /// next action, including a re-granted session, must still succeed).
    #[test]
    #[ignore]
    fn xvfb_live_release_os_grant_kills_apps_and_keeps_the_display() {
        let home = IsolatedHome::take("live-release");
        if !live_ready(&home) {
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let session_dir = backend.session_dir.clone();
        // Portability: xmessage may be missing (no `x11-apps` package) —
        // skip the app-dependent assertions rather than failing (the module
        // contract: skip, early return, not fail).
        if !find_on_path("xmessage") {
            eprintln!("skipping: xmessage is not installed on this machine");
            drop(backend);
            return;
        }
        let app_pid = backend
            .open_app("xmessage", &["released".to_string()])
            .expect("open xmessage");
        // Poll for the recording like the full-cycle test (a loaded machine
        // maps the window later than any fixed sleep).
        wait_until(
            || {
                read_pidfile(&session_dir)
                    .children
                    .first()
                    .is_some_and(|&pid| pid == app_pid)
            },
            "open_app to record its pid",
        );
        let pidfile = read_pidfile(&session_dir);
        assert_eq!(
            pidfile.children,
            vec![app_pid],
            "open_app must record its pid"
        );
        let xvfb_pid = pidfile.xvfb_pid;
        let wm_pid = pidfile.wm_pid;

        backend.release_os_grant().expect("release_os_grant");

        wait_until_gone(app_pid, "the opened app after release_os_grant");
        let pidfile = read_pidfile(&session_dir);
        assert!(
            pidfile.children.is_empty(),
            "the released apps must leave the pidfile children list: {:?}",
            pidfile.children
        );
        assert!(
            process_runs(xvfb_pid),
            "Xvfb must stay alive across release_os_grant"
        );
        // The WM belongs to the display, not the released grant: on a machine
        // with a WM it must survive the release exactly like the server.
        if let Some(wm_pid) = wm_pid {
            assert!(
                process_runs(wm_pid),
                "the WM must stay alive across release_os_grant"
            );
        }
        // The display still answers: subsequent actions work (trait contract —
        // the backend must remain usable after the release, e.g. for a
        // re-granted session).
        backend
            .move_to(40, 60)
            .expect("action after release_os_grant");
        assert_eq!(backend.cursor_position().expect("cursor"), (40, 60));

        // Final teardown still removes everything (Xvfb was never released).
        drop(backend);
        wait_until_gone(xvfb_pid, "the Xvfb after the final drop");
        assert!(!session_dir.exists(), "the session dir must be removed");
    }

    /// Open-env pin (MAJOR-E, live): an opened child's ACTUAL environment
    /// (read from /proc/<pid>/environ after exec) carries the redirected
    /// session-bus address pointing inside the session dir — the exact
    /// key/value — so session-bus traffic (notify-send & co) cannot reach the
    /// user's real bus. XDG_RUNTIME_DIR stays present (deliberately kept).
    #[test]
    #[ignore]
    fn xvfb_live_open_env_carries_the_redirected_session_bus() {
        let home = IsolatedHome::take("live-dbus");
        if !live_ready(&home) {
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let session_dir = backend.session_dir.clone();
        // Portability: xmessage may be missing (no `x11-apps` package) —
        // skip the app-dependent assertions rather than failing (the module
        // contract: skip, early return, not fail).
        if !find_on_path("xmessage") {
            eprintln!("skipping: xmessage is not installed on this machine");
            drop(backend);
            return;
        }
        let app_pid = backend
            .open_app("xmessage", &["bus".to_string()])
            .expect("open xmessage");
        let expected = format!(
            "DBUS_SESSION_BUS_ADDRESS=unix:path={}",
            session_dir.join("bus").display()
        );
        // Retry briefly: /proc/<pid>/environ only shows the post-exec env, and
        // the exec can lag the spawn by a scheduler tick. Read as BYTES (the
        // entries are NUL-separated, not line-oriented).
        let mut seen = None;
        for _ in 0..30 {
            if let Ok(raw) = std::fs::read(format!("/proc/{app_pid}/environ")) {
                if raw
                    .split(|byte: &u8| *byte == 0)
                    .any(|entry| entry == expected.as_bytes())
                {
                    seen = Some(raw);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let environ = seen.expect("the child must inherit the redirected session bus");
        assert!(
            environ
                .split(|byte: &u8| *byte == 0)
                .any(|entry| entry.starts_with(b"XDG_RUNTIME_DIR=")),
            "XDG_RUNTIME_DIR must stay (apps need it): {:?}",
            String::from_utf8_lossy(&environ)
        );
        backend.release_os_grant().expect("cleanup release");
        wait_until_gone(app_pid, "the opened app (cleanup)");
    }

    /// Whether this test process runs without an AppArmor profile label.
    /// Winding a snap app down is a plain group kill, and a snap profile only
    /// accepts signals from `unconfined` peers: an agent sandbox that runs
    /// its shell under a named profile (label `zcode (unconfined)`, the
    /// kernel still denies the signal with `peer="zcode"`) can launch the
    /// snap but never stop it, so the snap test skips there instead of
    /// leaving a browser behind. A machine without AppArmor reads
    /// "unconfined" too.
    fn process_is_unconfined() -> bool {
        std::fs::read_to_string("/proc/self/attr/current")
            .map(|label| label.trim() == "unconfined")
            .unwrap_or(true)
    }

    /// Inodes of the unix sockets at `path` per `/proc/net/unix`
    /// (`Num RefCount Protocol Flags Type St Inode Path`). `None` when the
    /// table cannot be read.
    fn unix_socket_inodes_at(path: &str) -> Option<std::collections::HashSet<u64>> {
        let table = std::fs::read_to_string("/proc/net/unix").ok()?;
        Some(
            table
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    (fields.len() >= 8 && fields[7] == path)
                        .then(|| fields[6].parse().ok())
                        .flatten()
                })
                .collect(),
        )
    }

    /// The pids of the tree rooted at `root` (itself included) that hold one
    /// of `inodes` — read from each `/proc/<pid>/fd/*` `socket:[inode]` link.
    /// A process or fd entry that cannot be read is skipped: it belongs to
    /// the tree only transiently, if at all.
    fn tree_socket_holders(root: u32, inodes: &std::collections::HashSet<u64>) -> Vec<u32> {
        let mut parents: Vec<(u32, u32)> = Vec::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // ppid is the first field after the ")"-closed comm.
            let rest = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
            if let Some(ppid) = rest.split_whitespace().nth(1).and_then(|f| f.parse().ok()) {
                parents.push((pid, ppid));
            }
        }
        let mut tree = vec![root];
        let mut index = 0;
        while index < tree.len() {
            let current = tree[index];
            index += 1;
            tree.extend(
                parents
                    .iter()
                    .filter(|(_, ppid)| *ppid == current)
                    .map(|(pid, _)| *pid),
            );
        }
        let mut holders = Vec::new();
        for pid in tree {
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
                continue;
            };
            for fd in fds.into_iter().flatten() {
                let link = std::fs::read_link(fd.path()).ok();
                let inode = link.as_ref().and_then(|link| {
                    link.to_str()?
                        .strip_prefix("socket:[")?
                        .strip_suffix(']')?
                        .parse()
                        .ok()
                });
                if inode.is_some_and(|inode| inodes.contains(&inode)) {
                    holders.push(pid);
                    break;
                }
            }
        }
        holders.sort_unstable();
        holders.dedup();
        holders
    }

    /// An app that dies right away must SAY so on the receipt. The old
    /// receipt ("spawned … (pid N)") plus a black screenshot sent one model
    /// into 22 identical relaunches of a snap browser; the note carries the
    /// exit status and the app's own last words instead.
    #[test]
    #[ignore]
    fn xvfb_live_open_reports_an_early_exit_on_the_receipt() {
        let home = IsolatedHome::take("live-early-exit");
        if !live_ready(&home) {
            return;
        }
        if !find_on_path("sh") {
            eprintln!("skipping: sh is not on PATH");
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let started = Instant::now();
        let pid = backend
            .open_app(
                "sh",
                &[
                    "-c".to_string(),
                    "echo 'launcher refused: no tracking scope' >&2; exit 46".to_string(),
                ],
            )
            .expect("the spawn itself succeeds");
        assert!(
            started.elapsed() < OPEN_EARLY_EXIT_WINDOW + Duration::from_secs(5),
            "the watch must stop at the exit, not run out the window"
        );
        let warnings = backend.take_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let note = &warnings[0];
        assert!(
            note.contains("exited") && note.contains("exit status: 46"),
            "status and timing must reach the model: {note}"
        );
        assert!(
            note.contains("launcher refused: no tracking scope"),
            "the app's own last output must reach the model: {note}"
        );
        assert!(
            backend.take_warnings().is_empty(),
            "the note is drained exactly once"
        );
        assert!(
            !backend.children.iter().any(|child| child.pid == pid),
            "an app that exited inside the window is never recorded"
        );
        backend.release_os_grant().expect("cleanup release");
    }

    /// The watch must not slander a healthy launch: an app still running
    /// when the window closes is recorded as before and carries no note.
    #[test]
    #[ignore]
    fn xvfb_live_open_of_a_living_app_carries_no_early_exit_note() {
        let home = IsolatedHome::take("live-no-early-exit");
        if !live_ready(&home) {
            return;
        }
        if !find_on_path("xmessage") {
            eprintln!("skipping: xmessage is not installed on this machine");
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let app_pid = backend
            .open_app("xmessage", &["still running".to_string()])
            .expect("open xmessage");
        assert!(
            backend.take_warnings().is_empty(),
            "a living app must not be reported as exited"
        );
        assert!(
            backend.children.iter().any(|child| child.pid == app_pid),
            "a living app is recorded like before"
        );
        backend.release_os_grant().expect("cleanup release");
        wait_until_gone(app_pid, "the opened app (cleanup)");
    }

    /// With a login session the cookie leaves the session dir for
    /// `$XDG_RUNTIME_DIR` (the one place a snap-confined client can read it
    /// from) and must not outlive the backend.
    #[test]
    #[ignore]
    fn xvfb_live_relocated_cookie_lives_under_the_runtime_dir_and_is_removed_on_drop() {
        let home = IsolatedHome::take("live-relocated-cookie");
        if !live_ready(&home) {
            return;
        }
        let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
            eprintln!("skipping: XDG_RUNTIME_DIR is not set (no login session)");
            return;
        };
        if !runtime_dir.is_dir() {
            eprintln!("skipping: XDG_RUNTIME_DIR is not a directory");
            return;
        }
        let backend = VirtualX11Backend::new().expect("virtual backend creation");
        let auth_path = backend.auth_path.clone();
        assert_eq!(
            auth_path.parent(),
            Some(runtime_dir.as_path()),
            "the cookie must sit directly under the runtime dir"
        );
        assert!(backend.authority_relocated);
        let mode = std::fs::metadata(&auth_path)
            .expect("cookie written")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the relocated cookie stays owner-only");
        drop(backend);
        assert!(
            !auth_path.exists(),
            "Drop must not strand the relocated cookie"
        );
    }

    /// The case behind the snap scope: Ubuntu's snap `chromium` under the
    /// isolated environment. Launched plainly it died at `snap run` (exit
    /// 46, no tracking scope over the dead bus); launched through the
    /// engine-made scope it runs — inside `snap.<instance>.<app>-*.scope`,
    /// still pointed at the DEAD bus and the relocated cookie.
    #[test]
    #[ignore]
    fn xvfb_live_snap_app_runs_inside_its_tracking_scope() {
        let home = IsolatedHome::take("live-snap-scope");
        if !live_ready(&home) {
            return;
        }
        if !process_is_unconfined() {
            eprintln!(
                "skipping: this process carries an AppArmor label ({:?}); it could launch \
                 the snap but not stop it",
                std::fs::read_to_string("/proc/self/attr/current").unwrap_or_default()
            );
            return;
        }
        let Some(resolved) = find_on_path_full("chromium") else {
            eprintln!("skipping: chromium is not installed on this machine");
            return;
        };
        let Some(tag) = snap_launch_tag(&resolved) else {
            eprintln!("skipping: chromium is not a snap on this machine");
            return;
        };
        let (Some(systemd_run), Some(env)) =
            (find_on_path_full("systemd-run"), find_on_path_full("env"))
        else {
            eprintln!("skipping: systemd-run/env are not on PATH");
            return;
        };
        // A user manager that answers is machine state (absent in CI
        // containers): probe it the way the launch will use it.
        let probe = Command::new(&systemd_run)
            .args([
                "--user",
                "--scope",
                "--quiet",
                &format!("--unit=pinvou3-cu-probe-{}", std::process::id()),
                "--",
            ])
            .arg(&env)
            .arg("true")
            .output();
        if !matches!(&probe, Ok(output) if output.status.success()) {
            eprintln!("skipping: systemd-run --user cannot create a scope here");
            return;
        }
        let mut backend = VirtualX11Backend::new().expect("virtual backend creation");
        let pid = backend
            .open_app(
                "chromium",
                &[
                    "--no-sandbox".to_string(),
                    "--disable-gpu".to_string(),
                    format!(
                        "--user-data-dir=/tmp/pinvou3-cu-live-chromium-{}",
                        std::process::id()
                    ),
                    "--window-size=800,600".to_string(),
                    "about:blank".to_string(),
                ],
            )
            .expect("open chromium");
        let warnings = backend.take_warnings();
        assert!(
            warnings.is_empty(),
            "the snap must survive its launcher inside the scope: {warnings:?}"
        );
        // `/proc/<pid>/cgroup` names the scope `snap run` found itself in.
        let prefix = format!("/snap.{}.{}-", tag.0, tag.1);
        let mut cgroup = String::new();
        for _ in 0..50 {
            if let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
                cgroup = text;
            }
            if cgroup.contains(&prefix) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            cgroup.contains(&prefix) && cgroup.contains(".scope"),
            "the app must run inside the engine-created scope, got: {cgroup}"
        );
        // Isolation is intact. `/proc/<pid>/environ` cannot answer that
        // for a browser (Chrome overwrites the area at startup), so look at
        // what the app actually CONNECTED to: no process of its tree may
        // hold a socket on the user's real session bus.
        match std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .and_then(|address| address.strip_prefix("unix:path=").map(str::to_string))
        {
            Some(real_bus) => match unix_socket_inodes_at(&real_bus) {
                Some(inodes) if !inodes.is_empty() => {
                    let mut holders = Vec::new();
                    for _ in 0..30 {
                        holders = tree_socket_holders(pid, &inodes);
                        if !holders.is_empty() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    assert!(
                        holders.is_empty(),
                        "processes of the opened snap hold a socket to the real session bus \
                         ({real_bus}): {holders:?}"
                    );
                }
                _ => eprintln!(
                    "note: the real session bus ({real_bus}) is not observable here; \
                     socket check skipped"
                ),
            },
            None => eprintln!(
                "note: DBUS_SESSION_BUS_ADDRESS is not a unix:path= address here; \
                 socket check skipped"
            ),
        }
        backend.release_os_grant().expect("cleanup release");
        wait_until_gone(pid, "the opened app (cleanup)");
    }
}

/// `open_app` launch mechanics that need no display: the snap tracking
/// scope, the relocated cookie file, and the early-exit note.
#[cfg(test)]
mod open_launch_tests {
    use super::test_support::IsolatedHome;
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt as _;

    /// Points `XDG_RUNTIME_DIR` at a temp dir for the test's duration (the
    /// backend and the sweep read it per call). `IsolatedHome` holds
    /// ENV_LOCK for the whole lifetime, so the write is serialized.
    struct RuntimeDir {
        previous: Option<std::ffi::OsString>,
        dir: PathBuf,
        home: PathBuf,
        _isolation: IsolatedHome,
    }

    impl RuntimeDir {
        fn take(tag: &str) -> Self {
            let isolation = IsolatedHome::take(tag);
            let dir = isolation.home.join("runtime");
            std::fs::create_dir_all(&dir).expect("create the fake runtime dir");
            let previous = std::env::var_os("XDG_RUNTIME_DIR");
            // SAFETY: ENV_LOCK is held by the IsolatedHome inside this value.
            unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
            Self {
                previous,
                dir,
                home: isolation.home.clone(),
                _isolation: isolation,
            }
        }
    }

    impl Drop for RuntimeDir {
        fn drop(&mut self) {
            // SAFETY: ENV_LOCK is still held (fields drop after this).
            unsafe {
                match self.previous.take() {
                    Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
                    None => std::env::remove_var("XDG_RUNTIME_DIR"),
                }
            }
        }
    }

    /// A backend value for Drop-driven tests: nothing live, the given dir
    /// as the session dir, and the cookie state under test.
    fn idle_backend(session_dir: &Path, auth_path: &Path, relocated: bool) -> VirtualX11Backend {
        VirtualX11Backend {
            session_dir: session_dir.to_path_buf(),
            cookie: [0u8; 16],
            hostname: "host".to_string(),
            auth_path: auth_path.to_path_buf(),
            authority_relocated: relocated,
            display: ":99".to_string(),
            xvfb: None,
            wm: None,
            wm_program: None,
            wm_lost: std::sync::atomic::AtomicBool::new(false),
            children: Vec::new(),
            stderr_drains: Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default())),
            xdotool_path: PathBuf::from("/usr/bin/xdotool"),
            warnings: Vec::new(),
            cancel: None,
        }
    }

    /// `(explicitly set keys, explicitly removed keys)` of a Command's env.
    fn env_of(command: &Command) -> (BTreeMap<String, String>, Vec<String>) {
        let mut set = BTreeMap::new();
        let mut removed = Vec::new();
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => {
                    set.insert(
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    );
                }
                None => removed.push(key.to_string_lossy().into_owned()),
            }
        }
        (set, removed)
    }

    /// The scope wrapper must reach the engine's REAL bus (that is the
    /// point of the scope) while everything else the app environment pins
    /// rides along for it to hand down.
    fn assert_wrapper_env(command: &Command) {
        let (set, removed) = env_of(command);
        assert_eq!(
            set.get("DBUS_SESSION_BUS_ADDRESS"),
            None,
            "the bus must NOT be set on the wrapper: only the app gets the dead address"
        );
        assert!(
            !removed.iter().any(|key| key == "DBUS_SESSION_BUS_ADDRESS"),
            "nor removed: systemd-run needs the inherited real one"
        );
        let expected: &[(&str, &str)] = &[
            ("DISPLAY", ":42"),
            ("XAUTHORITY", "/tmp/vd-auth"),
            ("GDK_BACKEND", "x11"),
            ("QT_QPA_PLATFORM", "xcb"),
            ("SDL_VIDEODRIVER", "x11"),
            ("OZONE_PLATFORM", "x11"),
            ("ELECTRON_OZONE_PLATFORM_HINT", "x11"),
            ("LIBGL_ALWAYS_SOFTWARE", "1"),
        ];
        for (key, value) in expected {
            assert_eq!(set.get(*key).map(String::as_str), Some(*value), "{key}");
        }
        assert_eq!(set.len(), expected.len(), "nothing beyond the pinned keys");
        let mut removed_sorted = removed.clone();
        removed_sorted.sort();
        assert_eq!(
            removed_sorted,
            [
                "MOZ_ENABLE_WAYLAND",
                "WAYLAND_DISPLAY",
                "WAYLAND_SOCKET",
                "XDG_SESSION_TYPE"
            ]
        );
    }

    #[test]
    fn snap_launch_tag_follows_the_naming_snap_run_derives() {
        let tag = |resolved: &str| snap_launch_tag(Path::new(resolved));
        assert_eq!(
            tag("/snap/bin/chromium"),
            Some(("chromium".to_string(), "chromium".to_string()))
        );
        assert_eq!(
            tag("/snap/bin/chromium.chromedriver"),
            Some(("chromium".to_string(), "chromedriver".to_string()))
        );
        // SplitSnapApp splits at the FIRST dot: everything after it is the app.
        assert_eq!(
            tag("/snap/bin/a.b.c"),
            Some(("a".to_string(), "b.c".to_string()))
        );
        assert_eq!(
            tag("/snap/bin/firefox"),
            Some(("firefox".to_string(), "firefox".to_string()))
        );
        // The second launcher-dir layout (Fedora/Arch snapd package).
        assert_eq!(
            tag("/var/lib/snapd/snap/bin/chromium"),
            Some(("chromium".to_string(), "chromium".to_string()))
        );
        assert_eq!(
            tag("/snap/bin/firefox"),
            Some(("firefox".to_string(), "firefox".to_string()))
        );
        // Not launched through `snap run`: inside the snap's own tree, a
        // non-snap binary, or a malformed entry name.
        assert_eq!(tag("/snap/chromium/current/bin/chromium"), None);
        assert_eq!(tag("/usr/bin/chromium"), None);
        assert_eq!(tag("/snap/bin"), None);
        assert_eq!(tag("/snap/bin/.chromium"), None);
        assert_eq!(tag("/snap/bin/chromium."), None);
    }

    #[test]
    fn snap_scope_argv_pins_the_wrapper_shape() {
        let argv = snap_scope_argv(
            "snap.chromium.chromium-0123abcd",
            Path::new("/usr/bin/env"),
            "unix:path=/tmp/vd-session/bus",
            Path::new("/snap/bin/chromium"),
            &["--no-sandbox".to_string(), "about:blank".to_string()],
        );
        assert_eq!(
            argv,
            [
                "--user",
                "--scope",
                "--quiet",
                "--unit=snap.chromium.chromium-0123abcd",
                "--",
                "/usr/bin/env",
                "DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/vd-session/bus",
                "/snap/bin/chromium",
                "--no-sandbox",
                "about:blank",
            ]
        );
    }

    #[test]
    fn snap_scope_command_keeps_the_session_bus_off_the_wrapper_environment() {
        let command = snap_scope_command(
            Path::new("/snap/bin/chromium"),
            &[],
            ":42",
            Path::new("/tmp/vd-auth"),
            Path::new("/tmp/vd-session"),
            &("chromium".to_string(), "chromium".to_string()),
            Some(PathBuf::from("/usr/bin/systemd-run")),
            Some(PathBuf::from("/usr/bin/env")),
        )
        .expect("both wrapper binaries present");
        assert_eq!(command.get_program(), "/usr/bin/systemd-run");
        assert_wrapper_env(&command);
        // Either wrapper binary missing: no scope, the caller spawns direct.
        for (systemd_run, env) in [
            (None, Some(PathBuf::from("/usr/bin/env"))),
            (Some(PathBuf::from("/usr/bin/systemd-run")), None),
        ] {
            assert!(
                snap_scope_command(
                    Path::new("/snap/bin/chromium"),
                    &[],
                    ":42",
                    Path::new("/tmp/vd-auth"),
                    Path::new("/tmp/vd-session"),
                    &("chromium".to_string(), "chromium".to_string()),
                    systemd_run,
                    env,
                )
                .is_none()
            );
        }
    }

    #[test]
    fn open_command_routes_a_snap_launcher_through_the_scope_and_the_rest_directly() {
        let resolve = |name: &str| Some(PathBuf::from(format!("/snap/bin/{name}")));
        let tool = |name: &str| Some(PathBuf::from(format!("/usr/bin/{name}")));
        let scoped = open_command_with(
            "chromium",
            &["--no-sandbox".to_string()],
            ":42",
            Path::new("/tmp/vd-auth"),
            Path::new("/tmp/vd-session"),
            resolve,
            tool,
        );
        assert_eq!(scoped.get_program(), "/usr/bin/systemd-run");
        assert_wrapper_env(&scoped);

        // A direct spawn is unchanged: the program as given, and the dead
        // bus ON its environment (the exact key set open_env_pins_exact_keys
        // pins).
        let direct = open_command_with(
            "xeyes",
            &[],
            ":42",
            Path::new("/tmp/vd-auth"),
            Path::new("/tmp/vd-session"),
            |name| Some(PathBuf::from(format!("/usr/bin/{name}"))),
            tool,
        );
        assert_eq!(direct.get_program(), "xeyes");
        let (set, _) = env_of(&direct);
        assert_eq!(
            set.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
            Some("unix:path=/tmp/vd-session/bus")
        );
    }

    #[test]
    fn open_command_falls_back_to_a_direct_spawn_without_the_wrapper_tools() {
        let resolve = |name: &str| Some(PathBuf::from(format!("/snap/bin/{name}")));
        let direct = open_command_with(
            "chromium",
            &[],
            ":42",
            Path::new("/tmp/vd-auth"),
            Path::new("/tmp/vd-session"),
            resolve,
            // No systemd-run on this machine.
            |name: &str| (name != "systemd-run").then(|| PathBuf::from(format!("/usr/bin/{name}"))),
        );
        assert_eq!(direct.get_program(), "chromium");
        let (set, _) = env_of(&direct);
        assert_eq!(
            set.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
            Some("unix:path=/tmp/vd-session/bus")
        );
    }

    #[test]
    fn authority_file_path_moves_the_cookie_under_a_usable_runtime_dir() {
        let runtime = RuntimeDir::take("authority-relocate");
        let session = runtime.home.join("vd-7");
        assert_eq!(
            authority_file_path(&session),
            runtime.dir.join("xauth_pinvou3-vd-7")
        );
    }

    #[test]
    fn authority_file_path_stays_in_the_session_dir_without_a_usable_runtime_dir() {
        let runtime = RuntimeDir::take("authority-fallback");
        let session = runtime.home.join("vd-8");
        // A runtime dir that does not exist is never created on demand.
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", runtime.home.join("absent")) };
        assert_eq!(
            authority_file_path(&session),
            session.join(AUTHORITY_FILE_NAME)
        );
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::remove_var("XDG_RUNTIME_DIR") };
        assert_eq!(
            authority_file_path(&session),
            session.join(AUTHORITY_FILE_NAME)
        );
        // A relative runtime dir is not the login session's (XDG requires an
        // absolute path); trusting it would make every consumer resolve
        // against the engine's CWD.
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", "relative-runtime") };
        assert_eq!(
            authority_file_path(&session),
            session.join(AUTHORITY_FILE_NAME)
        );
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::remove_var("XDG_RUNTIME_DIR") };
        // A runtime dir this process cannot write to is no better than none.
        // Root writes anywhere, so the leg needs an unprivileged run.
        let locked = runtime.home.join("locked-runtime");
        std::fs::create_dir_all(&locked).expect("locked runtime dir");
        let mut permissions = std::fs::metadata(&locked).expect("metadata").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o555);
        std::fs::set_permissions(&locked, permissions).expect("lock the dir");
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &locked) };
        let unwritable_falls_back =
            authority_file_path(&session) == session.join(AUTHORITY_FILE_NAME);
        // SAFETY: ENV_LOCK is held by `runtime` for this whole test.
        unsafe { std::env::remove_var("XDG_RUNTIME_DIR") };
        let _ = std::fs::set_permissions(&locked, {
            let mut permissions = std::fs::metadata(&locked).expect("metadata").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o700);
            permissions
        });
        // SAFETY: geteuid(2) reads a process attribute and touches no memory.
        let privileged = unsafe { libc::geteuid() } == 0;
        if privileged {
            eprintln!("note: running as root, the unwritable-runtime-dir leg cannot be exercised");
        } else {
            assert!(
                unwritable_falls_back,
                "an unwritable runtime dir must fall back to the session dir"
            );
        }
    }

    #[test]
    fn relocated_authority_shape_gate_accepts_only_our_own_files() {
        let runtime = RuntimeDir::take("authority-shape");
        let under = |name: &str| runtime.dir.join(name);
        assert!(is_relocated_authority_path(&under("xauth_pinvou3-vd-1")));
        // Someone else's file, a bare prefix, a nested path, or a cookie
        // outside the runtime dir: none is ours to delete.
        assert!(!is_relocated_authority_path(&under("xauth_pinvou3-")));
        assert!(!is_relocated_authority_path(&under("xauth_")));
        assert!(!is_relocated_authority_path(&under("gdm/Xauthority")));
        assert!(!is_relocated_authority_path(&under("Xauthority")));
        assert!(!is_relocated_authority_path(
            &runtime.home.join("xauth_pinvou3-vd-1")
        ));
    }

    /// Round-2 review (zhuowp P2): the relocation probe writes the real
    /// placeholder entry on success (the normal flow) and FALLS BACK to the
    /// private in-session path when the actual write fails (the probe's
    /// dir_is_writable pre-check cannot catch a full filesystem). The
    /// fallback leaves nothing behind and keeps ordinary apps working.
    #[test]
    fn resolve_authority_path_falls_back_when_the_relocation_write_fails() {
        let runtime = RuntimeDir::take("resolve-fallback");
        let session = runtime.home.join("vd-1");
        std::fs::create_dir_all(&session).expect("session dir");
        let hostname = local_hostname();
        let cookie = [0u8; 16];

        // Healthy runtime dir: the relocated path is used and the probe
        // entry is really written (the spawn rewrites it with the number).
        let (path, relocated) = resolve_authority_path(&session, &hostname, &cookie);
        assert!(relocated, "a writable runtime dir relocates the cookie");
        assert_eq!(
            path,
            runtime
                .dir
                .join(format!("{RELOCATED_AUTHORITY_PREFIX}vd-1"))
        );
        assert!(path.exists(), "the probe placeholder is on disk");

        // A full filesystem on the runtime dir: make the relocated write
        // fail while the session fs stays writable. Fill via the probe
        // file itself: cap the runtime dir with a read-only FILES mode is
        // not enough (dir_is_writable would reject), so instead plant a
        // DIRECTORY at the relocated path of a SECOND session —
        // atomic_write_private fails with EISDIR even though the dir
        // passed access(W_OK).
        let session2 = runtime.home.join("vd-2");
        std::fs::create_dir_all(&session2).expect("session dir 2");
        let blocked = runtime
            .dir
            .join(format!("{RELOCATED_AUTHORITY_PREFIX}vd-2"));
        std::fs::create_dir_all(&blocked).expect("plant the blocker");
        let (path2, relocated2) = resolve_authority_path(&session2, &hostname, &cookie);
        assert!(
            !relocated2,
            "the failed relocation write must fall back to the session path"
        );
        assert_eq!(path2, session2.join(AUTHORITY_FILE_NAME));
        assert!(
            !path2.exists() || path2 == session2.join(AUTHORITY_FILE_NAME),
            "nothing is written outside the fallback contract"
        );
    }

    /// Round-2 review (zhuowp P3): the first sweep that cannot unlink a
    /// relocated cookie must KEEP the session dir/pidfile (the retry owner)
    /// — a failed cookie removal followed by record loss strands the cookie
    /// forever. A later sweep (permissions restored) retries the cookie and
    /// consumes the record.
    #[test]
    fn sweep_failure_keeps_the_record_and_a_later_sweep_retries_the_cookie() {
        use std::os::unix::fs::PermissionsExt as _;
        let runtime = RuntimeDir::take("sweep-cookie-retry");
        let vd_root = runtime.home.join("computer-use").join("vd");
        std::fs::create_dir_all(&vd_root).expect("vd root");
        let session = vd_root.join("vd-1");
        std::fs::create_dir_all(&session).expect("session dir");
        let cookie = runtime.dir.join("xauth_pinvou3-vd-1");
        std::fs::write(&cookie, [0u8; 54]).expect("plant the cookie");
        let pidfile = format!(
            r#"{{"xvfb_pid":0,"wm_pid":null,"display":"","auth_path":{},"children":[],"started_at":1}}"#,
            serde_json::Value::String(cookie.display().to_string())
        );
        std::fs::write(session.join(PIDFILE_NAME), pidfile).expect("pidfile");

        // Make the cookie un-unlinkable: its PARENT dir read-only. The
        // lock file inside the runtime dir must already exist so the sweep
        // can still walk the tree.
        let runtime_dir_mode = std::fs::metadata(&runtime.dir)
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(&runtime.dir, std::fs::Permissions::from_mode(0o555))
            .expect("make the runtime dir read-only");
        sweep_orphans_with(|_| None);
        std::fs::set_permissions(
            &runtime.dir,
            std::fs::Permissions::from_mode(runtime_dir_mode),
        )
        .expect("restore the runtime dir permissions");

        assert!(
            cookie.exists(),
            "the stranded cookie must survive the failed sweep"
        );
        assert!(
            session.join(PIDFILE_NAME).exists(),
            "the pidfile (the retry owner) must survive the failed sweep"
        );

        // A later sweep with the failure gone retries the cookie and
        // consumes the record.
        sweep_orphans_with(|_| None);
        assert!(!cookie.exists(), "the retry sweep removes the cookie");
        assert!(!session.exists(), "the retry sweep consumes the record");
    }

    #[test]
    fn sweep_removes_the_relocated_cookie_of_a_dead_session_and_nothing_else() {
        let runtime = RuntimeDir::take("sweep-relocated");
        // The sweep walks `<home>/computer-use/vd/*`.
        let vd_root = runtime.home.join("computer-use").join("vd");
        std::fs::create_dir_all(&vd_root).expect("vd root");
        let session = vd_root.join("vd-1");
        std::fs::create_dir_all(&session).expect("session dir");
        let cookie = runtime.dir.join("xauth_pinvou3-vd-1");
        std::fs::write(&cookie, [0u8; 54]).expect("plant the cookie");
        // A bystander with our naming but no pidfile behind it: another
        // live session's cookie.
        let bystander = runtime.dir.join("xauth_pinvou3-vd-2");
        std::fs::write(&bystander, [0u8; 54]).expect("plant the bystander");
        // A file that is not ours, named by a pidfile all the same.
        let foreign = runtime.home.join("not-ours");
        std::fs::write(&foreign, b"keep").expect("plant the foreign file");
        let pidfile = |auth_path: &Path| {
            format!(
                r#"{{"xvfb_pid":0,"wm_pid":null,"display":"","auth_path":{},"children":[],"started_at":1}}"#,
                serde_json::Value::String(auth_path.display().to_string())
            )
        };
        std::fs::write(session.join(PIDFILE_NAME), pidfile(&cookie)).expect("pidfile");
        let other = vd_root.join("vd-2");
        std::fs::create_dir_all(&other).expect("other session dir");
        std::fs::write(other.join(PIDFILE_NAME), pidfile(&foreign)).expect("pidfile");

        sweep_orphans_with(|_| None);

        assert!(!session.exists(), "the dead session dir is swept");
        assert!(!cookie.exists(), "its relocated cookie goes with it");
        assert!(bystander.exists(), "an unreferenced cookie is left alone");
        assert!(!other.exists());
        assert!(foreign.exists(), "a path that is not ours is never deleted");
    }

    #[test]
    fn drop_removes_a_relocated_cookie_but_never_an_in_dir_one_by_name() {
        let runtime = RuntimeDir::take("drop-relocated");
        let session = runtime.home.join("vd-9");
        std::fs::create_dir_all(&session).expect("session dir");
        let cookie = runtime.dir.join("xauth_pinvou3-vd-9");
        std::fs::write(&cookie, [0u8; 54]).expect("plant the cookie");
        drop(idle_backend(&session, &cookie, true));
        assert!(
            !cookie.exists(),
            "Drop must not strand the relocated cookie"
        );
        assert!(!session.exists(), "the session dir goes too");
        assert!(runtime.dir.exists(), "the runtime dir itself is not ours");

        // In-dir cookie (the pre-relocation shape): the dir removal covers
        // it and `authority_relocated` is false.
        let session = runtime.home.join("vd-10");
        std::fs::create_dir_all(&session).expect("session dir");
        let in_dir = session.join(AUTHORITY_FILE_NAME);
        std::fs::write(&in_dir, [0u8; 54]).expect("plant the in-dir cookie");
        drop(idle_backend(&session, &in_dir, false));
        assert!(!in_dir.exists() && !session.exists());
    }

    /// A relocated cookie Drop cannot remove must not have its only record
    /// deleted: the pidfile survives so sweep_orphans retries the cookie and
    /// the dir (the same contract as a crash mid-teardown).
    #[test]
    fn drop_keeps_the_pidfile_when_the_relocated_cookie_cannot_be_removed() {
        let runtime = RuntimeDir::take("drop-cookie-retry");
        // The sweep walks `<home>/computer-use/vd/*`.
        let vd_root = runtime.home.join("computer-use").join("vd");
        std::fs::create_dir_all(&vd_root).expect("vd root");
        let session = vd_root.join("vd-11");
        std::fs::create_dir_all(&session).expect("session dir");
        let cookie = runtime.dir.join("xauth_pinvou3-vd-11");
        std::fs::write(&cookie, [0u8; 54]).expect("plant the cookie");
        let pidfile = format!(
            r#"{{"xvfb_pid":0,"wm_pid":null,"display":"","auth_path":{},"children":[],"started_at":1}}"#,
            serde_json::Value::String(cookie.display().to_string())
        );
        std::fs::write(session.join(PIDFILE_NAME), pidfile).expect("pidfile");
        // Lock the runtime dir so the cookie's unlink fails (root bypasses
        // directory permissions, so the blocked-removal leg needs an
        // unprivileged run).
        let mut permissions = std::fs::metadata(&runtime.dir)
            .expect("metadata")
            .permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o555);
        std::fs::set_permissions(&runtime.dir, permissions).expect("lock the runtime dir");
        drop(idle_backend(&session, &cookie, true));
        // SAFETY: geteuid(2) reads a process attribute, touches no memory.
        let privileged = unsafe { libc::geteuid() } == 0;
        // Restore before asserting: the sweep needs the runtime dir writable.
        let mut permissions = std::fs::metadata(&runtime.dir)
            .expect("metadata")
            .permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o700);
        std::fs::set_permissions(&runtime.dir, permissions).expect("unlock the runtime dir");
        if privileged {
            eprintln!("note: running as root, the blocked-removal leg cannot be exercised");
        } else {
            assert!(
                session.exists(),
                "the pidfile must survive a failed cookie removal, for the sweep to retry"
            );
        }
        // Either way, the sweep finishes the job from the surviving pidfile.
        sweep_orphans_with(|_| None);
        assert!(!cookie.exists(), "the sweep removes the stranded cookie");
        assert!(!session.exists(), "and then the session dir");
    }

    #[test]
    fn early_exit_note_names_the_timing_status_and_the_last_output() {
        let status = ExitStatus::from_raw(46 << 8);
        let note = early_exit_note(
            Duration::from_millis(50),
            status,
            b"2026/12/01 cmd_run.go:1861: notice\ninternal error: cannot track application process\n",
        );
        assert_eq!(
            note,
            "the program exited 50 ms after launch (exit status: 46) and is not running on \
             the display. Its last output: 2026/12/01 cmd_run.go:1861: notice internal error: \
             cannot track application process"
        );
        // Nothing written: said so, no empty quote.
        assert_eq!(
            early_exit_note(Duration::from_millis(30), status, b"\n\t \n"),
            "the program exited 30 ms after launch (exit status: 46) and is not running on \
             the display (it printed nothing)"
        );
        // A signal death reads as one.
        assert!(
            early_exit_note(Duration::from_millis(5), ExitStatus::from_raw(9), b"")
                .contains("signal: 9")
        );
        // An exit-0 is ambiguous (a wrapper that handed off): claim nothing
        // about the desktop, defer to the screenshot.
        assert!(
            early_exit_note(Duration::from_millis(40), ExitStatus::from_raw(0), b"").starts_with(
                "the program exited 40 ms after launch (exit status: 0); if it was a \
                     launcher or wrapper, what it started may still be running"
            ),
            "an exit-0 note must not claim the display is empty"
        );
        assert!(
            !early_exit_note(Duration::from_millis(40), ExitStatus::from_raw(0), b"")
                .contains("is not running"),
            "an exit-0 note must not claim the display is empty"
        );
    }

    #[test]
    fn stderr_excerpt_is_one_clean_capped_line_keeping_the_end() {
        // Newlines, tabs and escape/control sequences collapse to spaces.
        assert_eq!(
            stderr_excerpt(b"\x1b[31mERROR:\x1b[0m\tMissing X server\n  or $DISPLAY \n"),
            Some("ERROR: Missing X server or $DISPLAY".to_string())
        );
        assert_eq!(stderr_excerpt(b""), None);
        assert_eq!(
            stderr_excerpt(&[0xff, 0xfe, 0x00]),
            None,
            "bytes that are not text carry nothing quotable"
        );
        // Over the cap: the END survives (a failure names its reason last),
        // behind a cut marker, and never a control character.
        let long: String = "x".repeat(STDERR_EXCERPT_CHARS + 40) + " the reason";
        let excerpt = stderr_excerpt(long.as_bytes()).expect("content");
        assert!(excerpt.starts_with('…'));
        assert!(excerpt.ends_with("the reason"));
        assert_eq!(
            excerpt.chars().count(),
            1 + STDERR_EXCERPT_CHARS,
            "marker plus exactly the cap"
        );
        assert_eq!(
            stderr_excerpt(b"\x07\x1b"),
            None,
            "bare escapes carry nothing quotable"
        );
        // An OSC terminated by ESC \ (ST) vanishes whole — the ST backslash
        // is part of the sequence, not text.
        assert_eq!(
            stderr_excerpt(b"\x1b]0;window title\x1b\\done\n"),
            Some("done".to_string())
        );
        // An OSC-ending ESC that starts a NEW sequence (no ST backslash)
        // hands over: the next CSI vanishes whole too.
        assert_eq!(
            stderr_excerpt(b"\x1b]0;title\x1b[31mred\x1b[0m plain\n"),
            Some("red plain".to_string())
        );
        // Invisible formatting (bidi overrides, zero-width marks) and the
        // Unicode line/paragraph separators collapse like control
        // characters: none may forge structure in the receipt.
        assert_eq!(
            stderr_excerpt("error\u{202E}tpyrcne\u{202C} missing".as_bytes()),
            Some("error tpyrcne missing".to_string())
        );
        assert_eq!(
            stderr_excerpt("a\u{200B}b\u{2028}c".as_bytes()),
            Some("a b c".to_string())
        );
    }

    /// A reader that yields `WouldBlock` while "empty", like a non-blocking
    /// pipe.
    struct Trickle {
        chunks: Vec<Vec<u8>>,
        exhausted: bool,
    }

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.chunks.is_empty() {
                return if self.exhausted {
                    Ok(0)
                } else {
                    Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
                };
            }
            let chunk = self.chunks.remove(0);
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    /// Round-2 review (J P2 + zhuowp P2): an ALWAYS-READY reader (a chunk
    /// for every read call, never WouldBlock) must not hold a pass forever —
    /// the per-pass chunk budget returns "pipe still open" with the reader
    /// kept, so the watch loop's deadline/cancellation checks stay
    /// observable; the tail cap still bounds the retained bytes.
    #[test]
    fn drain_available_pass_is_budgeted_against_an_always_ready_reader() {
        struct AlwaysReady;
        impl std::io::Read for AlwaysReady {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                for byte in buf.iter_mut() {
                    *byte = b'x';
                }
                Ok(buf.len())
            }
        }
        let mut reader = Some(AlwaysReady);
        let mut tail = Vec::new();
        assert!(
            drain_available(&mut reader, &mut tail),
            "budget exhaustion reports the pipe still open (reader kept for the next pass)"
        );
        assert_eq!(
            tail.len(),
            OPEN_STDERR_TAIL_BYTES,
            "the retained tail stays capped no matter how much streamed"
        );
        assert!(reader.is_some(), "the reader must survive a budgeted pass");
        // A second pass makes the same bounded progress (the caller can keep
        // polling; nothing about the budget consumes the reader).
        assert!(drain_available(&mut reader, &mut tail));
        assert_eq!(tail.len(), OPEN_STDERR_TAIL_BYTES);
    }

    #[test]
    fn drain_available_keeps_the_tail_and_reports_whether_the_pipe_still_open() {
        let mut reader = Some(Trickle {
            chunks: vec![b"first ".to_vec(), b"second".to_vec()],
            exhausted: false,
        });
        let mut tail = Vec::new();
        assert!(
            drain_available(&mut reader, &mut tail),
            "still open: WouldBlock"
        );
        assert_eq!(tail, b"first second");
        assert!(drain_available(&mut reader, &mut tail), "empty, not closed");
        assert_eq!(tail, b"first second");
        reader.as_mut().expect("reader kept while open").exhausted = true;
        assert!(!drain_available(&mut reader, &mut tail), "EOF closes it");
        assert!(reader.is_none(), "the reader is dropped at EOF");
        assert!(
            !drain_available(&mut reader, &mut tail),
            "a closed pipe stays closed"
        );

        // The tail keeps only the last OPEN_STDERR_TAIL_BYTES.
        let mut reader = Some(Trickle {
            chunks: vec![vec![b'a'; OPEN_STDERR_TAIL_BYTES + 10], b"tail".to_vec()],
            exhausted: false,
        });
        let mut tail = Vec::new();
        drain_available(&mut reader, &mut tail);
        assert_eq!(tail.len(), OPEN_STDERR_TAIL_BYTES);
        assert!(tail.ends_with(b"tail"));
    }

    /// Endless producer for the cancellation fixture: every pass reports
    /// "pipe still open", so only the flag can end the worker.
    struct EndlessWriter;
    impl std::io::Read for EndlessWriter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            for byte in buf.iter_mut() {
                *byte = b'x';
            }
            Ok(buf.len())
        }
    }

    /// One-shot producer for the EOF fixture.
    struct ExhaustedWriter;
    impl std::io::Read for ExhaustedWriter {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }

    #[test]
    fn drain_stderr_bounded_ends_at_eof_without_waiting_for_a_writer() {
        // Round-7 review P2: EOF (every writer gone) is the worker's own
        // natural end — it must not park on a closed pipe.
        // The worker consumes the Option by value; EOF release of the reader
        // itself is pinned by the drain_available test above.
        let reader = Some(ExhaustedWriter);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        drain_stderr_bounded(reader, &cancel);
    }

    #[test]
    fn drain_stderr_bounded_honours_cancellation_with_a_live_writer() {
        // Round-7 review P2: Stop's cancellation must end the worker even
        // while a surviving writer keeps the pipe open — bounded passes +
        // the flag check, never an unbounded wait.
        let reader = Some(EndlessWriter);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopper = Arc::clone(&cancel);
        let stopper_thread = std::thread::spawn(move || {
            std::thread::sleep(OPEN_WATCH_POLL * 2);
            stopper.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        drain_stderr_bounded(reader, &cancel);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the cancellation check must end the worker promptly"
        );
        stopper_thread.join().expect("stopper thread");
    }

    #[test]
    fn record_stderr_drain_prunes_finished_workers_on_every_push() {
        // Round-7 review P2: repeated opens (early handoffs, post-reap
        // handoffs) must not accumulate finished worker handles — every
        // push first drops the workers whose thread already exited, so the
        // registry holds at most the still-writing survivors.
        let drains = Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default()));
        let finished = {
            let worker = std::thread::Builder::new()
                .spawn(|| {})
                .expect("test worker");
            std::thread::sleep(OPEN_WATCH_POLL * 2);
            StderrDrain {
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                worker: Some(worker),
            }
        };
        record_stderr_drain(&drains, finished);
        let running_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = Arc::clone(&running_cancel);
        let running_worker = std::thread::Builder::new()
            .spawn(move || {
                while !worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
            })
            .expect("test worker");
        record_stderr_drain(
            &drains,
            StderrDrain {
                cancel: Arc::clone(&running_cancel),
                worker: Some(running_worker),
            },
        );
        // A finished worker pushes the prune again.
        let another_finished = {
            let worker = std::thread::Builder::new()
                .spawn(|| {})
                .expect("test worker");
            std::thread::sleep(OPEN_WATCH_POLL * 2);
            StderrDrain {
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                worker: Some(worker),
            }
        };
        record_stderr_drain(&drains, another_finished);
        {
            let registry = lock_stderr_drains(&drains);
            assert_eq!(
                registry.workers.len(),
                1,
                "finished workers are pruned — including an incoming already-finished handle — and only the still-running survivor stays"
            );
            assert!(
                !registry.workers[0].is_finished(),
                "the running worker is kept"
            );
        }
        cancel_and_join_stderr_drains(&drains);
        {
            let registry = lock_stderr_drains(&drains);
            assert!(
                registry.closed && registry.workers.is_empty(),
                "Stop closes the fence and drains the registry"
            );
        }
        running_cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn cancel_and_join_stderr_drains_ends_running_workers_promptly() {
        // Round-7 review P2: Stop owns the workers — cancel + join must
        // complete within a bounded window even though a writer would keep
        // the pipe open forever.
        let drains = Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default()));
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker = std::thread::Builder::new()
            .spawn(move || {
                // Simulates an always-open writer: only the flag can end it.
                while !worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
            })
            .expect("test worker");
        record_stderr_drain(
            &drains,
            StderrDrain {
                cancel: Arc::clone(&cancel),
                worker: Some(worker),
            },
        );
        let started = std::time::Instant::now();
        cancel_and_join_stderr_drains(&drains);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "cancel+join completes within one pass of the flag"
        );
        {
            let registry = lock_stderr_drains(&drains);
            assert!(registry.closed && registry.workers.is_empty());
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn record_stderr_drain_after_the_fence_cancels_on_arrival() {
        // Round-9 review P2: a detached reaper can land its registration
        // after Stop/Drop swept the registry — the fence must cancel that
        // worker immediately instead of letting it run unowned. The worker
        // runs on the SAME token the registration carries, so the
        // assertion observes actual termination, not just the flag.
        let drains = Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default()));
        let late_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loop_cancel = Arc::clone(&late_cancel);
        let worker = std::thread::Builder::new()
            .spawn(move || {
                while !loop_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
            })
            .expect("test worker");
        // Close the fence BEFORE the registration lands.
        cancel_and_join_stderr_drains(&drains);
        record_stderr_drain(
            &drains,
            StderrDrain {
                cancel: Arc::clone(&late_cancel),
                worker: Some(worker),
            },
        );
        {
            let registry = lock_stderr_drains(&drains);
            assert!(
                registry.closed && registry.workers.is_empty(),
                "the late registration is rejected"
            );
        }
        // The rejected worker was cancelled on arrival with its own token:
        // joining proves it actually exited.
        let started = std::time::Instant::now();
        while !late_cancel.load(std::sync::atomic::Ordering::SeqCst)
            && started.elapsed() < std::time::Duration::from_secs(5)
        {
            std::thread::sleep(OPEN_WATCH_POLL);
        }
        assert!(
            late_cancel.load(std::sync::atomic::Ordering::SeqCst),
            "a fenced-off registration arrives cancelled"
        );
    }

    #[test]
    fn stop_rotates_to_a_fresh_open_registry_and_the_old_generation_stays_closed() {
        // Round-9 review P2: the backend is reused across grants, so Stop
        // must rotate to a fresh OPEN registry (a new handoff after a
        // re-grant stays drainable) while the old generation remains closed
        // for its detached reapers' late registrations. The simulation
        // exercises BOTH steps of the actual release transition: the
        // rotation first installs the fresh registry (a late old-generation
        // registration lands into the still-open old Arc), then the sweep
        // closes the old generation and cancels what landed.
        let mut registry_slot = Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default()));
        let fresh = Arc::new(std::sync::Mutex::new(StderrDrainRegistry::default()));

        // Step 1 — the rotation: mem::replace installs the fresh registry.
        let old_generation = std::mem::replace(&mut registry_slot, Arc::clone(&fresh));
        {
            let registry = lock_stderr_drains(&old_generation);
            assert!(
                !registry.closed,
                "the old generation is still open right after the rotation"
            );
        }

        // Step 2 — a late old-generation registration lands into the
        // still-open old Arc (the race window). Its completion is observed
        // through a shared flag: the worker sets it when its loop ends.
        let late_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let late_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let late_loop_cancel = Arc::clone(&late_cancel);
        let late_loop_exited = Arc::clone(&late_exited);
        let late_worker = std::thread::Builder::new()
            .spawn(move || {
                while !late_loop_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
                late_loop_exited.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .expect("test worker");
        record_stderr_drain(
            &old_generation,
            StderrDrain {
                cancel: Arc::clone(&late_cancel),
                worker: Some(late_worker),
            },
        );
        {
            let registry = lock_stderr_drains(&old_generation);
            assert!(
                !registry.closed && registry.workers.len() == 1,
                "the late registration lands into the still-open old generation"
            );
        }

        // Step 3 — the release sweep closes the old generation, cancels and
        // joins what landed (the sweep owns the handle, so no
        // use-after-move is involved in observing termination).
        cancel_and_join_stderr_drains(&old_generation);
        {
            let registry = lock_stderr_drains(&old_generation);
            assert!(
                registry.closed && registry.workers.is_empty(),
                "the sweep closes the old generation and clears the landed worker"
            );
        }
        let started = std::time::Instant::now();
        while !late_exited.load(std::sync::atomic::Ordering::SeqCst)
            && started.elapsed() < std::time::Duration::from_secs(5)
        {
            std::thread::sleep(OPEN_WATCH_POLL);
        }
        assert!(
            late_exited.load(std::sync::atomic::Ordering::SeqCst),
            "the swept late worker actually terminated"
        );

        // Step 4 — a registration landing after the sweep is rejected
        // cancelled on arrival; its completion is observed the same way.
        let post_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let post_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let post_loop_cancel = Arc::clone(&post_cancel);
        let post_loop_exited = Arc::clone(&post_exited);
        let post_worker = std::thread::Builder::new()
            .spawn(move || {
                while !post_loop_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
                post_loop_exited.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .expect("test worker");
        record_stderr_drain(
            &old_generation,
            StderrDrain {
                cancel: Arc::clone(&post_cancel),
                worker: Some(post_worker),
            },
        );
        {
            let registry = lock_stderr_drains(&old_generation);
            assert!(
                registry.closed && registry.workers.is_empty(),
                "a post-sweep registration is rejected"
            );
        }
        let started = std::time::Instant::now();
        while !post_exited.load(std::sync::atomic::Ordering::SeqCst)
            && started.elapsed() < std::time::Duration::from_secs(5)
        {
            std::thread::sleep(OPEN_WATCH_POLL);
        }
        assert!(
            post_exited.load(std::sync::atomic::Ordering::SeqCst),
            "the rejected post-sweep worker terminates (cancelled on arrival)"
        );

        // Step 5 — a fresh admission into the rotated slot stays OPEN and
        // owned (the reuse contract: a handoff after a re-grant must stay
        // drainable).
        let new_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let new_worker_cancel = Arc::clone(&new_cancel);
        let new_worker = std::thread::Builder::new()
            .spawn(move || {
                while !new_worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(OPEN_WATCH_POLL);
                }
            })
            .expect("test worker");
        record_stderr_drain(
            &fresh,
            StderrDrain {
                cancel: Arc::clone(&new_cancel),
                worker: Some(new_worker),
            },
        );
        {
            let registry = lock_stderr_drains(&fresh);
            assert!(
                !registry.closed && registry.workers.len() == 1,
                "the fresh generation stays open and owns the new handoff"
            );
        }
        cancel_and_join_stderr_drains(&fresh);
        new_cancel.store(true, std::sync::atomic::Ordering::SeqCst);

        // Step 6 — the capacity half of the same transition (the
        // reservation model, round-9 review P2): outstanding open-capacity
        // reservations are generation state, so Stop's rotation retires
        // them wholesale — the fresh registry starts at load 0 and the gate
        // admits again immediately, while a late old-generation handoff
        // release is a fenced no-op that must not touch the fresh
        // generation's accounting. Driven through the real release path
        // (`release_os_grant`), not the raw mem::replace simulation above.
        let dir = tempfile::Builder::new()
            .prefix("pinvou3-cu-stop-reserve-")
            .tempdir()
            .expect("temp session dir");
        let mut backend = idle_backend(dir.path(), &dir.path().join("auth"), false);
        for _ in 0..MAX_OPEN_CHILDREN {
            backend
                .ensure_open_capacity()
                .expect("each admission below the cap must pass");
        }
        let old_generation = Arc::clone(&backend.stderr_drains);
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load, MAX_OPEN_CHILDREN,
                "each admission holds exactly one reservation before Stop"
            );
        }
        backend.release_os_grant().expect("the Stop release");
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert!(
                !registry.closed && registry.load == 0,
                "the rotated-in generation starts open and unloaded"
            );
        }
        backend
            .ensure_open_capacity()
            .expect("the fresh generation admits immediately after Stop");
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load, 1,
                "the post-Stop admission holds its reservation on the fresh generation"
            );
        }
        // A late old-generation handoff release lands fenced: a no-op that
        // leaves both the retired generation's stale load and the fresh
        // generation's accounting untouched.
        release_stderr_drain_slot(&old_generation);
        {
            let registry = lock_stderr_drains(&old_generation);
            assert!(
                registry.closed && registry.load == MAX_OPEN_CHILDREN,
                "the retired generation keeps its stale load fenced off"
            );
        }
        {
            let registry = lock_stderr_drains(&backend.stderr_drains);
            assert_eq!(
                registry.load, 1,
                "the fenced late release must not touch the fresh generation"
            );
        }
        cancel_and_join_stderr_drains(&backend.stderr_drains);
    }

    #[test]
    fn write_xauthority_with_fallback_moves_the_cookie_home_when_the_relocated_store_fails_later() {
        // Round-7 review P2: the relocated store can fail AFTER the
        // creation-time probe succeeded (runtime tmpfs fills up, quota); a
        // later write must fall back to the private session file and flip
        // the authority state, not fail the display.
        let session = tempfile::Builder::new()
            .prefix("vd-auth-fallback-session-")
            .tempdir()
            .expect("session tempdir");
        let runtime = tempfile::Builder::new()
            .prefix("vd-auth-fallback-runtime-")
            .tempdir()
            .expect("runtime tempdir");
        let relocated = runtime.path().join("vd-cookie-fixture");
        let entry_a = b"entry-a".to_vec();
        let entry_b = b"entry-b".to_vec();

        // Creation-time probe equivalent: the relocated write succeeds.
        let (path, still_relocated) =
            write_xauthority_with_fallback(&relocated, true, session.path(), &entry_a)
                .expect("the preferred write succeeds while the store is healthy");
        assert_eq!(path, relocated);
        assert!(still_relocated);
        assert_eq!(std::fs::read(&relocated).expect("relocated bytes"), entry_a);

        // The store goes unhealthy later (read-only runtime dir: the atomic
        // write's temp file cannot be created there).
        let mut permissions = std::fs::metadata(runtime.path()).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o500);
        std::fs::set_permissions(runtime.path(), permissions).expect("read-only runtime dir");

        let (path, still_relocated) =
            write_xauthority_with_fallback(&relocated, true, session.path(), &entry_b)
                .expect("the session fallback keeps the display alive");
        let in_dir = session.path().join(AUTHORITY_FILE_NAME);
        assert_eq!(path, in_dir, "the final authority path is the session file");
        assert!(!still_relocated, "the relocation flag flips with the home");
        assert_eq!(
            std::fs::read(&in_dir).expect("session bytes"),
            entry_b,
            "the session file carries the newest entry"
        );
        // The fallback attempts to remove the stale relocated cookie so the
        // session teardown (which now tracks only the in-dir path) does not
        // strand a 0600 secret. This runtime dir is read-only, so removal
        // fails best-effort and the old file remains as the disclosed
        // residue; the writable case is covered by the helper test below.
        assert_eq!(std::fs::read(&relocated).expect("relocated bytes"), entry_a);

        // Restore the mode so the tempdir cleanup can remove the dir.
        let mut permissions = std::fs::metadata(runtime.path()).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o700);
        std::fs::set_permissions(runtime.path(), permissions).expect("restore runtime dir");
    }

    #[test]
    fn write_xauthority_with_fallback_removes_the_stale_relocated_cookie_at_the_call_site() {
        // Pin the cleanup call site, not just the helper: the relocated write
        // fails while its directory stays writable, so a missing cleanup call
        // leaves the stale 0600 cookie behind.
        let session = tempfile::Builder::new()
            .prefix("vd-auth-cleanup-call-session-")
            .tempdir()
            .expect("session tempdir");
        let runtime = tempfile::Builder::new()
            .prefix("vd-auth-cleanup-call-runtime-")
            .tempdir()
            .expect("runtime tempdir");
        let relocated = runtime.path().join("vd-cookie-fixture");
        std::fs::write(&relocated, b"stale cookie").expect("seed stale relocated cookie");
        let entry = b"entry".to_vec();
        let in_dir = session.path().join(AUTHORITY_FILE_NAME);

        let (path, still_relocated) = write_xauthority_with_fallback_using(
            &relocated,
            true,
            session.path(),
            &entry,
            |target, bytes| {
                if target == relocated.as_path() {
                    Err(std::io::Error::other("relocated store write failed"))
                } else {
                    crate::platform::filesystem::atomic_write_private(target, bytes)
                }
            },
        )
        .expect("the session fallback keeps the display alive");
        assert_eq!(path, in_dir);
        assert!(!still_relocated);
        assert_eq!(std::fs::read(&in_dir).expect("session bytes"), entry);
        assert!(
            !relocated.exists(),
            "fallback removes the stale relocated cookie through the call site"
        );
    }

    #[test]
    fn cleanup_stale_relocated_cookie_removes_regular_file_and_tolerates_failure() {
        let runtime = tempfile::Builder::new()
            .prefix("vd-auth-cleanup-runtime-")
            .tempdir()
            .expect("runtime tempdir");
        let stale = runtime.path().join("xauth_pinvou3-vd-stale");
        std::fs::write(&stale, b"stale cookie").expect("seed stale cookie");
        cleanup_stale_relocated_cookie(&stale);
        assert!(
            !stale.exists(),
            "successful fallback removes the stale relocated cookie"
        );
        // Already absent is an idempotent success.
        cleanup_stale_relocated_cookie(&stale);

        // A non-removable path (here a non-empty directory) must not turn the
        // already-successful fallback into an error; cleanup stays best-effort.
        let blocker = runtime.path().join("xauth_pinvou3-vd-blocker");
        std::fs::create_dir(&blocker).expect("blocker dir");
        std::fs::write(blocker.join("keep"), b"keep").expect("non-empty dir");
        cleanup_stale_relocated_cookie(&blocker);
        assert!(blocker.exists(), "unremovable entry is left untouched");
    }

    #[test]
    fn write_xauthority_with_fallback_stays_put_while_the_preferred_store_is_healthy() {
        let session = tempfile::Builder::new()
            .prefix("vd-auth-stay-session-")
            .tempdir()
            .expect("session tempdir");
        let runtime = tempfile::Builder::new()
            .prefix("vd-auth-stay-runtime-")
            .tempdir()
            .expect("runtime tempdir");
        let relocated = runtime.path().join("vd-cookie-fixture");
        let entry = b"entry".to_vec();
        let (path, still_relocated) =
            write_xauthority_with_fallback(&relocated, true, session.path(), &entry)
                .expect("healthy store keeps the relocation");
        assert_eq!(path, relocated);
        assert!(still_relocated);
        assert!(
            !session.path().join(AUTHORITY_FILE_NAME).exists(),
            "no session copy is written while the preferred store works"
        );
    }

    #[test]
    fn write_xauthority_with_fallback_stays_fatal_when_nothing_is_relocated() {
        // Round-7 review P2, control: the fallback exists only for the
        // optional relocation — an in-session write failure must stay fatal.
        let session = tempfile::Builder::new()
            .prefix("vd-auth-fatal-session-")
            .tempdir()
            .expect("session tempdir");
        let in_dir = session.path().join(AUTHORITY_FILE_NAME);
        let entry = b"entry".to_vec();
        let mut permissions = std::fs::metadata(session.path()).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o500);
        std::fs::set_permissions(session.path(), permissions).expect("read-only session dir");
        let outcome = write_xauthority_with_fallback(&in_dir, false, session.path(), &entry);
        let mut permissions = std::fs::metadata(session.path()).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o700);
        std::fs::set_permissions(session.path(), permissions).expect("restore session dir");
        assert!(
            outcome.is_err(),
            "an in-session failure without relocation stays fatal"
        );
    }
}
