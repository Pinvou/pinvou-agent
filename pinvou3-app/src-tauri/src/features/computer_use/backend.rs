//! The backend trait and the dedicated worker thread.
//!
//! xcap/enigo/platform a11y objects are all synchronous with thread affinity (and contain
//! unsafe FFI internally), so all backend work runs on **one dedicated worker thread per
//! session**: the backend object is constructed, used, and dropped on that thread, never
//! moving across threads. `BackendHandle` is a cloneable channel wrapper; the tool layer
//! (async) calls its synchronous methods via `spawn_blocking`.
//!
//! When all `BackendHandle` clones are dropped, the thread's Drop sends `Shutdown` and joins
//! the exit.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;

/// Wait ceiling for a single backend request. It must cover the worst legal
/// SUM of one lazy-start path, not any single phase: every portal round-trip
/// has THREE independently bounded phases (AddMatch subscription + method
/// call + response wait). Worst legal lazy-start request:
/// - CreateSession + SelectDevices + SelectSources: 3 x (30s subscribe +
///   30s call + 30s response) = 270s
/// - Start: 30s subscribe + 30s call + 120s response = 180s
/// - OpenPipeWireRemote: +30s (on the same ensure_started chain whenever
///   the request auto-captures; hold_key always does, T3 screens it)
/// - the request itself: hold_key 4 keys 4x(10s press+release) + 30s hold
///   = 110s, drag motion+press+12 waypoints+release = 150s
/// = 632s worst legal lazy-start request (recycle Session.Close included);
/// 700s leaves margin. (The previous value, 600s, under-counted the drag's
/// 12 per-waypoint notify ceilings and the poisoned-recycle close; 530s
/// before that ignored hold_key chords; 400s under-counted the per-round-trip
/// AddMatch subscription phase and the press/release notify bounds; 340s
/// before that under-counted OpenPipeWireRemote.) Below the true sum the
/// lazy-start slow path false-times-out: the caller reports failure and
/// retries while the already-dequeued zombie request still executes — the
/// double injection this constant exists to prevent. The historical findings
/// still hold: an unbounded wait lets one wedged XTEST/CGEvent/portal call
/// queue every later request of the session forever. The timeout only frees
/// the caller; on timeout/disconnect it sets the request's cancel flag and
/// the worker checks it after dequeue, before execution, and — for the
/// multi-event request kinds (type) — again between injected events, so an
/// abandoned request stops early instead of running to completion. (scroll
/// is a bounded ≤100-click loop, seconds at worst, and is not checked
/// between clicks — documented residual.) Residual
/// gap (inherent platform limitation, recorded honestly): a request already
/// inside a single OS call (XTEST/CGEvent/portal notify) cannot be
/// interrupted; while the worker stays wedged in an OS call, later requests
/// are rejected by the in-flight flag instead of queueing onto the thread.
const BACKEND_CALL_TIMEOUT: Duration = Duration::from_secs(700);

use super::types::{
    Capabilities, Capture, ComputerUseError, ElementInfo, Key, MouseButton, ScrollDirection,
    UiTreeOptions,
};

/// Platform backend contract. All methods are synchronous and `Result`-driven; when the
/// platform lacks a capability, return `ComputerUseError::unsupported` — never degrade
/// silently or reuse another platform's implementation.
///
/// Coordinate contract:
/// - `capture` returns device physical pixels plus an input scale factor (see [`Capture`]).
/// - `cursor_position` returns global INPUT-space coordinates — the same
///   space `move_to` / `click` / `drag` take (Windows/X11 physical pixels,
///   macOS CGEvent points, Wayland stream-logical pixels). A global
///   device-pixel space is deliberately NOT the contract: on mixed-DPI
///   macOS the per-monitor device rects overlap, so a well-defined global
///   device-pixel space does not exist there.
/// - The coordinate arguments of `move_to` / `click` / `drag` / `scroll` / `element_at_point`
///   are **input coordinate space** (Windows physical pixels; macOS CGEvent points).
pub trait ComputerUseBackend: Send {
    fn capabilities(&self) -> Capabilities;
    fn capture(&mut self) -> Result<Capture, ComputerUseError>;
    fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError>;
    fn move_to(&mut self, x: i32, y: i32) -> Result<(), ComputerUseError>;
    /// count: 1 = single click, 2 = double click, 3 = triple click.
    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), ComputerUseError>;
    fn mouse_down(&mut self, button: MouseButton) -> Result<(), ComputerUseError>;
    fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError>;
    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<(), ComputerUseError>;
    /// clicks: wheel detents (positive; the direction is given by `direction`).
    fn scroll(&mut self, direction: ScrollDirection, clicks: u32) -> Result<(), ComputerUseError>;
    fn type_text(&mut self, text: &str) -> Result<(), ComputerUseError>;
    /// Press all keys then release them in reverse (a chord).
    fn key_chord(&mut self, keys: &[Key]) -> Result<(), ComputerUseError>;
    /// Hold the chord for `ms` milliseconds, then release.
    fn hold_key(&mut self, keys: &[Key], ms: u64) -> Result<(), ComputerUseError>;
    /// Serialized accessibility tree text (format is backend-defined; an indented text tree
    /// is recommended).
    fn ui_tree(&mut self, opts: &UiTreeOptions) -> Result<String, ComputerUseError>;
    fn element_at_point(&mut self, x: i32, y: i32)
    -> Result<Option<ElementInfo>, ComputerUseError>;
    /// Returns the element currently holding keyboard focus (used for the T3 screening of
    /// keyboard actions).
    /// Ok(None) = definitively no focused element; Err = the query failed or the platform
    /// does not support it (the tool layer treats it best-effort: when screening is
    /// unavailable the action proceeds, and only a positive hit on a password/listed role
    /// requires confirmation).
    fn focused_element(&mut self) -> Result<Option<ElementInfo>, ComputerUseError> {
        let _ = &mut *self;
        Err(ComputerUseError::unsupported(
            "focused_element",
            "this backend cannot query the keyboard-focused element",
        ))
    }
    /// Called when the user revokes session authorization / global stop / the master switch
    /// turns off: closes the **persistent OS-level authorization** held by this backend
    /// (the Wayland RemoteDesktop portal session is a system-level input
    /// authorization; if revoke/stop only cleared in-app state it would
    /// live until process exit, contradicting the user-visible "can be
    /// stopped at any time" promise). X11 XTEST,
    /// Windows SendInput, and macOS CGEvent have no persistent grant, so the default is a
    /// no-op. After the call the backend must remain usable: the next action lazily rebuilds
    /// the grant via the existing path (the user will see the system authorization dialog
    /// when needed).
    fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
        let _ = &mut *self;
        Ok(())
    }
    /// Request-scoped cancel flag (see [`BackendRequest::cancelled`]): the worker sets it
    /// before dispatching each request and clears it afterwards. Implementations of
    /// multi-event requests check it between events, so a request the caller has already
    /// abandoned on timeout stops injecting immediately — the one-shot check at dequeue
    /// cannot stop long requests that legitimately exceed the call budget: Wayland
    /// per-character injection costs two bounded portal notifications per character;
    /// 10k characters on a degraded bus far exceeds the call budget, and after the caller
    /// times out, the zombie request would double-inject alongside the retry. type checks
    /// between chunks/characters on all three platforms; drag checks between waypoints
    /// and hold_key polls the flag in 100 ms slices on all three platforms. scroll and
    /// single one-shot events do not check (seconds-bounded at most, see the residual
    /// notes in the BACKEND_CALL_TIMEOUT comment).
    fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) {
        let _ = flag;
    }
    /// Launch an application inside the display target. Virtual backends only;
    /// physical backends keep the default (explicit Unsupported) — opening apps
    /// on the user's real desktop is out of scope and disruptive.
    fn open_app(&mut self, program: &str, args: &[String]) -> Result<u32, ComputerUseError> {
        let _ = (program, args);
        Err(ComputerUseError::unsupported(
            "open",
            "launching applications is only available on a virtual display target",
        ))
    }
    /// Drain backend-accumulated warnings for the action just executed (the
    /// warnings vector is cleared by the drain). A backend can only *detect*
    /// some conditions after the fact — e.g. the Windows hidden-desktop stack
    /// recognizes a packaged (Microsoft Store) keyboard target that is known
    /// to ignore message-level input while the posted messages still report
    /// delivery — and this channel is how such a condition reaches the model
    /// on an otherwise-successful receipt. The tool layer drains once per
    /// executed action: on success the strings render on the receipt like
    /// the tool layer's own warnings; on failure they are drained and
    /// discarded so they do not ride a later action's receipt. Best-effort,
    /// with the residuals disclosed on [`BackendHandle::take_warnings`]: the
    /// drain itself is an ordinary query request — deliberately not
    /// stop-cancellable — but a worker wedged in a single OS call past the
    /// drain's own call budget can leave the advisory behind, for the next
    /// executed action's drain to consume (rendered on that action's
    /// success receipt, discarded when that action fails); a concurrent
    /// same-session dispatch can similarly strand an advisory onto the next
    /// action by gate-rejecting this drain.
    fn take_warnings(&mut self) -> Vec<String> {
        let _ = &mut *self;
        Vec::new()
    }
}

enum BackendRequestKind {
    Capabilities,
    Capture,
    CursorPosition,
    MoveTo {
        x: i32,
        y: i32,
    },
    Click {
        button: MouseButton,
        count: u8,
    },
    MouseDown {
        button: MouseButton,
    },
    MouseUp {
        button: MouseButton,
    },
    Drag {
        from: (i32, i32),
        to: (i32, i32),
    },
    Scroll {
        direction: ScrollDirection,
        clicks: u32,
    },
    TypeText {
        text: String,
    },
    KeyChord {
        keys: Vec<Key>,
    },
    HoldKey {
        keys: Vec<Key>,
        ms: u64,
    },
    UiTree {
        opts: UiTreeOptions,
    },
    ElementAtPoint {
        x: i32,
        y: i32,
    },
    FocusedElement,
    ReleaseOsGrant,
    /// Launch an app inside the display target (virtual backends; physical
    /// backends answer with the trait's explicit-unsupported default).
    OpenApp {
        program: String,
        args: Vec<String>,
    },
    /// Drain the backend's accumulated action warnings (see the trait method
    /// of the same name). Never fails.
    TakeWarnings,
    /// Internal no-op that only wakes an idle worker (see
    /// [`BackendInner::release_cleanup_reservation`]): touches no backend
    /// method and carries no reply a caller reads.
    Wake,
    Shutdown,
}

enum BackendReply {
    Capabilities(Capabilities),
    Capture(Capture),
    CursorPosition((i32, i32)),
    Unit,
    Tree(String),
    Element(Option<ElementInfo>),
    /// The spawned child's pid (open_app).
    Pid(u32),
    /// Backend-accumulated warnings drained by [`BackendHandle::take_warnings`].
    Warnings(Vec<String>),
}

type BackendResult = Result<BackendReply, ComputerUseError>;

struct BackendRequest {
    kind: BackendRequestKind,
    reply: Sender<BackendResult>,
    /// Cancel flag: the caller and the request each hold half of an `Arc`. It is set once the
    /// caller gives up on timeout/channel disconnect, or by a control request / Drop via
    /// `BackendInner::cancel_live_requests`; the worker checks it after dequeue and
    /// before execution, and a cancelled request is not executed (without
    /// the skip, a request the caller abandoned on timeout was still
    /// executed as usual — by then the physical input lock was released
    /// and the guard would not re-check, other sessions could be injecting
    /// at the same time, breaking the cross-session serialization
    /// guarantee (which tool.rs scopes to physical targets — a virtual
    /// session injects into its own isolated display), and the model had
    /// already been told "the action failed").
    cancelled: Arc<AtomicBool>,
    /// Control-lane request (emergency-stop button release / OS-grant close / Shutdown):
    /// **exempt from the dequeue skip**. An action request executing late
    /// after cancellation is a double injection and must be blocked; control requests are the
    /// exact opposite — when a wedged worker recovers, a late release is strictly better than
    /// never executing (skipping would strand pressed buttons and portal sessions even though
    /// the worker has recovered). The cancel flag is still set for control requests; it is
    /// simply no longer used to skip them.
    control: bool,
}

fn dispatch(
    backend: &mut dyn ComputerUseBackend,
    kind: BackendRequestKind,
) -> Option<BackendResult> {
    let result = match kind {
        BackendRequestKind::Capabilities => BackendReply::Capabilities(backend.capabilities()),
        BackendRequestKind::Capture => match backend.capture() {
            Ok(capture) => BackendReply::Capture(capture),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::CursorPosition => match backend.cursor_position() {
            Ok(pos) => BackendReply::CursorPosition(pos),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::MoveTo { x, y } => match backend.move_to(x, y) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::Click { button, count } => match backend.click(button, count) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::MouseDown { button } => match backend.mouse_down(button) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::MouseUp { button } => match backend.mouse_up(button) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::Drag { from, to } => match backend.drag(from, to) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::Scroll { direction, clicks } => {
            match backend.scroll(direction, clicks) {
                Ok(()) => BackendReply::Unit,
                Err(error) => return Some(Err(error)),
            }
        }
        BackendRequestKind::TypeText { text } => match backend.type_text(&text) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::KeyChord { keys } => match backend.key_chord(&keys) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::HoldKey { keys, ms } => match backend.hold_key(&keys, ms) {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::UiTree { opts } => match backend.ui_tree(&opts) {
            Ok(tree) => BackendReply::Tree(tree),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::ElementAtPoint { x, y } => match backend.element_at_point(x, y) {
            Ok(element) => BackendReply::Element(element),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::FocusedElement => match backend.focused_element() {
            Ok(element) => BackendReply::Element(element),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::ReleaseOsGrant => match backend.release_os_grant() {
            Ok(()) => BackendReply::Unit,
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::OpenApp { program, args } => match backend.open_app(&program, &args) {
            Ok(pid) => BackendReply::Pid(pid),
            Err(error) => return Some(Err(error)),
        },
        BackendRequestKind::TakeWarnings => BackendReply::Warnings(backend.take_warnings()),
        BackendRequestKind::Wake => BackendReply::Unit,
        BackendRequestKind::Shutdown => return None,
    };
    Some(Ok(result))
}

/// The backend worker thread's well-known name (set at spawn); the process
/// panic hook redacts payload content only for panics on this thread.
const WORKER_THREAD_NAME: &str = "computer-use-backend";

/// Installs the payload-redacting panic hook exactly once per process. The
/// hook redacts ONLY panics on the worker thread, where dispatch runs: a
/// String panic payload can embed typed input content, and the default hook
/// would print it to stderr before `catch_unwind` sees it. Panics on every
/// other thread chain to the previous hook unchanged — diagnostics elsewhere
/// stay intact, and there is no per-request hook swapping (which would race
/// with parallel threads and hide unrelated panic messages).
fn install_worker_panic_redaction() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        crate::core::panic_hooks::chain(move |info| {
            if std::thread::current().name() == Some(WORKER_THREAD_NAME) {
                let location = info
                    .location()
                    .map(|location| format!("{}:{}", location.file(), location.line()))
                    .unwrap_or_else(|| "unknown location".to_string());
                eprintln!("[computer_use] panic at {location}: payload withheld");
                true
            } else {
                false
            }
        });
    });
}

fn worker_loop(
    factory: BackendFactory,
    rx: Receiver<BackendRequest>,
    startup: Sender<Result<(), ComputerUseError>>,
    cleanup_pending: Arc<AtomicUsize>,
) {
    // The worker deliberately holds NO sender of `rx`: the Drop path drops
    // the last external sender and relies on `rx.recv()` observing the
    // disconnect so a worker wedged in an OS call exits on its own once the
    // call unwinds (see `BackendInner::drop`). A sender clone kept for
    // requeueing would silence that disconnect forever and leak the thread
    // on every teardown — parked requests below are held in a local slot
    // instead, never re-sent into the channel.
    install_worker_panic_redaction();
    let mut backend = match factory() {
        Ok(backend) => {
            let _ = startup.send(Ok(()));
            backend
        }
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    // (#897 review P2 round 3: the cleanup reservation) While an emergency
    // cleanup is pending on this handle, an OpenApp must not execute ahead
    // of it: the whole point of the synchronous enqueue is that the release
    // precedes anything a re-granted session opens. A probe that fell back
    // to Deferred (the state mutex busy) enqueues late, so the reservation —
    // not the queue position — carries the ordering: the open parks in this
    // local FIFO slot until the reservation count reaches zero (each
    // in-flight cleanup releases exactly its own count when its requests
    // are enqueued, or it decides there is nothing to enqueue). The cycle
    // is bounded: counts always drain, and the last release also wakes an
    // idle worker so the parked slot drains at the very next loop-top with
    // no polling. Only OpenApp parks — it is the one request whose
    // EXECUTION feeds the kill list the cleanup terminates; a parked
    // type/drag has no ordering contract with the wind-down. Control
    // requests (the cleanup's own) are exempt by the guard's control term.
    fn reservation_parks(request: &BackendRequest, cleanup_pending: &AtomicUsize) -> bool {
        !request.control
            && cleanup_pending.load(Ordering::SeqCst) > 0
            && matches!(request.kind, BackendRequestKind::OpenApp { .. })
    }
    // Outcome of one request's full pre-execution checks and dispatch.
    enum Flow {
        Continue,
        Exit,
    }
    fn handle_request(backend: &mut Box<dyn ComputerUseBackend>, request: BackendRequest) -> Flow {
        // Check the cancel flag after dequeue and before execution: a request the caller
        // has abandoned (timeout) or that a control request / Drop has cancelled (see
        // `BackendInner::cancel_live_requests`) is not executed. Multi-event injection
        // (type) also checks the flag between events (see `set_cancel_flag`). Residual
        // gap (an inherent limitation at the platform API level, recorded honestly): a
        // request already inside a single OS call cannot be interrupted; it can only be
        // intercepted at call boundaries, so a stop still waits out the current event
        // (one chunk / one hold sleep), not the whole request.
        // Control-lane requests (control=true) are exempt: a late emergency-stop release
        // must execute rather than be skipped (see `BackendRequest::control`).
        if !request.control && request.cancelled.load(Ordering::SeqCst) {
            let _ = request.reply.send(Err(ComputerUseError::unavailable(
                // The flag is set by the caller's own timeout, by a control
                // request (stop/revoke), or by Drop — the worker cannot tell
                // which, so the message names all three.
                "request was cancelled before it executed (caller timeout, stop, or revoke); \
                 nothing was injected",
            )));
            return Flow::Continue;
        }
        // Hand the cancel flag to the backend before dispatch: multi-event injection (type)
        // checks it between events so a request the caller has abandoned stops injecting.
        // Cleared after dispatch so a stale flag does not affect later requests.
        backend
            .as_mut()
            .set_cancel_flag(Some(Arc::clone(&request.cancelled)));
        // dispatch as a whole runs inside catch_unwind: previously only some platforms'
        // capture paths had panic protection, and any other panic (enigo/UIA/portal layers)
        // would unwind-kill the worker thread, sticking the whole session at StartFailed
        // (the safe direction is no injection, but disabling the entire session forever
        // overshot). A panic becomes one Failed reply and the worker keeps serving later
        // requests. The panic payload may embed input content — the same reason it is
        // excluded from the reply/audit — and the DEFAULT panic hook prints that payload
        // to stderr before catch_unwind ever sees it. Worker-thread panics are redacted
        // by the process hook installed in `install_worker_panic_redaction` (this thread's
        // first action); no per-request hook swapping happens here.
        let dispatched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch(backend.as_mut(), request.kind)
        }));
        backend.as_mut().set_cancel_flag(None);
        match dispatched {
            Ok(Some(result)) => {
                let _ = request.reply.send(result);
                Flow::Continue
            }
            Ok(None) => Flow::Exit,
            Err(panic) => {
                // Deref first: `&panic` would unsize-coerce the Box itself to
                // `&dyn Any` (a Box is also `Any`), and every payload downcast
                // would fail.
                eprintln!(
                    "[computer_use] backend worker panicked: {}",
                    panic_payload_summary(&*panic)
                );
                let _ = request.reply.send(Err(ComputerUseError::failed(
                    "the computer use backend panicked while handling the request; \
                     the action may have partially executed",
                )));
                Flow::Continue
            }
        }
    }
    // OpenApps parked behind a pending cleanup, in arrival order.
    let mut parked: Vec<BackendRequest> = Vec::new();
    loop {
        // Resume parked opens the moment the last reservation releases (the
        // releasing side also sends a `Wake` so an idle worker gets this
        // loop-top even with no other traffic). The guard is re-checked per
        // request: a fresh cleanup starting mid-resume outranks the
        // remaining parked opens again.
        if !parked.is_empty() && cleanup_pending.load(Ordering::SeqCst) == 0 {
            for request in std::mem::take(&mut parked) {
                if reservation_parks(&request, &cleanup_pending) {
                    parked.push(request);
                    continue;
                }
                if let Flow::Exit = handle_request(&mut backend, request) {
                    return;
                }
            }
        }
        let Ok(request) = rx.recv() else {
            // Disconnect: every sender dropped. Reached in production only
            // by a worker wedged in an OS call whose teardown detached
            // instead of joining — the same silence that wedged case
            // already carries. Parked requests drop unreplied here; their
            // flags were set by the teardown's cancel_live_requests, and
            // callers time out against their own budget as they already do
            // for a request stranded behind a wedged dispatch.
            break;
        };
        if reservation_parks(&request, &cleanup_pending) {
            parked.push(request);
            continue;
        }
        if let Flow::Exit = handle_request(&mut backend, request) {
            // Shutdown (sent by `BackendInner::drop` after cancelling every
            // queued flag): parked siblings get the same cancelled reply as
            // queued ones — dropping them unreplied would strand their
            // callers on the full call budget with no answer.
            for request in std::mem::take(&mut parked) {
                let _ = request.reply.send(Err(ComputerUseError::unavailable(
                    "request was cancelled before it executed (caller timeout, stop, or revoke); \
                     nothing was injected",
                )));
            }
            return;
        }
    }
}

/// Input-safe summary of a caught panic payload for stderr logging. The
/// payload may embed typed input content (the same reason it is excluded
/// from reply/audit), so only the payload KIND is logged — a string
/// payload's head used to be logged (256 chars), but slice/format panics
/// commonly embed the string itself, which would leak typed text into the
/// stderr log.
fn panic_payload_summary(panic: &(dyn std::any::Any + Send)) -> String {
    if panic.downcast_ref::<&str>().is_some() || panic.downcast_ref::<String>().is_some() {
        "string panic payload (content withheld)".to_string()
    } else {
        "non-string panic payload".to_string()
    }
}

type BackendFactory =
    Box<dyn FnOnce() -> Result<Box<dyn ComputerUseBackend>, ComputerUseError> + Send>;

enum WorkerState {
    /// Lazy start: the factory is stored; the thread spawning the backend only happens when
    /// the first request arrives.
    Pending(Option<BackendFactory>),
    Running {
        tx: Sender<BackendRequest>,
        thread: JoinHandle<()>,
    },
    /// Startup failed (sticky): e.g. permission not granted; avoids rebuilding the thread per
    /// request and spamming.
    StartFailed(String),
    Shutdown,
}

struct BackendInner {
    state: Mutex<WorkerState>,
    /// In-flight flag (one per handle, shared by clones). The request
    /// channel is unbounded, so with a wedged worker every new call would
    /// occupy a blocking thread for up to BACKEND_CALL_TIMEOUT; the
    /// compare_exchange acquire/release pins concurrent in-flight requests
    /// to 1, and excess calls fail immediately instead of queueing onto
    /// threads.
    in_flight: AtomicBool,
    /// (#897 review P2 round 3) True from the moment a Stop/revoke schedules
    /// an emergency cleanup until that cleanup's requests are enqueued (or
    /// the cleanup decides there is nothing to enqueue). The worker parks a
    /// dequeued OpenApp behind this while it is non-zero, so a cleanup that
    /// fell back to Deferred (state mutex busy) still terminates the apps of
    /// the grant being revoked before any app a re-granted session opens —
    /// queue position alone cannot carry that ordering across a busy probe.
    /// A COUNT, not a bool: each in-flight cleanup owns one reservation and
    /// releases exactly its own, so an overlapping cleanup that enqueues
    /// first cannot open the gate while another cleanup's release is still
    /// outside the queue. Shared across handle clones (Arc).
    cleanup_pending: Arc<AtomicUsize>,
    /// Cancel flags of every action request currently queued on or executing
    /// in the worker (registered in `request_inner`, pruned when consumed).
    /// Control requests (emergency stop / revoke / shutdown) set every flag
    /// on this list, so an in-flight multi-event action (type) aborts at its
    /// next event boundary and queued actions are skipped at dequeue —
    /// previously only the caller's own timeout set its flag, so a Stop
    /// click had to wait out the entire remaining request while the
    /// emergency release queued behind it.
    live_cancels: Mutex<Vec<Arc<AtomicBool>>>,
    /// The worker's request sender, stashed at spawn time for non-blocking
    /// reservation-release wakes (see [`BackendInner::release_cleanup_reservation`]).
    /// `None` while never started. `release_cleanup_reservation` must NEVER
    /// reach the state mutex for this — `ensure_sender` holds that mutex
    /// across the whole factory startup (up to BACKEND_CALL_TIMEOUT), so a
    /// state-lock acquisition or an `ensure_sender` call on a release path
    /// would block Stop/revoke for as long as a concurrent first request's
    /// lazy start takes. The two startup-failure arms clear this entry
    /// alongside the local sender drop: a cached sender that outlives the
    /// teardown would hold the channel open past the disconnect contract
    /// (see the arms' comments).
    wake_tx: Mutex<Option<Sender<BackendRequest>>>,
}

impl BackendInner {
    fn ensure_sender(&self) -> Result<Sender<BackendRequest>, ComputerUseError> {
        let mut state = self.state.lock();
        match &mut *state {
            WorkerState::Pending(factory) => {
                let Some(factory) = factory.take() else {
                    return Err(ComputerUseError::unavailable(
                        "computer use backend factory already consumed",
                    ));
                };
                let (tx, rx) = channel::<BackendRequest>();
                let (startup_tx, startup_rx) = channel::<Result<(), ComputerUseError>>();
                // The name must come from WORKER_THREAD_NAME: the process panic
                // hook redacts payloads only on the thread with this exact
                // name, so a one-sided rename here would silently disable
                // payload redaction for every worker panic.
                let thread = match std::thread::Builder::new()
                    .name(WORKER_THREAD_NAME.to_string())
                    .spawn({
                        let cleanup_pending = Arc::clone(&self.cleanup_pending);
                        move || worker_loop(factory, rx, startup_tx, cleanup_pending)
                    }) {
                    Ok(thread) => thread,
                    Err(error) => {
                        // Sticky failure, same as the factory-error branch below: the
                        // factory is already consumed, so leaving the state at
                        // Pending(None) would only turn the real spawn error into the
                        // misleading "factory already consumed" on every later request.
                        let message = format!("cannot spawn computer use backend thread: {error}");
                        *state = WorkerState::StartFailed(message.clone());
                        return Err(ComputerUseError::unavailable(message));
                    }
                };
                // Stash a wake sender for `release_cleanup_reservation`
                // BEFORE the startup wait: from this moment a worker thread
                // exists, so a concurrent release may signal it without
                // touching this (still-held) state mutex or running
                // `ensure_sender`. The Wake may queue while the worker is
                // still inside the factory; on a startup failure the worker
                // exits and the queued request is simply never consumed.
                *self.wake_tx.lock() = Some(tx.clone());
                let startup = startup_rx.recv_timeout(BACKEND_CALL_TIMEOUT);
                // On the failure branches, stash (sender, thread): write the state under the
                // lock first and release the state lock, then finish up outside the lock.
                // The timeout branch previously called `thread.join()` inside the
                // state-lock critical section while the local tx was still alive and the
                // worker blocked in rx.recv() forever → join hung permanently while
                // holding the state lock, deadlocking the whole session.
                let mut cleanup: Option<(Sender<BackendRequest>, JoinHandle<()>)> = None;
                let result = match startup {
                    Ok(Ok(())) => {
                        *state = WorkerState::Running {
                            tx: tx.clone(),
                            thread,
                        };
                        Ok(tx)
                    }
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        *state = WorkerState::StartFailed(message.clone());
                        // The cached wake sender must die with the local one:
                        // keeping it would hold a channel sender past the
                        // teardown drops below, silencing the disconnect the
                        // surviving worker (timeout arm) relies on to exit
                        // once it unwinds from the factory — the same
                        // thread-leak class the worker's no-sender rule
                        // exists for.
                        *self.wake_tx.lock() = None;
                        cleanup = Some((tx, thread));
                        Err(error)
                    }
                    // Startup reply timed out (factory did not return within
                    // BACKEND_CALL_TIMEOUT) or the startup channel dropped
                    // (worker thread panicked). The sticky StartFailed state
                    // covers both, but the diagnosis differs: report the
                    // budget overrun as abandoned, not as a dead thread.
                    Err(_) => {
                        *state = WorkerState::StartFailed(
                            "computer use backend startup was abandoned (the factory did not \
                             return within the startup budget, or the thread died)"
                                .to_string(),
                        );
                        // Same reason as the factory-error arm: the cached
                        // wake sender must not outlive the teardown drops,
                        // or a worker still wedged inside the factory
                        // loses its disconnect exit when it finally
                        // unwinds into recv().
                        *self.wake_tx.lock() = None;
                        cleanup = Some((tx, thread));
                        Err(ComputerUseError::unavailable(
                            "computer use backend startup was abandoned (the factory did not \
                             return within the startup budget, or the thread died)",
                        ))
                    }
                };
                drop(state);
                if let Some((tx, thread)) = cleanup {
                    // Mirror the Drop impl: drop the sender first (the worker's rx.recv()
                    // sees the disconnect and exits the loop), then drop the JoinHandle so
                    // the thread detaches (in the startup-timeout branch the worker may
                    // still be stuck inside the factory call, and join would pin this
                    // caller's spawn_blocking thread forever); once the wedged factory
                    // returns, the worker sees the disconnect and exits on its own, and
                    // detaching only leaves a lingering thread without blocking anyone.
                    drop(tx);
                    drop(thread);
                }
                result
            }
            WorkerState::Running { tx, .. } => Ok(tx.clone()),
            WorkerState::StartFailed(message) => Err(ComputerUseError::unavailable(format!(
                "computer use backend is not available: {message}"
            ))),
            WorkerState::Shutdown => Err(ComputerUseError::unavailable(
                "computer use backend is shut down",
            )),
        }
    }

    /// The worker thread has exited / unwound (all senders dead) but the state machine is
    /// stuck at Running: migrate to sticky StartFailed, same semantics as a factory
    /// failure — otherwise every request for the rest of the session's lifetime would
    /// first enqueue successfully and then fail with the misleading
    /// "did not respond within <BACKEND_CALL_TIMEOUT>". States outside Running (concurrent
    /// migration / a racing Drop) are not overwritten.
    fn mark_thread_dead(&self) {
        let mut state = self.state.lock();
        if matches!(&*state, WorkerState::Running { .. }) {
            *state = WorkerState::StartFailed("computer use backend thread died".to_string());
        }
    }

    /// Registers an action request's cancel flag as live (queued or
    /// executing). Entries whose flag is already set have served their
    /// purpose (their caller timed out or the thread died) and are pruned on
    /// the way in, so the list stays bounded by the genuinely live requests
    /// plus at most the flags set since the last prune.
    fn register_cancel(&self, flag: Arc<AtomicBool>) {
        let mut live = self.live_cancels.lock();
        live.retain(|flag| !flag.load(Ordering::SeqCst));
        live.push(flag);
    }

    /// Sets the cancel flag of every live action request (see
    /// [`BackendInner::live_cancels`]) and returns the registry lock guard.
    /// Control callers hold the guard across their channel send so a request
    /// registering between the cancel and the send cannot slip past the
    /// sweep; fire-and-forget callers just drop the guard immediately.
    fn cancel_live_requests(&self) -> parking_lot::MutexGuard<'_, Vec<Arc<AtomicBool>>> {
        let live = self.live_cancels.lock();
        for flag in live.iter() {
            flag.store(true, Ordering::SeqCst);
        }
        live
    }

    /// Arms one cleanup's cleanup-pending reservation (see the field docs):
    /// overlapping cleanups each own one count, so cleanup B releasing its
    /// own cannot open the gate while cleanup A's release is still outside
    /// the queue.
    fn acquire_cleanup_reservation(&self) {
        self.cleanup_pending.fetch_add(1, Ordering::SeqCst);
    }

    /// Releases one cleanup's reservation. When the LAST one drops, parked
    /// opens may resume — but the worker may already be idle in `recv()`
    /// (it dispatched the enqueued release and looped back while this
    /// thread was still inside `enqueue_emergency_cleanup`), and the
    /// loop-top resume only runs between requests. A no-op `Wake` control
    /// request gives it one more dequeue, so the parked slot drains
    /// promptly instead of stranding the re-granted session until the next
    /// unrelated request arrives.
    /// Strictly non-blocking by design (review P2 round 6): this runs on
    /// the Stop/revoke caller thread, so it must not wait on the state
    /// mutex — `ensure_sender` holds that mutex across the whole factory
    /// startup (up to BACKEND_CALL_TIMEOUT), and a first request racing
    /// the NeverStarted probe's guard release can be mid-startup right
    /// here. The wake sender therefore comes from `wake_tx` (stashed at
    /// spawn time, behind a microsecond-scale mutex) — never from an
    /// `ensure_sender` call, which would also re-enter the blocking
    /// startup path. `None` = no worker yet (nothing could have parked);
    /// a send to a torn-down worker's dropped receiver errors and is
    /// ignored, same as Drop's Shutdown send.
    fn release_cleanup_reservation(&self) {
        if self.cleanup_pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            if let Some(tx) = self.wake_tx.lock().clone() {
                let _ = tx.send(BackendRequest {
                    kind: BackendRequestKind::Wake,
                    // Same reply-orphan shape as Drop's Shutdown send: the
                    // worker's reply goes to an already-dropped receiver.
                    reply: channel::<BackendResult>().0,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    control: true,
                });
            }
        }
    }

    /// Drops the registration of a request whose reply the caller received:
    /// the request has been consumed by the worker (executed or skipped), so
    /// no future control request needs to reach it.
    fn unregister_cancel(&self, flag: &Arc<AtomicBool>) {
        self.live_cancels
            .lock()
            .retain(|live| !Arc::ptr_eq(live, flag));
    }

    fn request(&self, kind: BackendRequestKind) -> Result<BackendReply, ComputerUseError> {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ComputerUseError::unavailable(
                "another computer use request is still in flight",
            ));
        }
        // Panic-safe release: `request_inner` can unwind (a panic in a
        // channel/lock op on this caller thread), and the previous bare
        // post-call store let such a panic latch `in_flight` at true
        // forever — every later request of the session would then fail fast
        // with "another computer use request is still in flight" until
        // process exit. The guard stores false on drop, covering both the
        // normal path and an unwind; the success path relies on the guard
        // alone (an additional explicit store of false would be harmless —
        // the store is idempotent — but redundant).
        struct ReleaseInFlight<'a> {
            flag: &'a AtomicBool,
        }
        impl Drop for ReleaseInFlight<'_> {
            fn drop(&mut self) {
                self.flag.store(false, Ordering::SeqCst);
            }
        }
        let _release_in_flight = ReleaseInFlight {
            flag: &self.in_flight,
        };
        self.request_inner(kind, false)
    }

    fn request_inner(
        &self,
        kind: BackendRequestKind,
        control: bool,
    ) -> Result<BackendReply, ComputerUseError> {
        let (reply_tx, reply_rx) = channel::<BackendResult>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let tx = if control {
            self.ensure_sender()?
        } else {
            // Register the cancel flag BEFORE ensure_sender: the lazy start
            // runs the whole backend factory while this request is already
            // "live", so a stop landing inside the startup window must find
            // the flag in the registry and latch it — the worker's
            // dequeue-skip then rejects the request once the startup
            // completes. Registering only after the start left that window
            // uncovered by both cancel mechanisms (round-17 finding): the
            // Pending fast path skipped the sweep and nothing was registered
            // to sweep, so the injection landed after the stop returned.
            //
            // TakeWarnings is deliberately NOT registered: it is a
            // side-effect-free query, not injected work, so a stop/revoke
            // sweep must not latch its flag and skip it at dequeue — a
            // skipped drain strands the failed action's advisory in the
            // backend, where a later action's drain would render it on the
            // WRONG receipt (the misattribution this channel exists to
            // prevent). An uncancellable late drain is harmless: it reads a
            // vector, and the tool layer either renders or discards the
            // result. (The drain can never be the lazy start itself —
            // `take_warnings` answers empty on a never-started handle — so
            // there is no startup window to protect here either.)
            if !matches!(kind, BackendRequestKind::TakeWarnings) {
                self.register_cancel(Arc::clone(&cancelled));
            }
            match self.ensure_sender() {
                Ok(tx) => tx,
                Err(error) => {
                    self.unregister_cancel(&cancelled);
                    return Err(error);
                }
            }
        };
        if control {
            // A control request (emergency mouse-up, OS-grant close, revoke
            // cleanup) exists to stop or clean up after in-flight work, so
            // cancel everything already queued on or executing in the worker
            // FIRST: the in-flight multi-event request aborts at its next
            // event boundary and queued actions are skipped at dequeue,
            // instead of the cleanup waiting out the whole remaining request
            // behind them. The control request's own flag is deliberately
            // NOT registered: control requests are exempt from the dequeue
            // skip and must still execute when their turn comes.
            //
            // The registry guard is held across the send: a request
            // registering between the sweep and the send would otherwise
            // queue (or even execute) ahead of the control request with a
            // clear flag — exactly the committed work the sweep exists to
            // stop. Holding it is deadlock-free: the worker never takes
            // this lock, and the mpsc send cannot block, so any concurrent
            // registration just waits out the enqueue.
            let live = self.cancel_live_requests();
            let sent = tx.send(BackendRequest {
                kind,
                reply: reply_tx,
                cancelled: Arc::clone(&cancelled),
                control,
            });
            drop(live);
            sent.map_err(|_| {
                // All senders dead means the worker thread is dead: migrate the state machine
                // from Running to sticky StartFailed so this request and all later ones get a
                // clear error.
                self.mark_thread_dead();
                ComputerUseError::unavailable("computer use backend thread died")
            })?;
        } else {
            tx.send(BackendRequest {
                kind,
                reply: reply_tx,
                cancelled: Arc::clone(&cancelled),
                control,
            })
            .map_err(|_| {
                self.mark_thread_dead();
                ComputerUseError::unavailable("computer use backend thread died")
            })?;
        }
        match reply_rx.recv_timeout(BACKEND_CALL_TIMEOUT) {
            // Reply received: the worker consumed the request (executed or
            // skipped) — drop the registration. The timeout branch keeps it:
            // the request may still be executing, and later control requests
            // must still reach its flag.
            Ok(result) => {
                self.unregister_cancel(&cancelled);
                result
            }
            // Timeout: set the cancel flag so the worker skips the request after dequeue (a
            // request already inside an OS call cannot be interrupted, see the worker_loop
            // comment). The wording honestly discloses the residual uncertainty: the
            // audit's error record must admit the action may still complete or have
            // partially completed, same as the panic path.
            Err(RecvTimeoutError::Timeout) => {
                cancelled.store(true, Ordering::SeqCst);
                Err(ComputerUseError::unavailable(format!(
                    "computer use backend did not respond within {BACKEND_CALL_TIMEOUT:?}; \
                     the action may still execute or has partially executed"
                )))
            }
            // Disconnect = the worker has exited, a different failure from a timeout, so
            // it is reported separately (both used to be lumped together as "did not
            // respond within <BACKEND_CALL_TIMEOUT>"). Setting the cancel flag here is
            // purely defensive (the dead worker will not consume requests anymore) and
            // lets the state machine settle in sync.
            Err(RecvTimeoutError::Disconnected) => {
                cancelled.store(true, Ordering::SeqCst);
                // A dead worker will never dequeue the requests still on the
                // channel; their registrations are pruned by the next
                // register_cancel.
                self.mark_thread_dead();
                Err(ComputerUseError::unavailable(
                    "computer use backend thread is not running",
                ))
            }
        }
    }

    /// Synchronous, NON-BLOCKING enqueue probe for the emergency cleanup
    /// (#897 review P2 round 2): the Stop/revoke command thread must never
    /// wait on the startup state lock, so this takes the live-cancels guard
    /// first (the same live→state order `Drop` uses — try_lock cannot wait,
    /// so no path holds state and waits for live) and then TRIES the state
    /// mutex:
    /// - `Pending` → never started; nothing was injected, skip the cleanup
    ///   without ever running the factory;
    /// - `Running` → clone the sender under the guard, sweep the live
    ///   cancels, and enqueue the button releases plus the OS-grant release
    ///   BEFORE releasing the guard — the serialized worker executes them
    ///   before anything a later re-grant of the session can enqueue, which
    ///   is what keeps the wind-down take() bound to the revoked grant;
    /// - guard busy / `StartFailed` / `Shutdown` → `Deferred`: the caller
    ///   falls back to the detached blocking cleanup. A busy guard can also
    ///   be an ORDINARY request cloning its sender (the round-3 correction):
    ///   a Running backend with recorded apps can therefore take this arm,
    ///   which is exactly why the caller arms the `cleanup_pending`
    ///   reservation before probing — the worker parks OpenApp requests
    ///   until the fallback's release is enqueued, carrying the ordering
    ///   the busy window loses.
    fn try_enqueue_emergency_cleanup(&self) -> EmergencyEnqueue {
        let live = self.cancel_live_requests();
        let state = match self.state.try_lock() {
            Some(state) => state,
            None => return EmergencyEnqueue::Deferred,
        };
        let tx = match &*state {
            WorkerState::Pending(_) => return EmergencyEnqueue::NeverStarted,
            WorkerState::Running { tx, .. } => tx.clone(),
            // StartFailed / Shutdown: the fallback's blocking enqueue answers
            // with the honest sticky error; nothing to reserve here.
            WorkerState::StartFailed(_) | WorkerState::Shutdown => {
                return EmergencyEnqueue::Deferred;
            }
        };
        let mut steps = Vec::new();
        let mut dead = false;
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            let (reply_tx, reply_rx) = channel::<BackendResult>();
            let cancelled = Arc::new(AtomicBool::new(false));
            let sent = tx.send(BackendRequest {
                kind: BackendRequestKind::MouseUp { button },
                reply: reply_tx,
                cancelled: Arc::clone(&cancelled),
                control: true,
            });
            match sent {
                Ok(()) => steps.push((EmergencyCleanupStep::MouseUp, reply_rx, cancelled)),
                Err(_) => {
                    dead = true;
                    break;
                }
            }
        }
        if !dead {
            let (reply_tx, reply_rx) = channel::<BackendResult>();
            let cancelled = Arc::new(AtomicBool::new(false));
            let sent = tx.send(BackendRequest {
                kind: BackendRequestKind::ReleaseOsGrant,
                reply: reply_tx,
                cancelled: Arc::clone(&cancelled),
                control: true,
            });
            match sent {
                Ok(()) => steps.push((EmergencyCleanupStep::ReleaseOsGrant, reply_rx, cancelled)),
                Err(_) => dead = true,
            }
        }
        // Release both guards BEFORE mark_thread_dead: it takes the state
        // lock, and this frame still holds it.
        let outcome = if dead {
            EmergencyEnqueue::Deferred
        } else {
            EmergencyEnqueue::Enqueued(steps)
        };
        drop(live);
        drop(state);
        if dead {
            self.mark_thread_dead();
        }
        outcome
    }

    /// The DETACHED cleanup arm's enqueue (it runs on the emergency-cleanup
    /// thread, never a command thread — the blocking `ensure_sender` is
    /// exactly what [`Self::try_enqueue_emergency_cleanup`] exists to keep
    /// off Stop/revoke). r10: ONE live-cancels guard across all four sends,
    /// the same sweep discipline as the atomic probe. The per-step
    /// `enqueue_control` loop this replaces re-swept between sends, so a
    /// re-granted session's `open_app` registering in the gap ahead of the
    /// final `ReleaseOsGrant` send was latched by THAT sweep and rejected
    /// as cancelled once the cleanup gate opened — a spurious cancel the
    /// single-guard arm never produces on the identical interleaving
    /// (fail-closed and retry-recovers, but timing-dependent, and the two
    /// lanes disagreed). A send failure still reports the honest
    /// dead-thread error and marks the thread dead (after the guards drop
    /// — `mark_thread_dead` takes the state lock), matching the per-step
    /// loop's tolerance; the caller releases the reservation immediately
    /// in that case (only MouseUps can be missing — `ReleaseOsGrant` is
    /// the final send, so no release ordering is left unprotected).
    fn enqueue_emergency_cleanup_locked(
        &self,
    ) -> Result<Vec<PendingEmergencyStep>, ComputerUseError> {
        let tx = self.ensure_sender()?;
        let live = self.cancel_live_requests();
        let mut steps = Vec::new();
        let mut dead = false;
        for (kind, step) in [
            (
                BackendRequestKind::MouseUp {
                    button: MouseButton::Left,
                },
                EmergencyCleanupStep::MouseUp,
            ),
            (
                BackendRequestKind::MouseUp {
                    button: MouseButton::Right,
                },
                EmergencyCleanupStep::MouseUp,
            ),
            (
                BackendRequestKind::MouseUp {
                    button: MouseButton::Middle,
                },
                EmergencyCleanupStep::MouseUp,
            ),
            (
                BackendRequestKind::ReleaseOsGrant,
                EmergencyCleanupStep::ReleaseOsGrant,
            ),
        ] {
            let (reply_tx, reply_rx) = channel::<BackendResult>();
            let cancelled = Arc::new(AtomicBool::new(false));
            let sent = tx.send(BackendRequest {
                kind,
                reply: reply_tx,
                cancelled: Arc::clone(&cancelled),
                control: true,
            });
            match sent {
                Ok(()) => steps.push((step, reply_rx, cancelled)),
                Err(_) => dead = true,
            }
        }
        drop(live);
        if dead {
            self.mark_thread_dead();
            return Err(ComputerUseError::unavailable(
                "computer use backend thread died",
            ));
        }
        Ok(steps)
    }

    /// Control lane: identical to [`Self::request`] but it deliberately
    /// bypasses the in-flight gate (no compare_exchange, `in_flight` is
    /// never touched). revoke/stop/emergency cleanup must not be rejected
    /// with "another computer use request is still in flight" while a long
    /// action runs (e.g. the 120s Wayland auth dialog) — the old routing
    /// made a user's Stop click close the in-app grant while the OS-level
    /// portal session survived. This is safe because the worker channel
    /// serializes execution: a control request enqueued while an action is
    /// in flight simply runs right after the current request resolves —
    /// that IS the "queue behind the in-flight action" semantics the old
    /// comment promised but `request` never delivered. Control requests are
    /// also exempt from the dequeue skip: a cleanup that
    /// timed out behind a wedged worker must run late when the worker
    /// recovers, never be discarded.
    fn request_control(&self, kind: BackendRequestKind) -> Result<BackendReply, ComputerUseError> {
        self.request_inner(kind, true)
    }
}

impl Drop for BackendInner {
    fn drop(&mut self) {
        // Transition the state machine to Shutdown under the lock, then
        // RELEASE the guard before teardown: the worker may be wedged in an
        // OS call indefinitely, and joining while holding the state mutex
        // would hang the dropping thread (possibly a Tauri/async thread at
        // teardown) forever while every other caller on the handle blocks
        // on that mutex.
        // Blocking bound (symmetric to a control request's call-budget
        // wait): `ensure_sender` holds this same mutex while waiting for
        // worker startup, up to BACKEND_CALL_TIMEOUT (700s), so a Drop
        // racing a lazy start can block on the lock for up to 700s.
        // Cancel everything queued or executing before the Shutdown request
        // is enqueued: the worker consumes its channel in order, so without
        // this a `type` still mid-run would finish injecting after the handle
        // was dropped. The registry guard is held across the whole teardown
        // (state transition, Shutdown send, sender drop): a request
        // registering in that window would otherwise enqueue behind the
        // Shutdown request, never be dequeued, and burn the full call budget
        // on a misleading timeout — holding the lock makes it wait out the
        // microsecond-scale teardown and fail with the honest
        // "backend thread died" send error instead. Deadlock-free for the
        // same reason as the control path: the worker never takes this lock
        // and the mpsc send cannot block.
        let live = self.cancel_live_requests();
        let previous = {
            let mut state = self.state.lock();
            std::mem::replace(&mut *state, WorkerState::Shutdown)
        };
        if let WorkerState::Running { tx, thread } = previous {
            let _ = tx.send(BackendRequest {
                kind: BackendRequestKind::Shutdown,
                reply: channel::<BackendResult>().0,
                // The Shutdown request must never carry a set cancel flag: the worker would
                // check the flag and skip first, never reaching the Shutdown branch to exit.
                // control=true as a second line of defense.
                cancelled: Arc::new(AtomicBool::new(false)),
                control: true,
            });
            // Drop the sender first (the worker's rx.recv() sees the disconnect and exits
            // the loop), then drop the JoinHandle so the thread detaches instead of joining
            // (same class as the startup-timeout cleanup in `ensure_sender`): when the
            // worker is wedged inside a single OS call, join would hang the cleanup thread
            // executing Drop forever — after the call returns, the wedged worker still sees
            // the disconnect and exits on its own; detach at worst leaves one lingering
            // thread and never blocks any caller.
            drop(tx);
            drop(thread);
        }
        drop(live);
    }
}

/// The cloneable backend handle (a channel wrapper). All methods block synchronously;
/// async callers should wrap in `tauri::async_runtime::spawn_blocking`.
#[derive(Clone)]
pub struct BackendHandle {
    inner: Arc<BackendInner>,
}

impl BackendHandle {
    /// Arc identity comparison: whether the two handles point at the same backend instance.
    pub fn is_same_backend(&self, other: &BackendHandle) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Lazy start: the factory executes on the worker thread only at the first request
    /// (constructing xcap/enigo objects).
    pub fn lazy(
        factory: impl FnOnce() -> Result<Box<dyn ComputerUseBackend>, ComputerUseError> + Send + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(BackendInner {
                state: Mutex::new(WorkerState::Pending(Some(Box::new(factory)))),
                in_flight: AtomicBool::new(false),
                cleanup_pending: Arc::new(AtomicUsize::new(0)),
                live_cancels: Mutex::new(Vec::new()),
                wake_tx: Mutex::new(None),
            }),
        }
    }

    pub fn capabilities(&self) -> Result<Capabilities, ComputerUseError> {
        match self.inner.request(BackendRequestKind::Capabilities)? {
            BackendReply::Capabilities(caps) => Ok(caps),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    pub fn capture(&self) -> Result<Capture, ComputerUseError> {
        match self.inner.request(BackendRequestKind::Capture)? {
            BackendReply::Capture(capture) => Ok(capture),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// Global INPUT-space coordinates — the same space `move_to` / `click`
    /// / `drag` take (see the [`ComputerUseBackend`] trait contract).
    pub fn cursor_position(&self) -> Result<(i32, i32), ComputerUseError> {
        match self.inner.request(BackendRequestKind::CursorPosition)? {
            BackendReply::CursorPosition(pos) => Ok(pos),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    fn unit(&self, kind: BackendRequestKind) -> Result<(), ComputerUseError> {
        match self.inner.request(kind)? {
            BackendReply::Unit => Ok(()),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// Like [`Self::unit`] but over the control lane (bypasses the in-flight
    /// gate; see `BackendInner::request_control`).
    fn unit_control(&self, kind: BackendRequestKind) -> Result<(), ComputerUseError> {
        match self.inner.request_control(kind)? {
            BackendReply::Unit => Ok(()),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    pub fn move_to(&self, x: i32, y: i32) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::MoveTo { x, y })
    }

    pub fn click(&self, button: MouseButton, count: u8) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::Click { button, count })
    }

    pub fn mouse_down(&self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::MouseDown { button })
    }

    pub fn mouse_up(&self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::MouseUp { button })
    }

    pub fn drag(&self, from: (i32, i32), to: (i32, i32)) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::Drag { from, to })
    }

    pub fn scroll(&self, direction: ScrollDirection, clicks: u32) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::Scroll { direction, clicks })
    }

    pub fn type_text(&self, text: &str) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::TypeText {
            text: text.to_string(),
        })
    }

    pub fn key_chord(&self, keys: &[Key]) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::KeyChord {
            keys: keys.to_vec(),
        })
    }

    pub fn hold_key(&self, keys: &[Key], ms: u64) -> Result<(), ComputerUseError> {
        self.unit(BackendRequestKind::HoldKey {
            keys: keys.to_vec(),
            ms,
        })
    }

    pub fn ui_tree(&self, opts: UiTreeOptions) -> Result<String, ComputerUseError> {
        match self.inner.request(BackendRequestKind::UiTree { opts })? {
            BackendReply::Tree(tree) => Ok(tree),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// Coordinates are in input coordinate space.
    pub fn element_at_point(
        &self,
        x: i32,
        y: i32,
    ) -> Result<Option<ElementInfo>, ComputerUseError> {
        match self
            .inner
            .request(BackendRequestKind::ElementAtPoint { x, y })?
        {
            BackendReply::Element(element) => Ok(element),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// The element currently holding keyboard focus. Err = backend unsupported/query failed
    /// (tool layer is best-effort: when screening is unavailable the action proceeds, and
    /// only a positive hit requires confirmation).
    pub fn focused_element(&self) -> Result<Option<ElementInfo>, ComputerUseError> {
        match self.inner.request(BackendRequestKind::FocusedElement)? {
            BackendReply::Element(element) => Ok(element),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// Close the persistent OS-level authorization held by this session's backend (see the
    /// trait method of the same name). Blocks until the worker answers (it may queue behind
    /// an in-flight action); UI callers should trigger it on a detached thread via
    /// [`BackendRegistry`] and not block the event loop.
    ///
    /// Routed through the control lane (`request_control`), NOT the gated
    /// `request`: revoke/stop can arrive while an action is in flight, and
    /// the old routing rejected the release with "another computer use
    /// request is still in flight", silently leaving the OS-level grant
    /// (Wayland portal session) open. The control request simply queues
    /// behind the in-flight action on the serialized worker channel.
    pub fn release_os_grant(&self) -> Result<(), ComputerUseError> {
        self.unit_control(BackendRequestKind::ReleaseOsGrant)
    }

    /// ENQUEUE the emergency cleanup's control requests (release the three
    /// mouse buttons one by one — the same sequence
    /// [`Self::emergency_mouse_up`] sends — then close the persistent
    /// OS-level grant) on the CALLER's thread and return their pending
    /// replies; the caller detaches the reply waits. See
    /// [`spawn_emergency_cleanup`] for why the enqueue must happen at
    /// revoke/stop time instead of on the detached thread (#897 review P2).
    fn enqueue_emergency_cleanup(&self) -> Result<Vec<PendingEmergencyStep>, ComputerUseError> {
        // r10: one live-cancels guard across all four sends — see
        // `BackendInner::enqueue_emergency_cleanup_locked` for why the
        // per-step `enqueue_control` loop this replaces could spuriously
        // cancel a re-granted session's open that registered between two
        // sweeps.
        self.inner.enqueue_emergency_cleanup_locked()
    }

    /// Non-blocking probe variant of [`Self::enqueue_emergency_cleanup`]:
    /// never waits on the startup state lock (see
    /// [`BackendInner::try_enqueue_emergency_cleanup`] for the three
    /// outcomes and why Stop/revoke must take this path).
    fn try_enqueue_emergency_cleanup(&self) -> EmergencyEnqueue {
        self.inner.try_enqueue_emergency_cleanup()
    }

    /// Launch an application inside the backend's display target. Only
    /// virtual backends implement it (the trait default answers
    /// explicit-unsupported for physical backends — opening apps on the
    /// user's real desktop is out of scope); returns the spawned child's pid.
    pub fn open_app(&self, program: &str, args: &[String]) -> Result<u32, ComputerUseError> {
        match self.inner.request(BackendRequestKind::OpenApp {
            program: program.to_string(),
            args: args.to_vec(),
        })? {
            BackendReply::Pid(pid) => Ok(pid),
            _ => Err(ComputerUseError::failed("unexpected backend reply")),
        }
    }

    /// Drain the backend's accumulated warnings (see the trait method of the
    /// same name): one plain request that runs on the serialized worker, so
    /// it sees exactly the warnings the just-executed action produced (the
    /// worker executes one request at a time). Best-effort by design — a
    /// failed or unexpected reply yields no warnings, never an error.
    ///
    /// A never-started backend answers empty WITHOUT the lazy start: this
    /// drain rides every executed action, and a warning query must not spin
    /// up a whole platform backend as a side effect. (Today the tool layer's
    /// capability check lazy-starts the backend ahead of every action, so
    /// the never-started branch is defense-in-depth for direct handle users
    /// — it stays because a query channel must never be the thing that
    /// starts a backend.)
    ///
    /// Unlike injected work, the drain is NOT stop-cancellable: it is a
    /// side-effect-free query, so it does not register in the stop-sweep
    /// registry and a stop/revoke cannot skip it at dequeue (a skipped drain
    /// would strand the failed action's advisory in the backend, where a
    /// later action's drain would render it on the wrong receipt).
    /// Residual: a worker wedged in a single OS call delays the drain up to
    /// its own BACKEND_CALL_TIMEOUT — a wedge past that budget can still
    /// leave the advisory behind, for the next executed action's drain to
    /// consume (rendered on that action's success receipt, discarded when
    /// that action fails); concurrent with another request's lazy start,
    /// the never-started check waits on the worker-state lock until that
    /// start settles and then answers as a plain request. Same-session
    /// concurrency has its own narrow residual: a
    /// concurrent same-session dispatch can acquire the gate in the
    /// reply-to-drain window and answer this drain empty — the advisory
    /// stays in the backend and the next executed action's drain consumes
    /// it on the same render-or-discard terms
    /// (the physical input lock only serializes Input-class actions against
    /// physical targets, so an Observe action or any virtual-target action
    /// can enter that window). Sequential dispatch (the norm) never sees
    /// this; the misdelivered payload is one self-healing advisory, never an
    /// action result.
    pub fn take_warnings(&self) -> Vec<String> {
        if self.is_never_started() {
            return Vec::new();
        }
        match self.inner.request(BackendRequestKind::TakeWarnings) {
            Ok(BackendReply::Warnings(warnings)) => warnings,
            _ => Vec::new(),
        }
    }

    /// Best-effort physical button release through the control lane
    /// (bypasses the in-flight gate, queues behind any in-flight action).
    /// Emergency cleanup for sessions that may die mid-drag: a model that
    /// pressed a button and was stopped/revoked/dropped must not leave the
    /// user's machine in button-held state.
    ///
    /// Latency bound: the three button releases are three independent
    /// control-lane requests, each with its own BACKEND_CALL_TIMEOUT (700s)
    /// budget, so when each one queues behind a wedged worker and then
    /// waits out its full budget the worst case is ~35 minutes; with a
    /// healthy worker the whole call is sub-second.
    pub fn emergency_mouse_up(&self) -> Result<(), ComputerUseError> {
        // Release the three buttons one by one (synthetic presses of the
        // right/middle buttons also strand on stop/drop — previously only the
        // left button was released). For unpressed buttons this is harmless
        // on the physical and Linux/Windows stacks (a no-op up), and on the
        // macOS stack posts one unsolicited up to the resolved target —
        // apps ignore an up for a button they do not hold; better one
        // release too many than a stuck button.
        let mut first_err = None;
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            if let Err(error) = self.unit_control(BackendRequestKind::MouseUp { button }) {
                if first_err.is_none() {
                    first_err = Some(error);
                }
            }
        }
        match first_err {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Whether the backend has never been started: the state machine is
    /// still `Pending`, so the factory never ran, no worker thread exists,
    /// and no request was ever sent — nothing was injected (no button can
    /// be held) and no persistent OS grant was ever obtained. Cheap: one
    /// state-mutex lock, no backend construction. Used by
    /// [`spawn_emergency_cleanup`]'s fast path.
    fn is_never_started(&self) -> bool {
        matches!(&*self.inner.state.lock(), WorkerState::Pending(_))
    }

    /// Sets the cancel flag of every registered action request without any
    /// backend contact (worker-free: it never sends a control request, so it
    /// can never trigger a lazy start). Used by [`spawn_emergency_cleanup`] so a
    /// request queued behind a still-running lazy start is latched *before*
    /// the Pending fast-path check skips the control-request sweep.
    fn cancel_all_registered_flags(&self) {
        drop(self.inner.cancel_live_requests());
    }
}

/// Session → backend-handle registry. Registered when a tool is constructed, unregistered on
/// drop; on revoke/stop/master-switch off the command layer triggers `release_os_grant` for
/// the corresponding session (after the user "stops control", the OS-level portal grant must
/// terminate with it instead of living until process exit).
#[derive(Default)]
pub struct BackendRegistry {
    handles: Mutex<HashMap<String, BackendHandle>>,
}

impl BackendRegistry {
    /// Register the session handle at tool construction (a duplicate registration for the
    /// same session keeps the newest).
    pub fn insert(&self, session_id: &str, handle: BackendHandle) {
        self.handles.lock().insert(session_id.to_string(), handle);
    }

    // Both release paths funnel into [`spawn_emergency_cleanup`] (physical button
    // up, then OS-grant close). A bare remove with no cleanup was removed on
    // purpose: an unregister-only path would let a dying session skip the
    // button/grant cleanup while still looking successful.

    /// Emergency cleanup for one session (per-session revoke): unpress the
    /// physical left button (a model that pressed and died must not leave
    /// the machine in button-held drag state), then close the persistent
    /// OS-level grant. Both ride the control lane, so they are NOT rejected
    /// while an action is in flight — they queue behind it on the
    /// serialized worker channel and run once it resolves; the requests
    /// are ENQUEUED here, before this call returns, and only the reply
    /// waits run detached (see [`spawn_emergency_cleanup`] — the queue
    /// position binds the cleanup to the grant being revoked). Errors are
    /// only logged: the worst case (a leaked grant or a held button) must
    /// never panic or block the caller.
    ///
    /// Known trade-off (acknowledged rather than gated): the
    /// synthetic mouse-up is machine-global and the control lane does not
    /// hold the physical-input lock, so session B's cleanup releases the
    /// button even while session A (or the user) is mid-drag. Tracking
    /// per-session pressed state to gate this was rejected: the cleanup
    /// exists precisely because state may be inconsistent, and a wrong
    /// "we never pressed" bookkeeping would strand a real held button —
    /// the worse failure. The tool-layer fallback (tool.rs) releases only
    /// what the tool itself pressed; this path is the safety net.
    ///
    /// The registration is KEPT: cleanup is idempotent (the OS-grant close
    /// is take()-based inside the backend, and a mouse-up on an unpressed
    /// button is a no-op on the physical and Linux/Windows stacks — the
    /// macOS stack posts one unsolicited up, same as the release path
    /// above), and a session re-granted after this revoke must
    /// stay reachable for a later global stop
    /// ([`Self::emergency_release_all`]). Live tools leave the registry via
    /// [`Self::release_and_unregister`] on Drop.
    pub fn emergency_release(&self, session_id: &str) {
        let Some(handle) = self.handles.lock().get(session_id).cloned() else {
            return;
        };
        spawn_emergency_cleanup(handle);
    }

    /// [`Self::emergency_release`]'s cleanup plus synchronous
    /// unregistration: the registry entry is removed first, then the same
    /// cleanup runs on a detached thread. Used by tool Drop so a dropped
    /// tool cannot leave its worker pinned in the registry.
    ///
    /// Identity-checked: the entry is removed only when it still holds *this*
    /// tool's handle (Arc identity). Same-session factory re-invocation can
    /// let a new tool register before the old one drops; a blind remove-by-id
    /// would unregister the NEW tool, and its own Drop would then early-return,
    /// skipping the button/portal cleanup entirely.
    pub fn release_and_unregister(&self, session_id: &str, handle: &BackendHandle) {
        // Identity check and remove/reinsert happen under ONE lock
        // acquisition: the previous remove-then-
        // reinsert left a window where the successor tool's own Drop could
        // find the map empty and early-return — skipping its emergency
        // cleanup — while the late reinsert afterwards pinned its handle as
        // a ghost registry entry no Drop would ever remove. BOTH arms
        // schedule an emergency cleanup — the matched entry is this tool's
        // own handle, the mismatched one is the stale clone.
        let cleanup = {
            let mut handles = self.handles.lock();
            match handles.remove(session_id) {
                Some(stored) if Arc::ptr_eq(&stored.inner, &handle.inner) => Some(stored),
                // The entry was already replaced by a new tool of the same session: restore
                // it and clean up only our own handle.
                other => {
                    if let Some(stored) = other {
                        handles.insert(session_id.to_string(), stored);
                    }
                    Some(handle.clone())
                }
            }
        };
        if let Some(target) = cleanup {
            spawn_emergency_cleanup(target);
        }
    }

    /// [`Self::emergency_release`] for every registered session (stop /
    /// master-switch off). Registrations are kept: live tools unregister via
    /// their own Drop, and a session that is re-granted later must still be
    /// reachable for a subsequent global stop.
    pub fn emergency_release_all(&self) {
        let handles: Vec<BackendHandle> = self.handles.lock().values().cloned().collect();
        for handle in handles {
            spawn_emergency_cleanup(handle);
        }
    }

    /// [`Self::emergency_release_all`] plus a bounded, completion-driven
    /// wait: returns when every spawned cleanup has finished or `grace`
    /// has elapsed, whichever comes first. The app-exit harvest uses this
    /// so the release grace tracks actual completion instead of a flat
    /// sleep — healthy sub-second releases return early, a wedged cleanup
    /// gives up at the grace (R13: the flat 2 s sleep parked the caller
    /// for the full budget even when every release finished in
    /// milliseconds).
    pub fn emergency_release_all_and_wait(&self, grace: std::time::Duration) {
        let handles: Vec<BackendHandle> = self.handles.lock().values().cloned().collect();
        if handles.is_empty() {
            return;
        }
        let count = handles.len();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        for handle in handles {
            let tx = done_tx.clone();
            spawn_emergency_cleanup_with_done(handle, move || {
                let _ = tx.send(());
            });
        }
        drop(done_tx);
        // Wait exactly `count` completions within the total grace: each
        // recv_timeout gets only the REMAINING budget, so one wedged
        // cleanup cannot extend the wait past the caller's bound.
        let started = std::time::Instant::now();
        for _ in 0..count {
            let left = grace.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            match done_rx.recv_timeout(left) {
                Ok(()) => {}
                Err(_) => break,
            }
        }
    }

    /// Whether any session currently has a registered backend. The app-exit
    /// harvest gates its synthetic-press release grace on this (R11):
    /// `ComputerUseShared` is managed unconditionally, so an ungated 2 s
    /// exit sleep taxed every quit and restart of the app — including
    /// users who never enabled computer use — with zero sessions live.
    pub fn has_live_sessions(&self) -> bool {
        !self.handles.lock().is_empty()
    }

    /// The currently registered handle for the same session, if any. tool Drop uses it to
    /// decide whether it is still the session's active tool: when a
    /// same-session factory re-enters, a late old tool's Drop must not revoke the session
    /// grant the new tool just obtained — the registry-side identity check must extend to
    /// the guard-side consent revocation.
    pub fn registered_handle(&self, session_id: &str) -> Option<BackendHandle> {
        self.handles.lock().get(session_id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, session_id: &str) -> bool {
        self.handles.lock().contains_key(session_id)
    }
}

/// One enqueued emergency-cleanup control request, kept for the detached
/// reply waiter: which step it is (for honest failure logs), its reply
/// channel, and its cancel flag (set on timeout so a recovered worker
/// skips it — the same contract `request_inner`'s timeout arm implements).
type PendingEmergencyStep = (
    EmergencyCleanupStep,
    std::sync::mpsc::Receiver<BackendResult>,
    Arc<AtomicBool>,
);

/// Outcome of the synchronous enqueue probe (see
/// [`BackendInner::try_enqueue_emergency_cleanup`]).
enum EmergencyEnqueue {
    /// The backend was never started; there is nothing to clean up.
    NeverStarted,
    /// The state mutex is busy (a lazy start or teardown is in flight) or
    /// the state machine is not Running: run the blocking cleanup on a
    /// detached thread instead of the caller.
    Deferred,
    /// Both control requests are enqueued on the caller's thread; only the
    /// reply waits remain.
    Enqueued(Vec<PendingEmergencyStep>),
}

/// The two control requests of one emergency cleanup, in execution order.
enum EmergencyCleanupStep {
    MouseUp,
    ReleaseOsGrant,
}

impl EmergencyCleanupStep {
    fn as_str(&self) -> &'static str {
        match self {
            Self::MouseUp => "mouse_up",
            Self::ReleaseOsGrant => "release_os_grant",
        }
    }
}

/// Emergency cleanup for one handle, in the fixed order: cancel every
/// registered action request, then unpress the physical left button, then
/// close the persistent OS-level grant. Errors are only logged with the
/// existing `eprintln!` convention.
///
/// Two ordering contracts meet here, one per review round:
///
/// (#897 review P2: a late cleanup could terminate apps opened under a NEW
/// grant) When the backend is RUNNING, the sweep and both control-request
/// enqueues happen synchronously on the caller's thread and only the reply
/// waits stay detached. Queue position binds the cleanup to the grant
/// being revoked: the serialized worker executes the enqueued release
/// before anything a later re-grant of the same session can enqueue, so
/// `release_os_grant`'s wind-down take() still sees only the revoked
/// grant's apps. The original bare-spawn shape enqueued from the detached
/// thread, so a scheduler delay could line its requests up behind a
/// re-granted session's open — and the late release would take (and
/// terminate) apps the NEW grant had opened.
///
/// (#897 review P2 round 2: the prelude must not wait on the startup lock)
/// The synchronous prelude is strictly non-blocking: the state mutex is
/// only ever taken with `try_lock` (`ensure_sender` holds it across the
/// whole factory startup, up to BACKEND_CALL_TIMEOUT, so a blocking lock
/// here would stall Stop/revoke — previously the detached thread absorbed
/// that wait). When the probe cannot classify the backend (guard busy, or
/// `StartFailed`/`Shutdown`), the whole blocking cleanup falls back to a
/// detached thread — a busy guard means a start or teardown is in flight,
/// so that backend cannot hold recorded open apps and the queue-position
/// binding is not needed; a Pending backend is skipped without ever
/// running the factory.
///
/// The flag sweep comes first and is worker-free (it only flips the
/// registered `AtomicBool`s, never touching the backend): a request whose
/// lazy start is still running has its flag registered already
/// (`request_inner` registers before `ensure_sender`), and the worker's
/// dequeue-skip then rejects it once the startup completes. Round-17
/// finding: with the sweep only reachable through the control request, a
/// stop landing inside the first request's startup window escaped both
/// cancel mechanisms and the injection landed after the stop returned.
fn spawn_emergency_cleanup(handle: BackendHandle) {
    spawn_emergency_cleanup_with_done(handle, || {});
}

/// [`spawn_emergency_cleanup`] with a completion callback (the app-exit
/// harvest's done signal). `done` runs once the replies resolved — or
/// immediately when there is nothing to enqueue.
///
/// r10: `done` is carried by [`DoneOnceGuard`] and both detached waiters
/// spawn via `thread::Builder` (whose `spawn` REPORTS failure instead of
/// panicking like `thread::spawn`). A spawn failure (thread exhaustion /
/// OOM) drops the closure with the guard inside, whose `Drop` fires
/// `done` and whose arm releases the reservation — the old bare
/// `thread::spawn` panicked AFTER the reservation was armed, wedging the
/// handle (every later `open_app` of it parks until its 700 s budget)
/// and aborting the caller's cleanup chain mid-loop.
fn spawn_emergency_cleanup_with_done(handle: BackendHandle, done: impl FnOnce() + Send + 'static) {
    handle.cancel_all_registered_flags();
    // (#897 review P2 round 3) Arm the reservation BEFORE the probe: the
    // state mutex can be busy for ordinary requests too (ensure_sender
    // clones the sender under it for every action), so a busy probe does
    // NOT imply no recorded apps — the reservation, not the queue position,
    // carries the ordering into the Deferred arm. Every arm below releases
    // exactly its own count when its cleanup requests are enqueued (or it
    // decides there is nothing to enqueue), bounding the worker's OpenApp
    // parking loop; the release that reaches zero also wakes an idle
    // worker so parked opens drain without waiting for other traffic.
    handle.inner.acquire_cleanup_reservation();
    let mut done = DoneOnceGuard::new(done);
    match handle.try_enqueue_emergency_cleanup() {
        EmergencyEnqueue::NeverStarted => {
            handle.inner.release_cleanup_reservation();
            done.fire();
        }
        EmergencyEnqueue::Enqueued(steps) => {
            // (r9 MAJOR) The reservation releases only AFTER the replies
            // resolve, no longer at enqueue time. The loop-top drain runs
            // whenever the count hits zero, so a release that landed while
            // the worker was still mid-way through the queued control
            // requests let a parked post-revoke open EXECUTE before the
            // queued-but-unconsumed `ReleaseOsGrant` was dequeued — the
            // stale grant's wind-down take() then terminated an app the
            // NEW grant had opened, the exact ordering the queue-position
            // binding was built to forbid. Holding the count through the
            // reply waits makes the invariant structural: the count stays
            // above zero until the worker has answered `ReleaseOsGrant`,
            // so no parked open can resume ahead of it in any interleaving.
            // Parked opens now wait out the cleanup's own execution (four
            // fast serialized ops in the healthy case; the parked caller's
            // own budget timeout still bounds the pathological one, and a
            // stop-swept open skips at dequeue either way). One residual
            // the waiter shares with the thread-spawn-failure arm below:
            // each step's wait gives up after BACKEND_CALL_TIMEOUT, so a
            // worker wedged inside ONE OS call for longer than the whole
            // four-step budget lets the reservation lapse while the
            // queued `ReleaseOsGrant` is still unconsumed — a parked open
            // that resumes mid-wedge can then dequeue ahead of the stale
            // release, whose take() would terminate the NEW grant's app
            // the moment it launches. The slip is fail-closed (nothing
            // keeps running undisclosed), needs a single wedged call
            // exceeding the full sequence budget plus a mid-wedge
            // re-grant, and holding the reservation past the timeout
            // unboundedly would strand this handle's opens in the same
            // wedge — recorded as a follow-up, not silently accepted.
            let inner = Arc::clone(&handle.inner);
            let spawned = std::thread::Builder::new().spawn(move || {
                await_emergency_steps(steps);
                handle.inner.release_cleanup_reservation();
                done.fire();
            });
            if let Err(error) = spawned {
                // Thread exhaustion / OOM: the closure — with the done
                // guard inside — was dropped, so `done` already fired.
                // Nothing awaits the queued steps' replies now, but the
                // worker answers every dequeued request regardless and a
                // dropped reply sender resolves as Disconnected. Release
                // the reservation rather than park this handle's opens
                // forever: with no waiter, nobody would ever release it.
                // This reopens the r9 ordering window (a parked open may
                // resume before the queued `ReleaseOsGrant` is answered)
                // in a process that cannot even spawn a thread — a
                // permanently wedged handle is the worse outcome, and the
                // kill-on-close job still ends the recorded apps at
                // session teardown.
                eprintln!("[computer_use] emergency cleanup waiter spawn failed: {error}");
                inner.release_cleanup_reservation();
            }
        }
        EmergencyEnqueue::Deferred => {
            // The state mutex is busy (an action or a startup holds it) or
            // the state machine already left Running: the whole blocking
            // cleanup — enqueue through the blocking `ensure_sender` and
            // the reply waits — runs on a detached thread, exactly where
            // the pre-binding shape absorbed these waits. Ordering across
            // the busy window is carried by the reservation set above: the
            // worker parks any OpenApp enqueued until this fallback's
            // requests have been enqueued AND answered (same r9 release
            // discipline as the Enqueued arm — a release at enqueue time
            // alone does not order against the still-queued requests).
            let inner = Arc::clone(&handle.inner);
            let spawned = std::thread::Builder::new().spawn(move || {
                let enqueued = handle.enqueue_emergency_cleanup();
                match enqueued {
                    Ok(steps) => {
                        await_emergency_steps(steps);
                        handle.inner.release_cleanup_reservation();
                    }
                    Err(error) => {
                        // Nothing was enqueued, so there is no ordering
                        // to carry — release immediately so parked
                        // opens drain.
                        eprintln!("[computer_use] emergency cleanup enqueue failed: {error}");
                        handle.inner.release_cleanup_reservation();
                    }
                }
                done.fire();
            });
            if let Err(error) = spawned {
                // The enqueue lived inside the dropped closure: no cleanup
                // request was sent, so the recorded apps are not wound
                // down on this path — the kill-on-close job and the
                // session-end Drop remain the backstops. Release so parked
                // opens drain; `done` fired via the dropped guard.
                eprintln!("[computer_use] emergency cleanup thread spawn failed: {error}");
                inner.release_cleanup_reservation();
            }
        }
    }
}

/// Fire-once wrapper that fires on drop: the detached cleanup waiter owns
/// it, so a thread-spawn failure (which drops the closure unrun) still
/// signals the app-exit harvest instead of silently consuming one of its
/// completions (r10).
struct DoneOnceGuard {
    done: Option<Box<dyn FnOnce() + Send>>,
}

impl DoneOnceGuard {
    fn new(done: impl FnOnce() + Send + 'static) -> Self {
        Self {
            done: Some(Box::new(done)),
        }
    }

    fn fire(&mut self) {
        if let Some(done) = self.done.take() {
            done();
        }
    }
}

impl Drop for DoneOnceGuard {
    fn drop(&mut self) {
        self.fire();
    }
}

/// Await the pending emergency steps on whichever thread called this
/// (detached in both dispatch arms), with `request_inner`'s timeout and
/// disconnect semantics and the same logging convention.
fn await_emergency_steps(steps: Vec<PendingEmergencyStep>) {
    for (step, reply, cancelled) in steps {
        let name = step.as_str();
        match reply.recv_timeout(BACKEND_CALL_TIMEOUT) {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => eprintln!("[computer_use] emergency {name} failed: {error}"),
            Err(RecvTimeoutError::Timeout) => {
                cancelled.store(true, Ordering::SeqCst);
                eprintln!(
                    "[computer_use] emergency {name} timed out; it may still execute or has partially executed"
                );
            }
            Err(RecvTimeoutError::Disconnected) => {
                cancelled.store(true, Ordering::SeqCst);
                eprintln!(
                    "[computer_use] emergency {name} lost: the backend thread is not running"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::DisplayTarget;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct MockBackend {
        clicks: usize,
        ups: usize,
    }

    impl ComputerUseBackend for MockBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "mock".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((10, 20))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            self.clicks += 1;
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            self.ups += 1;
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported("ui_tree", "mock has no tree"))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }
    }

    /// MockBackend with a warnings pocket: drives the take_warnings channel
    /// tests (round-trip, clear-on-drain, never-started fast path).
    struct WarningBackend {
        warnings: Vec<String>,
    }

    impl ComputerUseBackend for WarningBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "warnings-mock".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((10, 20))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported("ui_tree", "mock has no tree"))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }

        fn take_warnings(&mut self) -> Vec<String> {
            std::mem::take(&mut self.warnings)
        }
    }

    #[test]
    fn handle_round_trips_typed_requests_on_worker_thread() {
        let constructed_on_worker = Arc::new(AtomicBool::new(false));
        let main_thread = std::thread::current().id();
        let flag = Arc::clone(&constructed_on_worker);
        let handle = BackendHandle::lazy(move || {
            if std::thread::current().id() != main_thread {
                flag.store(true, Ordering::SeqCst);
            }
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }))
        });
        let caps = handle.capabilities();
        assert!(caps.as_ref().is_ok_and(|c| c.screenshot));
        assert!(constructed_on_worker.load(Ordering::SeqCst));
        assert_eq!(handle.cursor_position().ok(), Some((10, 20)));
        assert!(handle.click(MouseButton::Left, 1).is_ok());
        let capture = handle.capture();
        assert!(capture.as_ref().is_ok_and(|c| c.width == 4));
        let tree = handle.ui_tree(UiTreeOptions::default());
        assert!(
            tree.as_ref()
                .is_err_and(|e| e.to_string().contains("unsupported"))
        );
    }

    #[test]
    fn factory_failure_is_sticky_and_reports_error() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let handle = BackendHandle::lazy(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Err::<Box<dyn ComputerUseBackend>, _>(ComputerUseError::unavailable(
                "no screen recording permission",
            ))
        });
        assert!(handle.capture().is_err());
        assert!(handle.capture().is_err());
        // The second request does not rebuild the thread (sticky failure).
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn take_warnings_round_trips_through_the_worker_and_clears() {
        let handle = BackendHandle::lazy(|| {
            Ok(Box::new(WarningBackend {
                warnings: vec![
                    "w1: the keyboard target is a packaged app".to_string(),
                    "w2: the follow-up advisory".to_string(),
                ],
            }) as Box<dyn ComputerUseBackend>)
        });
        // The tool layer lazy-starts the backend (the capability check runs
        // ahead of every action), so a live drain always rides a started
        // worker — start it here the same way before draining.
        assert!(handle.capabilities().is_ok());
        // The worker executes one request at a time, so the drain observes
        // exactly the backend's accumulated vector.
        assert_eq!(
            handle.take_warnings(),
            vec![
                "w1: the keyboard target is a packaged app".to_string(),
                "w2: the follow-up advisory".to_string(),
            ]
        );
        // The drain clears: a second query must not re-render a stale
        // advisory.
        assert!(handle.take_warnings().is_empty());
    }

    #[test]
    fn take_warnings_on_a_never_started_backend_answers_empty_without_lazy_start() {
        let started = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&started);
        let handle = BackendHandle::lazy(move || {
            flag.store(true, Ordering::SeqCst);
            Ok(Box::new(WarningBackend {
                warnings: Vec::new(),
            }) as Box<dyn ComputerUseBackend>)
        });
        // Pending state: the query must answer WITHOUT spinning up the
        // platform backend — a warning query must never be the thing that
        // starts one.
        assert!(handle.take_warnings().is_empty());
        assert!(!started.load(Ordering::SeqCst));
        // Sanity: a real request does start it, and the flag flips.
        assert!(handle.capabilities().is_ok());
        assert!(started.load(Ordering::SeqCst));
    }

    /// The take_warnings drain is deliberately NOT registered in the
    /// stop/revoke sweep (it is a side-effect-free query; a sweep-latched
    /// drain is skipped at dequeue and strands the failed action's advisory
    /// onto the NEXT action's receipt — the exact misattribution this
    /// channel exists to prevent). The exemption has no runtime seam a CI
    /// leg could exercise (a stop landing between an action and its drain is
    /// not deterministically reproducible here), so it is source-counted
    /// like the other stay-wired pins: removing the exemption — re-folding
    /// the drain into `register_cancel` — silently reopens the race.
    #[test]
    fn take_warnings_stays_out_of_the_stop_sweep_registry() {
        let src = include_str!("backend.rs");
        let production = &src[..src.find("mod tests {").expect("tests module marker")];
        assert_eq!(
            production
                .matches("if !matches!(kind, BackendRequestKind::TakeWarnings)")
                .count(),
            1,
            "the request path must keep exempting TakeWarnings from \
             register_cancel — registering the drain lets a stop/revoke \
             sweep latch its flag, and the dequeue skip then strands the \
             failed action's advisory onto the next action's receipt"
        );
    }

    #[test]
    fn drop_shuts_worker_thread_down() {
        let dropped = Arc::new(AtomicBool::new(false));
        struct TrackDrop(Arc<AtomicBool>);
        impl Drop for TrackDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        struct DroppingBackend(TrackDrop);
        impl ComputerUseBackend for DroppingBackend {
            fn capabilities(&self) -> Capabilities {
                Capabilities {
                    screenshot: false,
                    input: false,
                    ui_tree: false,
                    notes: String::new(),
                    target: DisplayTarget::Physical,
                    target_note: String::new(),
                }
            }
            fn capture(&mut self) -> Result<Capture, ComputerUseError> {
                Err(ComputerUseError::unsupported("screenshot", "mock"))
            }
            fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
                Err(ComputerUseError::unsupported("cursor_position", "mock"))
            }
            fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn click(&mut self, _b: MouseButton, _c: u8) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn mouse_down(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn mouse_up(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn drag(&mut self, _f: (i32, i32), _t: (i32, i32)) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn scroll(&mut self, _d: ScrollDirection, _c: u32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn type_text(&mut self, _t: &str) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn key_chord(&mut self, _k: &[Key]) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn hold_key(&mut self, _k: &[Key], _m: u64) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("input", "mock"))
            }
            fn ui_tree(&mut self, _o: &UiTreeOptions) -> Result<String, ComputerUseError> {
                Err(ComputerUseError::unsupported("ui_tree", "mock"))
            }
            fn element_at_point(
                &mut self,
                _x: i32,
                _y: i32,
            ) -> Result<Option<ElementInfo>, ComputerUseError> {
                Err(ComputerUseError::unsupported("ui_tree", "mock"))
            }
        }
        let flag = Arc::clone(&dropped);
        {
            let handle = BackendHandle::lazy(move || {
                Ok(Box::new(DroppingBackend(TrackDrop(flag))) as Box<dyn ComputerUseBackend>)
            });
            assert!(handle.capabilities().is_ok());
        }
        // After the Drop, the worker thread receives Shutdown and drops the backend object.
        // Under the detach semantics (when the worker is wedged, join would pin the
        // cleanup thread forever) the teardown completes asynchronously —
        // wait with a bound instead of asserting immediately.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !dropped.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "worker backend was not dropped after the handle was dropped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Regression: the worker hands the cancel flag to the backend
    /// before dispatching the request and clears it afterwards — only then can multi-event
    /// injection (type) check the flag between events and stop injecting; the flag must be
    /// reset after dispatch ends so a stale flag does not affect later requests.
    #[test]
    fn cancel_flag_reaches_the_backend_during_dispatch_only() {
        use std::sync::Mutex;
        // Record every set_cancel_flag argument (set before dispatch, cleared after).
        let seen: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        struct FlagRecordingBackend {
            seen: Arc<Mutex<Vec<bool>>>,
        }
        impl ComputerUseBackend for FlagRecordingBackend {
            fn capabilities(&self) -> Capabilities {
                Capabilities {
                    screenshot: false,
                    input: true,
                    ui_tree: false,
                    notes: "test".to_string(),
                    target: DisplayTarget::Physical,
                    target_note: String::new(),
                }
            }
            fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) {
                self.seen.lock().unwrap().push(flag.is_some());
            }
            fn capture(&mut self) -> Result<Capture, ComputerUseError> {
                Err(ComputerUseError::unsupported("capture", "test"))
            }
            fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
                Err(ComputerUseError::unsupported("cursor_position", "test"))
            }
            fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("move_to", "test"))
            }
            fn click(&mut self, _b: MouseButton, _c: u8) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("click", "test"))
            }
            fn mouse_down(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("mouse_down", "test"))
            }
            fn mouse_up(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("mouse_up", "test"))
            }
            fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("drag", "test"))
            }
            fn scroll(&mut self, _d: ScrollDirection, _c: u32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("scroll", "test"))
            }
            fn type_text(&mut self, _t: &str) -> Result<(), ComputerUseError> {
                Ok(())
            }
            fn key_chord(&mut self, _k: &[Key]) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("key_chord", "test"))
            }
            fn hold_key(&mut self, _k: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("hold_key", "test"))
            }
            fn ui_tree(&mut self, _o: &UiTreeOptions) -> Result<String, ComputerUseError> {
                Err(ComputerUseError::unsupported("ui_tree", "test"))
            }
            fn element_at_point(
                &mut self,
                _x: i32,
                _y: i32,
            ) -> Result<Option<ElementInfo>, ComputerUseError> {
                Err(ComputerUseError::unsupported("element_at_point", "test"))
            }
        }
        let (req_tx, req_rx) = channel::<BackendRequest>();
        let (startup_tx, startup_rx) = channel::<Result<(), ComputerUseError>>();
        let seen_for_worker = Arc::clone(&seen);
        let factory: BackendFactory = Box::new(move || {
            Ok(Box::new(FlagRecordingBackend {
                seen: seen_for_worker,
            }) as Box<dyn ComputerUseBackend>)
        });
        let worker = std::thread::spawn(move || {
            worker_loop(factory, req_rx, startup_tx, Arc::new(AtomicUsize::new(0)))
        });
        assert!(startup_rx.recv().expect("startup channel alive").is_ok());
        for _ in 0..2 {
            let (reply_tx, reply_rx) = channel::<BackendResult>();
            req_tx
                .send(BackendRequest {
                    kind: BackendRequestKind::TypeText { text: "hi".into() },
                    reply: reply_tx,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    control: false,
                })
                .expect("worker alive");
            let _ = reply_rx.recv().expect("worker must reply");
        }
        drop(req_tx);
        worker.join().expect("worker exits when channel closes");
        // Exactly one set plus one clear per dispatch (even though the flag is never set
        // between requests).
        assert_eq!(
            *seen.lock().unwrap(),
            vec![true, false, true, false],
            "cancel flag must be handed to the backend before dispatch and cleared after"
        );
    }

    /// Regression: a request the caller has abandoned (flag set on timeout/
    /// disconnect) is skipped after the worker dequeues it and before execution, replying
    /// with a clear cancellation error — executing it as usual would break cross-session
    /// serialization.
    #[test]
    fn worker_skips_requests_cancelled_before_dequeue() {
        let (req_tx, req_rx) = channel::<BackendRequest>();
        let (startup_tx, startup_rx) = channel::<Result<(), ComputerUseError>>();
        let factory: BackendFactory = Box::new(|| {
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }) as Box<dyn ComputerUseBackend>)
        });
        let worker = std::thread::spawn(move || {
            worker_loop(factory, req_rx, startup_tx, Arc::new(AtomicUsize::new(0)))
        });
        assert!(startup_rx.recv().expect("startup channel alive").is_ok());
        let (reply_tx, reply_rx) = channel::<BackendResult>();
        req_tx
            .send(BackendRequest {
                kind: BackendRequestKind::Capabilities,
                reply: reply_tx,
                cancelled: Arc::new(AtomicBool::new(true)),
                control: false,
            })
            .expect("worker alive");
        let error = reply_rx
            .recv()
            .expect("worker must still answer cancelled requests")
            .err()
            .expect("cancelled request must reply with an error");
        assert!(
            error.to_string().contains("cancelled"),
            "unexpected error: {error}"
        );
        drop(req_tx);
        worker.join().expect("worker exits when channel closes");
    }

    /// Control-lane requests are EXEMPT from the dequeue
    /// skip — a cleanup that timed out behind a wedged worker must run late
    /// when the worker recovers, never be discarded (a discarded emergency
    /// mouse-up strands the held button; a discarded ReleaseOsGrant keeps
    /// the portal authorization alive past the user's Stop).
    #[test]
    fn worker_executes_cancelled_control_requests_late() {
        let (req_tx, req_rx) = channel::<BackendRequest>();
        let (startup_tx, startup_rx) = channel::<Result<(), ComputerUseError>>();
        let factory: BackendFactory = Box::new(|| {
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }) as Box<dyn ComputerUseBackend>)
        });
        let worker = std::thread::spawn(move || {
            worker_loop(factory, req_rx, startup_tx, Arc::new(AtomicUsize::new(0)))
        });
        assert!(startup_rx.recv().expect("startup channel alive").is_ok());
        let (reply_tx, reply_rx) = channel::<BackendResult>();
        req_tx
            .send(BackendRequest {
                kind: BackendRequestKind::MouseUp {
                    button: MouseButton::Left,
                },
                reply: reply_tx,
                // Simulate: the control request waited out the whole call budget behind a
                // wedged worker, and the caller (emergency cleanup) gave up on timeout one
                // step earlier and set the flag.
                cancelled: Arc::new(AtomicBool::new(true)),
                control: true,
            })
            .expect("worker alive");
        reply_rx
            .recv()
            .expect("worker must answer")
            .expect("a cancelled CONTROL request must still execute, not be skipped");
        drop(req_tx);
        worker.join().expect("worker exits when channel closes");
    }

    /// Backend that panics with a sensitive-looking payload only when typing.
    struct PanicOnTypeBackend;

    impl ComputerUseBackend for PanicOnTypeBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "panic-on-type".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((10, 20))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            // A String payload is the production-sensitive case: it is what
            // can embed typed input content, and it is what the default hook
            // would print to stderr before catch_unwind runs.
            let payload = String::from("cu-dispatch-payload-sentinel-do-not-print");
            panic!("{payload}");
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported("ui_tree", "mock has no tree"))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }
    }

    /// Runs the test binary as a child with a hard watchdog: `output()` alone
    /// blocks until exit, so a wedged child would otherwise hang the suite
    /// until the CI job cap. The filtered single-test output is a few
    /// kilobytes, far below the pipe buffer, so not draining while polling
    /// cannot stall the child.
    fn run_isolated_child(
        mut command: std::process::Command,
    ) -> (std::process::ExitStatus, String, String) {
        use std::io::Read;
        use std::time::{Duration, Instant};
        const BUDGET: Duration = Duration::from_secs(60);
        let mut child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("test binary can respawn itself");
        let deadline = Instant::now() + BUDGET;
        let status = loop {
            match child.try_wait().expect("child status pollable") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("isolated child did not exit within {BUDGET:?}");
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let mut stdout = String::new();
        let mut stderr = String::new();
        child
            .stdout
            .take()
            .expect("stdout piped")
            .read_to_string(&mut stdout)
            .expect("stdout readable after exit");
        child
            .stderr
            .take()
            .expect("stderr piped")
            .read_to_string(&mut stderr)
            .expect("stderr readable after exit");
        (status, stdout, stderr)
    }

    /// fork-guard APP pin: a panic raised while dispatching on the named
    /// worker must be redacted by the process hook — the payload must not
    /// reach stderr even though the default hook prints payloads before
    /// catch_unwind runs — while a panic on any other thread still reaches
    /// the previous (default) hook. The hook is process-global state, so the
    /// scenario runs in an isolated child process.
    #[test]
    fn worker_thread_panics_are_redacted_and_other_panics_forwarded() {
        const CHILD: &str = "PINVOU_CU_PANIC_REDACTION_CHILD";
        const PAYLOAD: &str = "cu-dispatch-payload-sentinel-do-not-print";
        const FORWARDED: &str = "cu-unowned-payload-sentinel";
        if std::env::var_os(CHILD).is_some() {
            let (req_tx, req_rx) = channel::<BackendRequest>();
            let (startup_tx, startup_rx) = channel::<Result<(), ComputerUseError>>();
            let factory: BackendFactory =
                Box::new(|| Ok(Box::new(PanicOnTypeBackend) as Box<dyn ComputerUseBackend>));
            // Named exactly like the production spawn: the hook redacts by
            // thread name, so an unnamed test worker would take the forward
            // path and prove nothing.
            let worker = std::thread::Builder::new()
                .name(WORKER_THREAD_NAME.to_string())
                .spawn(move || {
                    worker_loop(factory, req_rx, startup_tx, Arc::new(AtomicUsize::new(0)))
                })
                .expect("worker spawns");
            assert!(startup_rx.recv().expect("startup channel alive").is_ok());
            let (reply_tx, reply_rx) = channel::<BackendResult>();
            req_tx
                .send(BackendRequest {
                    kind: BackendRequestKind::TypeText {
                        text: "should never be typed".into(),
                    },
                    reply: reply_tx,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    control: false,
                })
                .expect("worker alive");
            let error = reply_rx
                .recv()
                .expect("worker must still answer a panicked dispatch")
                .err()
                .expect("panicked dispatch must reply with an error");
            assert!(
                error.to_string().contains("backend panicked"),
                "unexpected error: {error}"
            );
            drop(req_tx);
            worker
                .join()
                .expect("worker survives the caught panic and exits when the channel closes");
            // Control: a panic outside the worker scope must reach the
            // previous (default) hook — redaction must not swallow the
            // process.
            let unowned = std::thread::spawn(|| {
                assert!(std::panic::catch_unwind(|| panic!("{FORWARDED}")).is_err());
            });
            unowned.join().unwrap();
            return;
        }
        let module = module_path!().split_once("::").unwrap().1;
        let filter =
            format!("{module}::worker_thread_panics_are_redacted_and_other_panics_forwarded");
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &filter, "--nocapture"])
            .env(CHILD, "1");
        let (status, stdout, stderr) = run_isolated_child(command);
        assert!(
            status.success(),
            "worker redaction regression failed: {status}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
        );
        assert!(
            stdout.contains("test result: ok. 1 passed"),
            "isolated test matched zero cases\n--- stdout ---\n{stdout}"
        );
        assert!(
            !stderr.contains(PAYLOAD),
            "worker panic payload leaked to stderr — redaction did not run before catch_unwind\n--- stderr ---\n{stderr}"
        );
        assert_eq!(
            stderr.matches("[computer_use] panic at ").count(),
            1,
            "the worker panic must be redacted exactly once\n--- stderr ---\n{stderr}"
        );
        assert!(
            stderr.contains("string panic payload (content withheld)"),
            "the caught-panic summary must keep withholding content\n--- stderr ---\n{stderr}"
        );
        assert!(
            stderr.contains(FORWARDED),
            "a panic outside the worker scope must still reach the default hook\n--- stderr ---\n{stderr}"
        );
    }

    /// Regression: the request channel is unbounded, so with a wedged
    /// worker every new call would occupy a blocking thread for up to
    /// BACKEND_CALL_TIMEOUT — the in-flight flag pins concurrent in-flight
    /// requests to 1.
    #[test]
    fn concurrent_requests_are_rejected_while_one_is_in_flight() {
        let handle = BackendHandle::lazy(|| {
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }) as Box<dyn ComputerUseBackend>)
        });
        // Set the flag directly to simulate "a request already in flight" (the real path
        // acquires/releases it in `request`).
        handle.inner.in_flight.store(true, Ordering::SeqCst);
        let error = handle
            .capabilities()
            .err()
            .expect("second request must fail fast, not queue");
        assert!(
            error.to_string().contains("in flight"),
            "unexpected error: {error}"
        );
        handle.inner.in_flight.store(false, Ordering::SeqCst);
        assert!(handle.capabilities().is_ok(), "flag must be released");
    }

    /// Round-17 pin: a stop landing while the FIRST request's lazy start is
    /// still running must reject that request. The action request registers
    /// its cancel flag before `ensure_sender`, and the cleanup's flag sweep
    /// runs before the Pending fast path — so once the startup completes,
    /// the worker's dequeue-skip rejects the request instead of executing
    /// it after the stop returned (previously that window was covered by
    /// neither mechanism).
    #[test]
    fn stop_during_the_first_lazy_start_cancels_the_queued_request() {
        let (release_tx, release_rx) = channel::<()>();
        let factory_runs = Arc::new(AtomicUsize::new(0));
        let factory_runs_writer = Arc::clone(&factory_runs);
        let handle = Arc::new(BackendHandle::lazy(move || {
            factory_runs_writer.fetch_add(1, Ordering::SeqCst);
            // Hold the startup open until the test has raced the stop in.
            let _ = release_rx.recv();
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }) as Box<dyn ComputerUseBackend>)
        }));
        let requester_handle = Arc::clone(&handle);
        let requester = std::thread::spawn(move || requester_handle.capabilities());

        // Wait until the factory (the lazy start) is actually running, then
        // race the stop in: latch the registered flag first (worker-free —
        // `cancel_all_registered_flags` never touches the state mutex, which
        // `ensure_sender` holds for the whole startup), then release the
        // startup. Asserting `is_never_started` here would deadlock on that
        // same state mutex — in production `emergency_cleanup` runs on a
        // detached thread, where the block is benign.
        while factory_runs.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        handle.cancel_all_registered_flags();
        release_tx.send(()).expect("factory released");

        // The startup completes; the queued request must be rejected at
        // dequeue, not executed.
        let error = requester
            .join()
            .expect("requester thread alive")
            .err()
            .expect("the stop must cancel the request queued during startup");
        assert!(
            error.to_string().contains("cancelled"),
            "unexpected error: {error}"
        );
        assert_eq!(
            factory_runs.load(Ordering::SeqCst),
            1,
            "the factory ran exactly once"
        );
    }

    /// Shared probe state for the control-lane tests: records emergency
    /// surfaces and can stall one method to simulate a long in-flight
    /// action (e.g. the 120s Wayland auth dialog).
    #[derive(Default)]
    struct ProbeState {
        stall: Option<Duration>,
        captures: u64,
        clicks: u64,
        mouse_ups: Vec<MouseButton>,
        releases: u64,
    }

    struct ControlProbeBackend {
        state: Arc<Mutex<ProbeState>>,
    }

    impl ComputerUseBackend for ControlProbeBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "probe".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            let stall = self.state.lock().stall;
            if let Some(delay) = stall {
                std::thread::sleep(delay);
            }
            self.state.lock().captures += 1;
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((0, 0))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            self.state.lock().clicks += 1;
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
            self.state.lock().mouse_ups.push(button);
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported(
                "ui_tree",
                "probe has no tree",
            ))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }

        fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
            self.state.lock().releases += 1;
            Ok(())
        }
    }

    /// Journals the worker's execution order ("up" per button release,
    /// "release", "open <program>") so a test can assert which request the
    /// serialized worker executed first.
    struct OrderProbeBackend {
        state: Arc<Mutex<Vec<String>>>,
    }

    impl ComputerUseBackend for OrderProbeBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "order-probe".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((0, 0))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
            self.state.lock().push(format!("up-{}", button.as_str()));
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported(
                "ui_tree",
                "probe has no tree",
            ))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }

        fn open_app(&mut self, program: &str, _args: &[String]) -> Result<u32, ComputerUseError> {
            self.state.lock().push(format!("open {program}"));
            Ok(4242)
        }

        fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
            self.state.lock().push("release".to_string());
            Ok(())
        }
    }

    /// [`OrderProbeBackend`] whose FIRST left mouse_up blocks the worker
    /// inside the control request until the test opens the gate — the r9
    /// regression needs the fallback's enqueue+release to provably overlap
    /// a mid-flight control request, which instant mock ups cannot force.
    struct BlockingUpProbeBackend {
        state: Arc<Mutex<Vec<String>>>,
        gate: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    }

    impl ComputerUseBackend for BlockingUpProbeBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "blocking-up order-probe".to_string(),
                target: DisplayTarget::Physical,
                target_note: String::new(),
            }
        }

        fn capture(&mut self) -> Result<Capture, ComputerUseError> {
            Ok(Capture {
                rgba: vec![0u8; 4 * 4 * 4],
                width: 4,
                height: 4,
                origin_x: 0,
                origin_y: 0,
                input_scale_x: 1.0,
                input_scale_y: 1.0,
                input_aligned: true,
            })
        }

        fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
            Ok((0, 0))
        }

        fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn click(&mut self, _button: MouseButton, _count: u8) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_down(&mut self, _button: MouseButton) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
            self.state.lock().push(format!("up-{}", button.as_str()));
            if matches!(button, MouseButton::Left) {
                // Block INSIDE the first queued control request: the test
                // opens the gate only after the fallback has enqueued and
                // (under the pre-r9 shape) released the reservation.
                let _ = self.gate.lock().recv();
            }
            Ok(())
        }

        fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn scroll(
            &mut self,
            _direction: ScrollDirection,
            _clicks: u32,
        ) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn key_chord(&mut self, _keys: &[Key]) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn hold_key(&mut self, _keys: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
            Ok(())
        }

        fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
            Err(ComputerUseError::unsupported(
                "ui_tree",
                "probe has no tree",
            ))
        }

        fn element_at_point(
            &mut self,
            _x: i32,
            _y: i32,
        ) -> Result<Option<ElementInfo>, ComputerUseError> {
            Ok(None)
        }

        fn open_app(&mut self, program: &str, _args: &[String]) -> Result<u32, ComputerUseError> {
            self.state.lock().push(format!("open {program}"));
            Ok(4242)
        }

        fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
            self.state.lock().push("release".to_string());
            Ok(())
        }
    }

    /// Spins a slow capture on a helper thread and returns once it provably
    /// holds the in-flight flag. The capture's RESULT is returned by the
    /// thread: a control request racing the registration→dequeue window
    /// legitimately cancels the queued capture, so "completed" and
    /// "cancelled before execution" are both acceptable outcomes — the
    /// invariant under test is that the control request itself is not
    /// rejected by the in-flight gate.
    fn start_in_flight_capture(
        handle: &BackendHandle,
    ) -> std::thread::JoinHandle<Result<(), ComputerUseError>> {
        let worker = {
            let handle = handle.clone();
            std::thread::spawn(move || handle.capture().map(|_| ()))
        };
        // Bounded wait: if the helper thread dies before setting the flag
        // (expect panic), an unbounded yield spin would turn the fast failure into hanging
        // until the test times out.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !handle.inner.in_flight.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "capture never became in-flight; the helper thread likely died"
            );
            std::thread::yield_now();
        }
        worker
    }

    /// Regression (revoke/stop during an in-flight request): the OS-grant
    /// release must go through the control lane instead of being rejected
    /// with "another computer use request is still in flight" — the old
    /// `request` routing silently kept the OS-level portal session alive
    /// whenever the user clicked Stop during a long action.
    #[test]
    fn release_os_grant_succeeds_while_another_request_is_in_flight() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        state.lock().stall = Some(Duration::from_millis(300));
        let state_for_factory = Arc::clone(&state);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(ControlProbeBackend {
                state: state_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        let worker = start_in_flight_capture(&handle);
        let released = handle.release_os_grant();
        assert!(
            released.is_ok(),
            "control lane must bypass the in-flight gate: {released:?}"
        );
        let capture = worker.join().expect("capture thread");
        let state = state.lock();
        assert_eq!(state.releases, 1, "release must reach the backend");
        // Either the capture was dequeued before the control request landed
        // (ran to completion) or the control request cancelled it at dequeue
        // (the round-13 stop-cancels-in-flight semantics). Both are fine;
        // what must never happen is the control request being REJECTED.
        assert!(
            state.captures == 1
                || capture
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("cancelled")),
            "capture must complete or fail as CANCELLED, not with an unrelated error: \
             {capture:?} / {}",
            state.captures
        );
    }

    /// Regression (emergency cleanup during an in-flight request): the
    /// physical left-button release must also ride the control lane and
    /// reach the backend instead of being rejected by the in-flight gate.
    #[test]
    fn emergency_mouse_up_releases_the_left_button_while_in_flight() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        state.lock().stall = Some(Duration::from_millis(300));
        let state_for_factory = Arc::clone(&state);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(ControlProbeBackend {
                state: state_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        let worker = start_in_flight_capture(&handle);
        let result = handle.emergency_mouse_up();
        assert!(
            result.is_ok(),
            "emergency mouse-up must bypass the in-flight gate: {result:?}"
        );
        let capture = worker.join().expect("capture thread");
        let state = state.lock();
        // Same completed-or-cancelled tolerance as the release_os_grant test
        // above: the emergency release cancels a queued capture by design.
        assert!(
            state.captures == 1
                || capture
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("cancelled")),
            "capture must complete or fail as CANCELLED, not with an unrelated error: \
             {capture:?} / {}",
            state.captures
        );
        // Three buttons released one by one (the established contract of emergency_mouse_up,
        // see its docs).
        assert_eq!(
            state.mouse_ups,
            vec![MouseButton::Left, MouseButton::Right, MouseButton::Middle]
        );
    }

    /// Waits until `predicate` observes the emergency cleanup in `state`
    /// (cleanup runs on a detached thread, so it is only observable by
    /// polling); fails the test after ~5s.
    fn wait_for_cleanup(
        state: &Arc<Mutex<ProbeState>>,
        mut predicate: impl FnMut(&ProbeState) -> bool,
    ) {
        for _ in 0..500 {
            if predicate(&state.lock()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("emergency cleanup did not reach the backend in time");
    }

    fn probe_handle(state: &Arc<Mutex<ProbeState>>) -> BackendHandle {
        let state_for_factory = Arc::clone(state);
        BackendHandle::lazy(move || {
            Ok(Box::new(ControlProbeBackend {
                state: state_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        })
    }

    /// Regression (per-session revoke must not orphan the global-stop
    /// teardown): `emergency_release` runs the cleanup (button up + OS-grant
    /// close) but KEEPS the registration, so a later `emergency_release_all`
    /// still reaches a session that was re-granted after the revoke.
    #[test]
    fn emergency_release_keeps_registration_and_cleans_up() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let registry = BackendRegistry::default();
        let handle = probe_handle(&state);
        registry.insert("s-revoke", handle.clone());
        // Start the backend first: a never-started (Pending) handle takes
        // emergency_cleanup's fast path and would skip the cleanup entirely.
        assert!(handle.capabilities().is_ok());

        registry.emergency_release("s-revoke");
        assert!(
            registry.contains("s-revoke"),
            "per-session revoke must keep the registration reachable for a later global stop"
        );
        wait_for_cleanup(&state, |s| s.releases > 0 && !s.mouse_ups.is_empty());
        {
            let state = state.lock();
            assert_eq!(
                state.mouse_ups,
                vec![MouseButton::Left, MouseButton::Right, MouseButton::Middle]
            );
            assert_eq!(state.releases, 1);
        }

        // Simulate the re-grant path: the session is still registered (same
        // handle keeps acting), a global stop must reach it again.
        registry.emergency_release_all();
        assert!(
            registry.contains("s-revoke"),
            "emergency_release_all keeps registrations (live tools unregister via Drop)"
        );
        wait_for_cleanup(&state, |s| s.releases > 1);
        let state = state.lock();
        assert_eq!(
            state.mouse_ups,
            vec![
                MouseButton::Left,
                MouseButton::Right,
                MouseButton::Middle,
                MouseButton::Left,
                MouseButton::Right,
                MouseButton::Middle
            ]
        );
        assert_eq!(state.releases, 2);
    }

    /// The bounded wait is completion-driven (R13): fast cleanups return
    /// well inside the grace instead of paying the full budget (the
    /// harvest's old flat sleep), and the releases still ran. The generous
    /// grace makes the timing leg a real mutation pin — reverting the wait
    /// to a flat `sleep(grace)` costs the full budget and fails the bound.
    #[test]
    fn emergency_release_all_and_wait_returns_on_completion() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let registry = BackendRegistry::default();
        let handle = probe_handle(&state);
        registry.insert("s-wait", handle.clone());
        // Start the backend first: a never-started (Pending) handle takes
        // emergency_cleanup's fast path and would skip the cleanup entirely.
        assert!(handle.capabilities().is_ok());
        let grace = std::time::Duration::from_secs(10);
        let started = std::time::Instant::now();
        registry.emergency_release_all_and_wait(grace);
        assert!(
            started.elapsed() < grace,
            "completion-driven wait must return before the grace elapses"
        );
        wait_for_cleanup(&state, |s| s.releases > 0 && !s.mouse_ups.is_empty());
    }

    /// `has_live_sessions` (R11: the app-exit harvest gates its 2 s
    /// synthetic-press grace on this) mirrors the registry exactly: an
    /// empty registry answers false (the ungated sleep taxed every
    /// quit/restart of the app with zero sessions), any registration —
    /// including one kept by a release — answers true, and only
    /// `release_and_unregister`/removal returns it to false.
    #[test]
    fn has_live_sessions_tracks_the_registry() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let registry = BackendRegistry::default();
        assert!(
            !registry.has_live_sessions(),
            "an empty registry must answer false (the exit grace must not tax session-free apps)"
        );
        let handle = probe_handle(&state);
        registry.insert("s-live", handle.clone());
        assert!(registry.has_live_sessions());
        // A release KEEPS the registration (see the release contract): the
        // session is still live for the exit grace's purposes.
        registry.emergency_release("s-live");
        assert!(registry.has_live_sessions());
        registry.release_and_unregister("s-live", &handle);
        assert!(!registry.has_live_sessions());
    }

    /// `release_and_unregister` (tool-Drop path) removes the registry entry
    /// synchronously AND still runs the button/grant cleanup on the detached
    /// thread.
    #[test]
    fn release_and_unregister_removes_entry_and_cleans_up() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let registry = BackendRegistry::default();
        let handle = probe_handle(&state);
        registry.insert("s-drop", handle.clone());
        // Start the backend first: a never-started (Pending) handle takes
        // emergency_cleanup's fast path and would skip the cleanup entirely.
        assert!(handle.capabilities().is_ok());

        registry.release_and_unregister("s-drop", &handle);
        assert!(
            !registry.contains("s-drop"),
            "release_and_unregister must remove the registry entry synchronously"
        );
        wait_for_cleanup(&state, |s| s.releases > 0 && !s.mouse_ups.is_empty());
        let state = state.lock();
        assert_eq!(
            state.mouse_ups,
            vec![MouseButton::Left, MouseButton::Right, MouseButton::Middle]
        );
        assert_eq!(state.releases, 1);
    }

    /// Identity check: a same-session re-registration means the
    /// registry entry belongs to the NEW tool's handle. An old tool's Drop
    /// must not unregister it — the stale entry is restored, and only the
    /// old tool's own backend gets the emergency cleanup.
    #[test]
    fn release_and_unregister_keeps_a_re_registered_successor() {
        let old_state = Arc::new(Mutex::new(ProbeState::default()));
        let new_state = Arc::new(Mutex::new(ProbeState::default()));
        let registry = BackendRegistry::default();
        let old_handle = probe_handle(&old_state);
        let new_handle = probe_handle(&new_state);
        registry.insert("s-rereg", old_handle.clone());
        // The new tool registered before the old tool dropped: the entry is
        // now the new handle.
        registry.insert("s-rereg", new_handle.clone());
        // Start the old backend first: a never-started (Pending) handle
        // takes emergency_cleanup's fast path and would skip the cleanup
        // the assertions below wait for.
        assert!(old_handle.capabilities().is_ok());

        registry.release_and_unregister("s-rereg", &old_handle);
        assert!(
            registry.contains("s-rereg"),
            "the successor's registration must survive a stale tool's Drop"
        );
        wait_for_cleanup(&old_state, |s| s.releases > 0);
        assert_eq!(
            new_state.lock().releases,
            0,
            "the successor's backend must not be cleaned up by the stale Drop"
        );
        // The successor's own Drop removes the entry for real.
        registry.release_and_unregister("s-rereg", &new_handle);
        assert!(
            !registry.contains("s-rereg"),
            "the successor's Drop must remove its own registration"
        );
    }

    /// Pending-state fast path: emergency cleanup for a handle whose
    /// backend was never started must skip the cleanup entirely — nothing
    /// was ever injected, so there is nothing to release, and running it
    /// would only lazily construct the platform backend. The factory probe
    /// proves the factory never ran; a subsequent real request must still
    /// start the backend normally. Called through the
    /// `spawn_emergency_cleanup` funnel synchronously (every registry
    /// spawn site routes through it), so the skip is observed
    /// deterministically — no detached reply wait, no polling.
    #[test]
    fn emergency_cleanup_skips_a_never_started_backend() {
        let constructed = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&constructed);
        let handle = BackendHandle::lazy(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(MockBackend { clicks: 0, ups: 0 }) as Box<dyn ComputerUseBackend>)
        });
        spawn_emergency_cleanup(handle.clone());
        assert_eq!(
            constructed.load(Ordering::SeqCst),
            0,
            "cleanup for a never-started backend must not construct the backend"
        );
        // The factory is untouched: a subsequent real request starts the
        // backend through the normal lazy path.
        assert!(
            handle.capabilities().is_ok(),
            "the skipped cleanup must leave the handle usable"
        );
        assert_eq!(
            constructed.load(Ordering::SeqCst),
            1,
            "the real request must start the backend exactly once"
        );
    }

    /// Regression (#897 review P2: a late cleanup could terminate apps
    /// opened under a NEW grant): the cleanup's control requests must be
    /// ENQUEUED by the time `emergency_release` returns, so a release
    /// requested for the revoked grant executes before anything a
    /// re-granted session enqueues after it. The journaling mock records
    /// the worker's execution order: the release enqueued at revoke time
    /// must precede the post-revoke open. Under the old bare-spawn shape
    /// the enqueue happened on the detached thread, so the open issued
    /// immediately after `emergency_release` returned routinely won the
    /// race and executed first.
    #[test]
    fn emergency_release_enqueues_the_release_before_a_post_revoke_open() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let state_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(OrderProbeBackend {
                state: state_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        // Start the backend so the never-started fast path does not skip
        // the cleanup.
        assert!(handle.capabilities().is_ok(), "the backend must start");
        let registry = BackendRegistry {
            handles: Mutex::new(HashMap::new()),
        };
        registry.insert("s-order", handle.clone());
        registry.emergency_release("s-order");
        // The revoke returned; the cleanup requests are already enqueued.
        // A re-granted session now issues its open — it must EXECUTE after
        // the release.
        let opened = handle.open_app("app", &[]);
        assert!(opened.is_ok(), "the post-revoke open must succeed");
        // Wait for the worker to execute both, then assert the order.
        for _ in 0..500 {
            {
                let state = journal.lock();
                if state.contains(&"release".to_string()) && state.contains(&"open app".to_string())
                {
                    let release = state.iter().position(|op| op == "release").unwrap();
                    let open = state.iter().position(|op| op == "open app").unwrap();
                    assert!(
                        release < open,
                        "the revoked grant's release must execute before the \
                         post-revoke open; journal: {state:?}"
                    );
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "the worker never executed both the release and the open; journal: {:?}",
            journal.lock()
        );
    }

    /// Regression (#897 review P2 round 2): Stop/revoke must not wait on
    /// the startup state lock. A lazy factory held mid-startup holds the
    /// state mutex for the whole startup window (`ensure_sender` parks on
    /// `startup_rx` while holding it); the cleanup's synchronous probe must
    /// classify the backend as busy and fall back to the detached blocking
    /// cleanup, so the Stop command returns promptly while the release
    /// still reaches the backend once startup completes. The healthy-
    /// backend order test above covers the Enqueued arm; this covers the
    /// Deferred arm.
    #[test]
    fn stop_while_a_factory_is_stalled_returns_promptly_and_still_releases() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            // Simulate a stalled OS/permission initialization.
            std::thread::sleep(Duration::from_secs(2));
            Ok(Box::new(OrderProbeBackend {
                state: journal_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        // Trigger the lazy start on a helper thread: it takes the state
        // mutex and parks on the startup signal while the factory sleeps.
        let starter = {
            let handle = handle.clone();
            std::thread::spawn(move || handle.capabilities())
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while handle.inner.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the lazy start never took the state lock; the helper thread likely died"
            );
            std::thread::yield_now();
        }
        let registry = BackendRegistry {
            handles: Mutex::new(HashMap::new()),
        };
        registry.insert("s-stall", handle.clone());
        let started = std::time::Instant::now();
        registry.emergency_release("s-stall");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "Stop/revoke must not wait on the startup lock; took {elapsed:?}"
        );
        // Startup completes; the deferred cleanup must still reach the
        // backend (bounded wait, generous against slow CI boxes).
        let _ = starter.join().expect("starter thread");
        for _ in 0..1000 {
            if journal.lock().iter().any(|op| op == "release") {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "the deferred cleanup never reached the backend; journal: {:?}",
            journal.lock()
        );
    }

    /// Regression (#897 review P2 round 3): a busy state mutex on a RUNNING
    /// backend with recorded apps must not drop the cleanup ordering. The
    /// test parks the state lock itself, forcing the probe down the
    /// Deferred arm for a backend that HAS opened an app — exactly the
    /// contended case where queue position alone cannot bind the cleanup.
    /// The reservation parks the post-revoke open at the worker tail until
    /// the fallback's release is enqueued, so the release still executes
    /// first (a blocking-probe or no-reservation shape orders open first).
    #[test]
    fn contended_running_deferred_cleanup_still_precedes_post_revoke_open() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(OrderProbeBackend {
                state: journal_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        assert!(handle.capabilities().is_ok(), "the backend must start");
        // A recorded app for the grant being revoked: the worker has
        // executed one open, so the kill list is non-empty.
        assert!(handle.open_app("first", &[]).is_ok());

        // Contend: hold the state mutex so the probe's try_lock fails and
        // the dispatch falls to Deferred while the backend is Running.
        let state_guard = handle.inner.state.lock();
        let registry = BackendRegistry {
            handles: Mutex::new(HashMap::new()),
        };
        registry.insert("s-contend", handle.clone());
        let started = std::time::Instant::now();
        registry.emergency_release("s-contend");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Stop/revoke must stay non-blocking on a contended lock; took {:?}",
            started.elapsed()
        );
        // Post-revoke work proceeds while the fallback waits for the lock.
        drop(state_guard);
        // The post-revoke open races the fallback's enqueue, and the result
        // of that race is legitimately either outcome (same shape as
        // `start_in_flight_capture`): if the cleanup enqueued first, its
        // control cancel sweep cancels the open (an "unavailable" reply);
        // if the open queued first, the reservation parks it behind the
        // release. The invariant under test is ordering, not success: the
        // release must never follow the post-revoke open's execution — and
        // a successfully-replied open must eventually execute (the parked
        // slot must drain, not strand the re-granted session). The open
        // runs on a helper thread with a bounded wait: a stranded park
        // (no reply ever) must surface as a fast failure, not burn the
        // 700s call budget turning the red into a CI timeout.
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        {
            let handle = handle.clone();
            std::thread::spawn(move || {
                let _ = opened_tx.send(handle.open_app("second", &[]));
            });
        }
        let opened = opened_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| {
                panic!(
                    "the post-revoke open was stranded without any reply \
                     (the parked slot never drained)"
                )
            });

        let mut polls_since_release = None;
        for _ in 0..1000 {
            {
                let state = journal.lock();
                if let Some(release) = state.iter().position(|op| op == "release") {
                    let wait = polls_since_release.get_or_insert(0);
                    // The reply and the execution are two separate events;
                    // give the parked resume a bounded window to land.
                    if *wait > 100 {
                        if opened.is_ok() {
                            let second = state.iter().position(|op| op == "open second");
                            assert!(
                                second.is_some(),
                                "the re-granted session's open replied success but never \
                                 executed; journal: {state:?}"
                            );
                            assert!(
                                second.unwrap() > release,
                                "the release must execute before the post-revoke open; \
                                 journal: {state:?}"
                            );
                        }
                        return;
                    }
                    *wait += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "the worker never executed the deferred release; journal: {:?}",
            journal.lock()
        );
    }

    /// Regression (r9 MAJOR): the cleanup reservation must stay armed until
    /// the cleanup's REPLIES resolve, not merely until its requests are
    /// enqueued. The worker's loop-top drain runs whenever the count hits
    /// zero, so an enqueue-time release — landing while the worker is
    /// still executing the queued control requests — lets a post-revoke
    /// open run BEFORE the queued-but-unconsumed `ReleaseOsGrant` is
    /// dequeued, and the stale grant's wind-down take() then terminates an
    /// app the NEW grant opened. The reachable window is the gap after
    /// the cancel sweep and before the release (r10 unified the Deferred
    /// fallback's enqueue into the same one-sweep discipline as the
    /// probe-sent Enqueued arm — the per-step `enqueue_control`
    /// re-sweeps that used to also latch an open registering BETWEEN
    /// sends are gone; that divergence was its own bug). This test pins
    /// the contract deterministically: while the worker is provably
    /// blocked INSIDE the first queued mouse_up, the count must still be
    /// armed, a mid-cleanup open must not execute ahead of the release,
    /// and the drained open must trail the release in the journal.
    #[test]
    fn released_reservation_cannot_let_a_parked_open_jump_the_queued_release() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(unblock_rx));
        let gate_for_factory = Arc::clone(&gate);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(BlockingUpProbeBackend {
                state: journal_for_factory,
                gate: gate_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        assert!(handle.capabilities().is_ok(), "the backend must start");
        // A recorded app for the grant being revoked.
        assert!(handle.open_app("first", &[]).is_ok());

        // Uncontended Running backend: the probe takes the Enqueued arm.
        // The worker dequeues up-L and blocks inside it, so the cleanup is
        // provably mid-flight with all four replies pending.
        let registry = BackendRegistry {
            handles: Mutex::new(HashMap::new()),
        };
        registry.insert("s-jump", handle.clone());
        registry.emergency_release("s-jump");
        let mut inside_first_up = false;
        for _ in 0..5000 {
            if journal.lock().iter().any(|op| op == "up-left") {
                inside_first_up = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            inside_first_up,
            "the worker never entered the first queued mouse_up; journal: {:?}",
            journal.lock()
        );
        // TIMING CONTRACT: the worker is still inside the first control
        // request, so no reply has resolved — the reservation must still
        // be armed. The enqueue-time shape already dropped it to zero
        // HERE, while the queued-but-unconsumed ReleaseOsGrant can still
        // be jumped by the loop-top drain.
        assert!(
            handle.inner.cleanup_pending.load(Ordering::SeqCst) >= 1,
            "the reservation must stay armed until the cleanup replies \
             resolve; the worker is still inside the first control request"
        );
        // The post-revoke open arrives mid-cleanup: under the armed count
        // it PARKS; under the dropped count it would run at once — ahead
        // of the queued release.
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        {
            let handle = handle.clone();
            std::thread::spawn(move || {
                let _ = opened_tx.send(handle.open_app("second", &[]));
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !journal.lock().iter().any(|op| op == "open second"),
            "the open must not execute while the cleanup's release is \
             still queued unconsumed; journal: {:?}",
            journal.lock()
        );
        // Complete the cleanup: the release executes, the replies resolve,
        // the count drops, the Wake drains the parked open — AFTER the
        // release in the journal.
        let _ = unblock_tx.send(());
        let opened = opened_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| {
                panic!(
                    "the post-revoke open was stranded without any reply \
                 (the parked slot never drained)"
                )
            });
        assert!(
            opened.is_ok(),
            "the re-granted session's open must succeed: {opened:?}"
        );
        let state = journal.lock();
        let release = state
            .iter()
            .position(|op| op == "release")
            .unwrap_or_else(|| panic!("the release never executed; journal: {state:?}"));
        let second = state
            .iter()
            .position(|op| op == "open second")
            .unwrap_or_else(|| {
                panic!(
                    "the re-granted session's open replied success but never \
                 executed; journal: {state:?}"
                )
            });
        assert!(
            release < second,
            "the release must execute before the post-revoke open even \
             when the open races the cleanup mid-flight; journal: {state:?}"
        );
    }

    /// Round-5 review P2: the fallback releases its reservation AFTER its
    /// enqueue returns — by then the worker may already have dispatched the
    /// release and looped back to an idle `recv()`, and the loop-top resume
    /// only runs between requests. The last release must therefore WAKE the
    /// worker explicitly (a no-op control request), or a parked open
    /// strands until the next unrelated request arrives — possibly never.
    #[test]
    fn releasing_the_last_reservation_wakes_an_idle_worker_so_parked_opens_drain() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(OrderProbeBackend {
                state: journal_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        assert!(handle.capabilities().is_ok(), "the backend must start");
        assert!(handle.open_app("first", &[]).is_ok());

        // Simulate an in-flight cleanup's reservation and park an open
        // behind it (the open's reply only arrives when the park drains).
        handle.inner.acquire_cleanup_reservation();
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        {
            let handle = handle.clone();
            std::thread::spawn(move || {
                let _ = opened_tx.send(handle.open_app("second", &[]));
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !journal.lock().iter().any(|op| op == "open second"),
            "the open must still be parked behind the reservation"
        );
        // Release the LAST reservation with the worker otherwise idle (no
        // channel traffic at all): the wake must drain the parked slot.
        handle.inner.release_cleanup_reservation();
        let opened = opened_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the parked open must drain once the last reservation releases");
        assert!(opened.is_ok(), "the drained open must succeed: {opened:?}");
        let state = journal.lock();
        let first = state.iter().position(|op| op == "open first").unwrap();
        let second = state.iter().position(|op| op == "open second").unwrap();
        assert!(first < second, "journal: {state:?}");
    }

    /// Round-5 review P2: reservations are owned per cleanup. With a shared
    /// bool, cleanup B's release opens the gate while cleanup A's release
    /// is still outside the queue — the parked open runs ahead of A's
    /// wind-down. The count must hold until EVERY reservation releases.
    #[test]
    fn overlapping_cleanups_hold_the_gate_until_all_reservations_release() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(OrderProbeBackend {
                state: journal_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        assert!(handle.capabilities().is_ok(), "the backend must start");
        assert!(handle.open_app("first", &[]).is_ok());

        // Two overlapping cleanups arm the gate; the post-revoke open parks.
        handle.inner.acquire_cleanup_reservation();
        handle.inner.acquire_cleanup_reservation();
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        {
            let handle = handle.clone();
            std::thread::spawn(move || {
                let _ = opened_tx.send(handle.open_app("second", &[]));
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !journal.lock().iter().any(|op| op == "open second"),
            "the open must still be parked behind both reservations"
        );
        // Cleanup B finishes (its requests are in the queue): one release
        // must NOT open the gate for A's still-pending release. A raw wake
        // gives the worker a dequeue without touching the in-flight gate
        // (the parked open holds it), so a bool-shaped release would resume
        // the parked open here and fail the assert.
        handle.inner.release_cleanup_reservation();
        {
            let tx = handle.inner.ensure_sender().expect("worker alive");
            let _ = tx.send(BackendRequest {
                kind: BackendRequestKind::Wake,
                reply: channel::<BackendResult>().0,
                cancelled: Arc::new(AtomicBool::new(false)),
                control: true,
            });
        }
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !journal.lock().iter().any(|op| op == "open second"),
            "one release must not open the gate while another reservation is held"
        );
        // A's release lands; the LAST release drains the parked slot.
        handle.inner.release_cleanup_reservation();
        let opened = opened_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the parked open must drain once all reservations release");
        assert!(opened.is_ok(), "the drained open must succeed: {opened:?}");
        let state = journal.lock();
        let first = state.iter().position(|op| op == "open first").unwrap();
        let second = state.iter().position(|op| op == "open second").unwrap();
        assert!(first < second, "journal: {state:?}");
    }

    /// Regression (review P2 round 6): the reservation release runs on the
    /// Stop/revoke caller thread, so it must not wait on the state mutex —
    /// a first request racing the NeverStarted probe's guard release can be
    /// mid-lazy-start right there, and `ensure_sender` holds that mutex
    /// across the whole factory startup. The wake must come from the
    /// spawn-time `wake_tx` stash instead: calling this while a slow
    /// factory's startup holds the state lock must return promptly, not
    /// block for the factory duration (mutation: the previous
    /// state-lock/ensure_sender shape).
    #[test]
    fn releasing_a_reservation_never_blocks_on_a_concurrent_startup() {
        let journal = Arc::new(Mutex::new(Vec::<String>::new()));
        let journal_for_factory = Arc::clone(&journal);
        let handle = BackendHandle::lazy(move || {
            // Simulate a slow platform/permission initialization: a first
            // request entering ensure_sender holds the state mutex across
            // this whole sleep.
            std::thread::sleep(Duration::from_secs(2));
            Ok(Box::new(OrderProbeBackend {
                state: journal_for_factory,
            }) as Box<dyn ComputerUseBackend>)
        });
        // Trigger the lazy start on a helper thread: it takes the state
        // mutex and parks on the startup signal while the factory sleeps.
        let starter = {
            let handle = handle.clone();
            std::thread::spawn(move || handle.capabilities())
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while handle.inner.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the lazy start never took the state lock; the helper thread likely died"
            );
            std::thread::yield_now();
        }
        // A cleanup's reservation is armed and released WHILE the startup
        // holds the state mutex: the caller must not block on either the
        // mutex or an ensure_sender call. (The worker thread already
        // exists — spawn precedes the startup wait — so the wake sender is
        // stashed and the Wake simply queues behind the factory.)
        handle.inner.acquire_cleanup_reservation();
        let started = std::time::Instant::now();
        handle.inner.release_cleanup_reservation();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the reservation release must not wait on a concurrent startup; took {:?}",
            started.elapsed()
        );
        let _ = starter.join().expect("starter thread");
        // The session still works after the racing wake.
        assert!(
            handle.open_app("after", &[]).is_ok(),
            "the backend must serve requests after the racing release"
        );
    }

    /// Regression (review P2 round 7): the cached wake sender is stashed
    /// BEFORE the startup wait, so it must die with the local sender in the
    /// startup-failure arms — keeping it would hold a channel sender past
    /// the teardown drops and silence the disconnect a worker wedged in the
    /// factory relies on to exit once it unwinds (the round-4 thread-leak
    /// class again). The test drives the same `Err(_)` failure arm the
    /// 700s-abandonment timeout shares by making the factory panic on the
    /// worker thread (startup_tx dropped before any reply), then asserts
    /// the cached entry is gone and the handle fails sticky.
    #[test]
    fn startup_failure_clears_the_cached_wake_sender() {
        struct PanickingFactoryBackend;
        impl ComputerUseBackend for PanickingFactoryBackend {
            fn capabilities(&self) -> Capabilities {
                Capabilities {
                    screenshot: false,
                    input: false,
                    ui_tree: false,
                    notes: "test".to_string(),
                    target: DisplayTarget::Physical,
                    target_note: String::new(),
                }
            }
            fn set_cancel_flag(&mut self, _flag: Option<Arc<AtomicBool>>) {}
            fn capture(&mut self) -> Result<Capture, ComputerUseError> {
                Err(ComputerUseError::unsupported("capture", "test"))
            }
            fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
                Ok((0, 0))
            }
            fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("move_to", "test"))
            }
            fn click(&mut self, _b: MouseButton, _c: u8) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("click", "test"))
            }
            fn mouse_down(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("mouse_down", "test"))
            }
            fn mouse_up(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("mouse_up", "test"))
            }
            fn drag(&mut self, _f: (i32, i32), _t: (i32, i32)) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("drag", "test"))
            }
            fn scroll(&mut self, _d: ScrollDirection, _c: u32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("scroll", "test"))
            }
            fn type_text(&mut self, _t: &str) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("type_text", "test"))
            }
            fn key_chord(&mut self, _k: &[Key]) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("key_chord", "test"))
            }
            fn hold_key(&mut self, _k: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("hold_key", "test"))
            }
            fn ui_tree(&mut self, _o: &UiTreeOptions) -> Result<String, ComputerUseError> {
                Err(ComputerUseError::unsupported("ui_tree", "test"))
            }
            fn element_at_point(
                &mut self,
                _x: i32,
                _y: i32,
            ) -> Result<Option<ElementInfo>, ComputerUseError> {
                Err(ComputerUseError::unsupported("element_at_point", "test"))
            }
        }
        let handle = BackendHandle::lazy(|| {
            // Reach the worker thread, then die before any startup reply:
            // startup_rx observes the disconnect and runs the same
            // abandoned-startup arm as the budget timeout.
            std::thread::sleep(Duration::from_millis(200));
            panic!("factory exploded mid-initialization");
        });
        let error = handle
            .capabilities()
            .err()
            .expect("the abandoned startup must fail the first request");
        assert!(
            error.to_string().contains("abandoned"),
            "unexpected error: {error}"
        );
        assert!(
            handle.inner.wake_tx.lock().is_none(),
            "the cached wake sender must be cleared when startup fails"
        );
        // The stale handle answers with the sticky failure (no lazy retry).
        let again = handle.capabilities().err().expect("sticky failure");
        assert!(
            again.to_string().contains("not available"),
            "unexpected error: {again}"
        );
    }

    /// Regression (round-13 review): a control request (emergency stop /
    /// revoke cleanup) must cancel the in-flight multi-event action instead
    /// of queueing behind it. The mock's `type_text` polls its cancel flag
    /// exactly like the real chunked type loops; without the
    /// control-requests-cancel-live wiring the flag is never set, the type
    /// runs to its 10s internal deadline, and the emergency mouse-up only
    /// executes afterwards.
    #[test]
    fn control_request_cancels_the_in_flight_action() {
        struct BlockingTypeBackend {
            cancel: Option<Arc<AtomicBool>>,
            ups: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl ComputerUseBackend for BlockingTypeBackend {
            fn capabilities(&self) -> Capabilities {
                Capabilities {
                    screenshot: false,
                    input: true,
                    ui_tree: false,
                    notes: "test".to_string(),
                    target: DisplayTarget::Physical,
                    target_note: String::new(),
                }
            }
            fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) {
                self.cancel = flag;
            }
            fn type_text(&mut self, _t: &str) -> Result<(), ComputerUseError> {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while std::time::Instant::now() < deadline {
                    if self
                        .cancel
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::SeqCst))
                    {
                        return Err(ComputerUseError::unavailable(
                            "type text was cancelled (caller timeout or stop); \
                             characters already injected are not undone",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok(())
            }
            fn mouse_up(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                self.ups.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn capture(&mut self) -> Result<Capture, ComputerUseError> {
                Err(ComputerUseError::unsupported("capture", "test"))
            }
            fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
                Err(ComputerUseError::unsupported("cursor_position", "test"))
            }
            fn move_to(&mut self, _x: i32, _y: i32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("move_to", "test"))
            }
            fn click(&mut self, _b: MouseButton, _c: u8) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("click", "test"))
            }
            fn mouse_down(&mut self, _b: MouseButton) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("mouse_down", "test"))
            }
            fn drag(&mut self, _from: (i32, i32), _to: (i32, i32)) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("drag", "test"))
            }
            fn scroll(&mut self, _d: ScrollDirection, _c: u32) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("scroll", "test"))
            }
            fn key_chord(&mut self, _k: &[Key]) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("key_chord", "test"))
            }
            fn hold_key(&mut self, _k: &[Key], _ms: u64) -> Result<(), ComputerUseError> {
                Err(ComputerUseError::unsupported("hold_key", "test"))
            }
            fn ui_tree(&mut self, _o: &UiTreeOptions) -> Result<String, ComputerUseError> {
                Err(ComputerUseError::unsupported("ui_tree", "test"))
            }
            fn element_at_point(
                &mut self,
                _x: i32,
                _y: i32,
            ) -> Result<Option<ElementInfo>, ComputerUseError> {
                Err(ComputerUseError::unsupported("element_at_point", "test"))
            }
            fn focused_element(&mut self) -> Result<Option<ElementInfo>, ComputerUseError> {
                Err(ComputerUseError::unsupported("focused_element", "test"))
            }
        }

        let ups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ups_for_worker = Arc::clone(&ups);
        let handle = BackendHandle::lazy(move || {
            Ok(Box::new(BlockingTypeBackend {
                cancel: None,
                ups: ups_for_worker,
            }) as Box<dyn ComputerUseBackend>)
        });
        let type_handle = handle.clone();
        let started = std::time::Instant::now();
        let type_thread = std::thread::spawn(move || type_handle.type_text("in-flight type"));
        // Let the type actually reach the worker and start polling.
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle
            .emergency_mouse_up()
            .expect("the emergency release must run");
        let result = type_thread.join().expect("type thread must not panic");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the stop must abort the in-flight type promptly, not wait out its deadline"
        );
        let error = result.expect_err("the cancelled type must report an error");
        assert!(
            error.to_string().contains("cancelled"),
            "the type must abort via the cancel flag, got: {error}"
        );
        assert_eq!(
            ups.load(Ordering::SeqCst),
            3,
            "all three emergency button releases must execute after the abort"
        );
    }
}
