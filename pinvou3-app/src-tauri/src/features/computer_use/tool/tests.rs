use super::*;
use crate::features::computer_use::backend::ComputerUseBackend;
use crate::features::computer_use::guard::{
    PHYSICAL_INPUT_LOCK_TIMEOUT, set_physical_input_lock_timeout_for_tests,
};
use crate::features::computer_use::types::{
    Capabilities, Capture, DisplayTarget, ElementInfo, Key,
};
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A chord summary containing character keys shows only named keys plus a
/// character count in the confirm dialog/event stream — `key "shift+h"` under
/// a password focus no longer sends the typed characters into the dialog and
/// remote event stream (the existing semantics of the Type action). The
/// summary is also bound into the approval token (both mint and spend call
/// [`action_summary`]), so it must be a pure function of the action.
#[test]
fn chord_summaries_mask_typed_characters() {
    let summary_of = |input: serde_json::Value| {
        let parsed = parse_action(&input).expect("chord parses");
        action_summary(&parsed.action)
    };
    // Pure named-key chords keep the readable original text.
    assert_eq!(
        summary_of(json!({"action": "key", "text": "ctrl+Delete"})),
        "key ctrl+Delete"
    );
    assert_eq!(
        summary_of(json!({"action": "key", "text": "Return"})),
        "key Return"
    );
    // Chords with character keys render only modifiers/named keys + a
    // character count.
    assert_eq!(
        summary_of(json!({"action": "key", "text": "ctrl+s"})),
        "key ctrl + 1 character"
    );
    assert_eq!(
        summary_of(json!({"action": "key", "text": "shift+h"})),
        "key shift + 1 character"
    );
    assert_eq!(
        summary_of(json!({"action": "key", "text": "esc+h+u+n"})),
        "key esc + 3 characters"
    );
    assert_eq!(
        summary_of(json!({"action": "key", "text": "p+a+Return"})),
        "key enter + 2 characters"
    );
    // hold_key follows the same rule, keeping the held duration.
    assert_eq!(
        summary_of(json!({"action": "hold_key", "text": "ctrl+s", "ms": 500})),
        "hold ctrl + 1 character for 500ms"
    );
    assert_eq!(
        summary_of(json!({"action": "hold_key", "text": "Return", "ms": 500})),
        "hold Return for 500ms"
    );
}

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

struct MockState {
    /// Hit-testing decides by element bounds (real a11y semantics):
    /// element_at_point returns an element only when the query point falls
    /// inside its rectangle.
    element: Option<ElementInfo>,
    /// Secondary element list (tried in order when the primary misses):
    /// drives multi-element scenarios such as "start point has no on-screen
    /// element while the drop point hits one" (the mock's primary is a
    /// single element).
    background: Vec<ElementInfo>,
    /// When set, element_at_point returns Err (injected a11y failure).
    element_error: bool,
    /// The focused element (focused_element's return value; None = definitively
    /// no focus).
    focused: Option<ElementInfo>,
    /// When set, focused_element returns Err (injected failure of the focus
    /// query / unsupported platform).
    focused_error: bool,
    /// The monitor origin captured in the screenshot (input coordinate space;
    /// default (0,0), i.e. the identity mapping).
    capture_origin: (i32, i32),
    /// The captured size (device physical pixels; default 16x16).
    capture_size: (u32, u32),
    /// The captured device→input scale (default (1.0, 1.0); set 0.5 for the
    /// Retina scenario).
    input_scale: (f64, f64),
    /// cursor_position's return value (**input coordinate space** — points on
    /// macOS, physical pixels on Windows/X11; configurable to drive screening
    /// location and cursor-move scenarios). Default (7,9) (historical
    /// behavior).
    cursor: (i32, i32),
    /// When set, cursor_position returns Err (cursor unknown, e.g. before the
    /// first Wayland move).
    cursor_error: bool,
    /// When set, the input capability bit is false (input capable by default).
    no_input_cap: bool,
    /// When set, the screenshot capability bit is false (capture capable by
    /// default).
    screenshot_cap: bool,
    /// When set, the ui_tree capability bit is false (a11y tree capable by
    /// default).
    ui_tree_cap: bool,
    /// When set, the screening queries (element_at_point/focused_element/
    /// cursor_position) revoke this fixture session's grant ("s-test") before
    /// answering — drives the last-moment re-check pin (a revoke landing
    /// mid-screening must abort before injection).
    revoke_grant_via: Option<Arc<ComputerUseShared>>,
    /// When set, each screening query denies the pending confirmation through
    /// this guard hook before answering (`false` return: the id was not a
    /// live pending) — drives the deny-race pin: a Deny landing between the
    /// token peek and the consume must stop the spend instead of executing
    /// over a retracted approval.
    deny_confirm_via: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// When set, move_to latches the emergency stop before answering —
    /// drives the between-injections pin: a stop landing after the move_to
    /// request of a coordinate click must abort the second injection (the
    /// click request registers a fresh cancel flag that cannot inherit the
    /// stop).
    stop_via_move_to: Option<Arc<ComputerUseShared>>,
    /// Revoke flavor of the between-injections pin: move_to revokes the
    /// session grant before answering (drives the scroll-side re-check).
    revoke_via_move_to: Option<Arc<ComputerUseShared>>,
    /// When set, capabilities latches the emergency stop before answering —
    /// drives the wait-window pin: a stop landing after the pre-backend
    /// re-check but before the follow-up capture (the wait sleep) must abort
    /// the capture.
    stop_via_capabilities: Option<Arc<ComputerUseShared>>,
    moved_to: Vec<(i32, i32)>,
    clicked: Vec<(MouseButton, u8)>,
    /// All five injection surfaces are recorded — the "NOT executed"
    /// assertions for down/up/drag/scroll/hold_key verify the execution
    /// surface (the regression pin was soft without them).
    downed: Vec<MouseButton>,
    upped: Vec<MouseButton>,
    drags: Vec<((i32, i32), (i32, i32))>,
    scrolled: Vec<(ScrollDirection, u32)>,
    held: Vec<(Vec<Key>, u64)>,
    typed: Vec<String>,
    chords: Vec<Vec<Key>>,
    /// Number of times release_os_grant was called: revoke/stop must
    /// trigger the backend to close its persistent OS-level grant.
    released: u64,
    /// Set when release_os_grant ran before all three physical releases —
    /// the deterministic ordering pin for the emergency cleanup contract
    /// (button releases strictly before the OS-grant close).
    released_before_up: bool,
    /// Number of times capture ran: the "the screenshot never happened"
    /// assertion for post-gate stop/revoke pins on the observe lane.
    captured: usize,
    /// When set, drag returns Err (injected drag backend failure, verifying
    /// the button-release safety net after a failure).
    drag_error: bool,
    /// When set, capture returns Err (injected capture backend failure; pins
    /// that a failed screenshot action must propagate instead of degrading to
    /// a warning).
    capture_error: bool,
    /// When non-empty, type_text returns this error text (a pin for audit
    /// redaction on the execution-error path: the error goes into the audit,
    /// the typed content must still never appear).
    type_error: Option<String>,
    /// When set, type_text first records the packaged-target advisory in
    /// `pending_warnings` — the real Windows backend pushes its advisory
    /// BEFORE the fallible run, which is exactly the shape the error-path
    /// drain must handle.
    type_warns_packaged: bool,
    /// Backend-accumulated warnings drained by the take_warnings override
    /// (mirrors the real channel: the drain clears the vector).
    pending_warnings: Vec<String>,
    /// The display target this mock reports (`Capabilities.target`): the
    /// default is Physical like every real physical backend; set Virtual to
    /// drive the target-marker/payload scenarios.
    display_target: DisplayTarget,
    /// The per-OS fidelity note this mock reports (`Capabilities.target_note`
    /// — empty like the real physical backends; set a sentence to drive the
    /// once-per-session surfacing scenarios).
    target_note: String,
    /// The `Capabilities.notes` payload (defaults to "mock" like the previous
    /// hardcoded value; set a sentence on a Virtual-target mock to drive the
    /// once-per-session notes-surfacing pins).
    fidelity_notes: String,
    /// Recorded open_app calls (program, args): the execution surface for
    /// the `open` action (the "NOT executed" assertions for other actions
    /// need the same shape here).
    opened: Vec<(String, Vec<String>)>,
    /// When non-empty, open_app returns this error (injected virtual-backend
    /// failure; pins that a failed open propagates without a receipt pid).
    open_error: Option<String>,
    /// The pid open_app reports (fixed so receipt assertions are exact).
    open_pid: u32,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            element: None,
            background: Vec::new(),
            element_error: false,
            focused: None,
            focused_error: false,
            capture_origin: (0, 0),
            capture_size: (16, 16),
            input_scale: (1.0, 1.0),
            cursor: (7, 9),
            cursor_error: false,
            no_input_cap: false,
            screenshot_cap: true,
            ui_tree_cap: true,
            revoke_grant_via: None,
            deny_confirm_via: None,
            stop_via_move_to: None,
            revoke_via_move_to: None,
            stop_via_capabilities: None,
            released_before_up: false,
            captured: 0,
            moved_to: Vec::new(),
            clicked: Vec::new(),
            downed: Vec::new(),
            upped: Vec::new(),
            drags: Vec::new(),
            scrolled: Vec::new(),
            held: Vec::new(),
            typed: Vec::new(),
            chords: Vec::new(),
            released: 0,
            drag_error: false,
            capture_error: false,
            type_error: None,
            type_warns_packaged: false,
            pending_warnings: Vec::new(),
            display_target: DisplayTarget::Physical,
            target_note: String::new(),
            fidelity_notes: "mock".to_string(),
            opened: Vec::new(),
            open_error: None,
            open_pid: 4321,
        }
    }
}

struct MockBackend {
    state: Arc<Mutex<MockState>>,
}

impl MockBackend {
    /// Revokes the fixture session's grant before answering a screening
    /// query when the mock state asks for it (the last-moment re-check pin).
    fn maybe_revoke_grant(&self) {
        let shared = self.state.lock().revoke_grant_via.clone();
        if let Some(shared) = shared {
            shared.revoke_session("s-test");
        }
    }

    /// Denies the live pending confirmation before answering a screening
    /// query when the mock state asks for it. The denial happens while the
    /// re-screen that will decide the spend is still running — exactly the
    /// window between peek_confirmation and consume_confirmation.
    fn maybe_deny_confirm(&self) {
        let hook = self.state.lock().deny_confirm_via.clone();
        if let Some(hook) = hook {
            hook("deny-confirm-via");
        }
    }
}

impl ComputerUseBackend for MockBackend {
    fn capabilities(&self) -> Capabilities {
        if let Some(shared) = self.state.lock().stop_via_capabilities.clone() {
            shared.stop_all();
        }
        let state = self.state.lock();
        Capabilities {
            screenshot: state.screenshot_cap,
            input: !state.no_input_cap,
            ui_tree: state.ui_tree_cap,
            notes: state.fidelity_notes.clone(),
            target: state.display_target,
            target_note: state.target_note.clone(),
        }
    }

    fn capture(&mut self) -> Result<Capture, ComputerUseError> {
        let mut state = self.state.lock();
        state.captured += 1;
        if state.capture_error {
            return Err(ComputerUseError::unavailable("mock: capture denied"));
        }
        let (width, height) = state.capture_size;
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for (i, byte) in rgba.iter_mut().enumerate() {
            *byte = (i % 253) as u8;
        }
        Ok(Capture {
            rgba,
            width,
            height,
            origin_x: state.capture_origin.0,
            origin_y: state.capture_origin.1,
            input_scale_x: state.input_scale.0,
            input_scale_y: state.input_scale.1,
            input_aligned: true,
        })
    }

    fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
        self.maybe_revoke_grant();
        let state = self.state.lock();
        if state.cursor_error {
            return Err(ComputerUseError::unsupported(
                "cursor_position",
                "mock: cursor position unknown",
            ));
        }
        Ok(state.cursor)
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<(), ComputerUseError> {
        // Between-injections hooks: the stop/revoke lands after the move
        // request completed but before the second request (click / scroll)
        // registers — exactly the window the re-verify between the two
        // injections of a composite action must catch.
        if let Some(shared) = self.state.lock().stop_via_move_to.clone() {
            shared.stop_all();
        }
        if let Some(shared) = self.state.lock().revoke_via_move_to.clone() {
            shared.revoke_session("s-test");
        }
        self.state.lock().moved_to.push((x, y));
        Ok(())
    }

    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), ComputerUseError> {
        self.state.lock().clicked.push((button, count));
        Ok(())
    }

    fn mouse_down(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.state.lock().downed.push(button);
        Ok(())
    }

    fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.state.lock().upped.push(button);
        Ok(())
    }

    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<(), ComputerUseError> {
        let mut state = self.state.lock();
        if state.drag_error {
            return Err(ComputerUseError::unavailable("mock: drag backend failed"));
        }
        state.drags.push((from, to));
        Ok(())
    }

    fn scroll(&mut self, direction: ScrollDirection, clicks: u32) -> Result<(), ComputerUseError> {
        self.state.lock().scrolled.push((direction, clicks));
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), ComputerUseError> {
        let mut state = self.state.lock();
        if state.type_warns_packaged {
            // The real Windows backend records its advisory BEFORE the
            // fallible run — the exact shape a failed action leaves
            // stranded unless the tool layer drains it on the error path.
            state.pending_warnings.push(
                "mock: the keyboard target is a packaged app; typed text may \
                 not have landed"
                    .to_string(),
            );
        }
        if let Some(error) = &state.type_error {
            return Err(ComputerUseError::unavailable(error.clone()));
        }
        state.typed.push(text.to_string());
        Ok(())
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().pending_warnings)
    }

    fn key_chord(&mut self, keys: &[Key]) -> Result<(), ComputerUseError> {
        self.state.lock().chords.push(keys.to_vec());
        Ok(())
    }

    fn hold_key(&mut self, keys: &[Key], ms: u64) -> Result<(), ComputerUseError> {
        self.state.lock().held.push((keys.to_vec(), ms));
        Ok(())
    }

    fn open_app(&mut self, program: &str, args: &[String]) -> Result<u32, ComputerUseError> {
        let mut state = self.state.lock();
        if let Some(error) = &state.open_error {
            return Err(ComputerUseError::unavailable(error.clone()));
        }
        let pid = state.open_pid;
        state.opened.push((program.to_string(), args.to_vec()));
        Ok(pid)
    }

    fn ui_tree(&mut self, _opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
        Ok("window \"Mock\"\n  button \"OK\"".to_string())
    }

    fn element_at_point(
        &mut self,
        x: i32,
        y: i32,
    ) -> Result<Option<ElementInfo>, ComputerUseError> {
        self.maybe_revoke_grant();
        self.maybe_deny_confirm();
        let state = self.state.lock();
        if state.element_error {
            return Err(ComputerUseError::unavailable("mock: a11y backend failed"));
        }
        let hit = |element: &ElementInfo| {
            x >= element.x
                && x < element.x + element.width
                && y >= element.y
                && y < element.y + element.height
        };
        if let Some(element) = &state.element {
            if hit(element) {
                return Ok(Some(element.clone()));
            }
        }
        Ok(state.background.iter().find(|e| hit(e)).cloned())
    }

    fn focused_element(&mut self) -> Result<Option<ElementInfo>, ComputerUseError> {
        self.maybe_revoke_grant();
        self.maybe_deny_confirm();
        let state = self.state.lock();
        if state.focused_error {
            return Err(ComputerUseError::unsupported(
                "focused_element",
                "mock: focus query unavailable",
            ));
        }
        Ok(state.focused.clone())
    }

    fn release_os_grant(&mut self) -> Result<(), ComputerUseError> {
        let mut state = self.state.lock();
        // Deterministic ordering pin: emergency_cleanup releases the three
        // buttons BEFORE closing the OS-level grant — a grant close observed
        // with any physical release still pending means the ordering broke
        // (polling both counters cannot pin this; observing inside the mock
        // can).
        if state.upped.len() < 3 {
            state.released_before_up = true;
        }
        state.released += 1;
        Ok(())
    }
}

struct RecordingSink(Arc<StdMutex<Vec<(String, Value)>>>);

impl ComputerUseEventSink for RecordingSink {
    fn emit(&self, event: &str, payload: Value) {
        if let Ok(mut events) = self.0.lock() {
            events.push((event.to_string(), payload));
        }
    }
}

struct TestFixture {
    tool: ComputerUseTool,
    shared: Arc<ComputerUseShared>,
    mock: Arc<Mutex<MockState>>,
    events: Arc<StdMutex<Vec<(String, Value)>>>,
    workspace: PathBuf,
    /// The temp root PINVOU3_HOME points at (the audit JSONL lands in
    /// `<home>/computer-use/`). Deleted automatically when the fixture drops.
    home: PathBuf,
    _home_dir: tempfile::TempDir,
    _env_guard: std::sync::MutexGuard<'static, ()>,
}

struct EnvRestore(Option<std::ffi::OsString>);

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match self.0.take() {
            // SAFETY: the test holds platform::paths::tests::ENV_LOCK, so env
            // writes are serialized in-process.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: same as above.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
    }
}

fn fixture() -> (TestFixture, EnvRestore) {
    let env_lock = crate::platform::paths::tests::ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let previous = std::env::var_os("PINVOU3_HOME");
    let home_dir = tempfile::Builder::new()
        .prefix("pinvou3-cu-home-")
        .tempdir()
        .expect("temp home dir");
    let home = home_dir.path().to_path_buf();
    // SAFETY: holding platform::paths::tests::ENV_LOCK, so env writes are
    // serialized in-process.
    unsafe { std::env::set_var("PINVOU3_HOME", &home) };

    let workspace = home.join("sessions").join("s-test").join("workspace");
    std::fs::create_dir_all(&workspace).expect("create fixture workspace dir");

    let shared = Arc::new(ComputerUseShared::new());
    shared.set_enabled(true);
    let mock = Arc::new(Mutex::new(MockState::default()));
    let events = Arc::new(StdMutex::new(Vec::new()));

    let mock_for_factory = Arc::clone(&mock);
    let backend = BackendHandle::lazy(move || {
        Ok(Box::new(MockBackend {
            state: mock_for_factory,
        }) as Box<dyn ComputerUseBackend>)
    });
    let tool = ComputerUseTool::with_parts(
        "s-test".to_string(),
        Arc::clone(&shared),
        backend,
        Arc::new(RecordingSink(Arc::clone(&events))),
    );
    (
        TestFixture {
            tool,
            shared,
            mock,
            events,
            workspace,
            home,
            _home_dir: home_dir,
            _env_guard: env_lock,
        },
        EnvRestore(previous),
    )
}

fn context(workspace: &Path) -> ToolContext {
    ToolContext::new(workspace)
}

/// The fixture session's audit JSONL path, resolved through `AuditLog` so the
/// filename format stays owned by audit.rs (the fixture pins PINVOU3_HOME).
fn session_audit_path() -> PathBuf {
    AuditLog::for_session("s-test")
        .expect("audit log for session")
        .path()
        .to_path_buf()
}

/// Reads the fixture session's audit JSONL into typed records (one record
/// per non-empty line). AuditRecord has no Deserialize derive, so the fields
/// are mapped from the parsed JSON explicitly.
fn read_audit_records(_fixture: &TestFixture) -> Vec<AuditRecord> {
    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    raw.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let value: Value = serde_json::from_str(line).expect("valid jsonl line");
            let mut record = AuditRecord::new(
                value["session_id"].as_str().unwrap_or_default(),
                value["action"].as_str().unwrap_or_default(),
                value["consent"].as_str().unwrap_or_default(),
            );
            record.target = value["target"].as_str().map(str::to_string);
            record.display_target = value["display_target"].as_str().map(str::to_string);
            record.result = value["result"].as_str().map(str::to_string);
            record.error = value["error"].as_str().map(str::to_string);
            record.duration_ms = value["duration_ms"].as_u64();
            record.screenshot_sha256 = value["screenshot_sha256"].as_str().map(str::to_string);
            record.screenshot_path = value["screenshot_path"].as_str().map(str::to_string);
            record
        })
        .collect()
}

/// A benign element outside the denylist (T3 screening Clear): the place
/// element covers the screening point so the pass path reaches execution.
/// Unnamed targets screen Clear (Ok(None) is not a red flag);
/// a11y query *errors* also screen Clear (best-effort fail-open), but a
/// positive denylist/secure match still confirms.
fn benign_element(x: i32, y: i32, width: i32, height: i32) -> ElementInfo {
    ElementInfo {
        name_screening_hit: false,
        role: "AXGroup".to_string(),
        name: "Workspace".to_string(),
        x,
        y,
        width,
        height,
        secure: false,
        raw_binding: 0,
    }
}

// ---------------------------------------------------------------------------
// Parameter validation
// ---------------------------------------------------------------------------

/// (r9) The parser's range must carry the INTERFACE constants (64/10000)
/// the schema declares, not the stacks' effective ceilings (24/2000):
/// hardcoding the narrower clamp into `opt_u32_range`'s arguments would
/// re-split parser from schema — the exact accept-vs-schema gap the parity
/// test names — while staying green under every existing ui_tree test
/// (they all parse small trees). Boundary-only behavioral coverage, no
/// backend involved.
#[test]
fn ui_tree_parser_accepts_up_to_the_interface_maximums_and_rejects_above() {
    for (depth, nodes) in [(24u32, 2000u32), (25, 2001), (64, 10_000)] {
        let input = json!({"action": "ui_tree", "max_depth": depth, "max_nodes": nodes});
        assert!(
            parse_action(&input).is_ok(),
            "the parser must accept the interface domain ({depth} depth / \
             {nodes} nodes)"
        );
    }
    for (depth, nodes) in [(65u32, 100u32), (24u32, 10_001u32), (65u32, 10_001u32)] {
        let input = json!({"action": "ui_tree", "max_depth": depth, "max_nodes": nodes});
        let err = parse_action(&input)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            !err.is_empty(),
            "the parser must reject above the interface maximums ({depth} \
             depth / {nodes} nodes)"
        );
    }
}

#[test]
fn rejects_coordinate_for_key() {
    let err = parse_action(&json!({"action": "key", "text": "ctrl+s", "x": 1, "y": 2}));
    let text = err.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        text.contains("coordinate is not accepted for key"),
        "{text}"
    );
}

#[test]
fn rejects_bad_param_combinations() {
    let cases: &[(&str, Value)] = &[
        ("type", json!({"action": "type"})),
        (
            "left_click",
            json!({"action": "left_click", "x": -1, "y": 5}),
        ),
        ("left_click", json!({"action": "left_click", "x": 5})),
        (
            "scroll",
            json!({"action": "scroll", "direction": "north", "amount": 1}),
        ),
        ("scroll", json!({"action": "scroll", "direction": "down"})),
        // Scroll amount has a lower bound of 1; 0
        // clicks are rejected explicitly.
        (
            "scroll",
            json!({"action": "scroll", "direction": "down", "amount": 0}),
        ),
        ("wait", json!({"action": "wait"})),
        // ms lower bound: 0 is rejected for schema parity (`minimum: 1`).
        ("wait", json!({"action": "wait", "ms": 0})),
        // ms upper bound: wait rejects anything above MAX_WAIT_MS.
        ("wait", json!({"action": "wait", "ms": 30001})),
        (
            "left_click_drag",
            json!({"action": "left_click_drag", "x": 1, "y": 2}),
        ),
        ("key", json!({"action": "key", "text": "ctrl+shift"})),
        ("key", json!({"action": "key", "text": "ctrl+nosuchkey"})),
        // Chord token cap and control-character
        // rejection.
        ("key", json!({"action": "key", "text": "a+b+c+d+e"})),
        (
            "key",
            json!({"action": "key", "text": "ctrl+alt+shift+meta+c"}),
        ),
        ("key", json!({"action": "key", "text": "\u{1}"})),
        ("screenshot", json!({"action": "screenshot", "text": "x"})),
        (
            "hold_key",
            json!({"action": "hold_key", "text": "a", "ms": 99999}),
        ),
        ("mouse_move", json!({"action": "mouse_move", "x": 1})),
        ("bogus", json!({"action": "bogus"})),
    ];
    for (name, input) in cases {
        assert!(parse_action(input).is_err(), "{name} should reject {input}");
    }
}

/// Type text is capped at 10_000 characters; NUL is
/// rejected.
#[test]
fn type_rejects_oversized_text_and_nul() {
    let ok = "a".repeat(MAX_TYPE_TEXT_CHARS);
    assert!(parse_action(&json!({"action": "type", "text": ok})).is_ok());
    let too_long = "a".repeat(MAX_TYPE_TEXT_CHARS + 1);
    let err = parse_action(&json!({"action": "type", "text": too_long}))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("too long"), "{err}");
    assert!(err.contains("10000"), "{err}");
    let err = parse_action(&json!({"action": "type", "text": "bad\0nul"}))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("NUL"), "{err}");
}

#[test]
fn accepts_valid_param_combinations() {
    for input in [
        json!({"action": "screenshot"}),
        json!({"action": "left_click", "x": 10, "y": 20}),
        json!({"action": "left_click"}),
        json!({"action": "double_click", "x": 0, "y": 0}),
        json!({"action": "scroll", "direction": "down", "amount": 3}),
        json!({"action": "scroll", "direction": "up", "amount": 1, "x": 5, "y": 6}),
        json!({"action": "left_click_drag", "start_x": 1, "start_y": 2, "x": 3, "y": 4}),
        json!({"action": "key", "text": "ctrl+s"}),
        json!({"action": "hold_key", "text": "ctrl+a", "ms": 100}),
        json!({"action": "wait", "ms": 500}),
        json!({"action": "ui_tree", "max_depth": 3, "max_nodes": 100}),
        json!({"action": "element_at_point", "x": 1, "y": 2}),
        json!({"action": "left_click", "x": 1, "y": 2, "confirm_id": "cu-x"}),
    ] {
        assert!(parse_action(&input).is_ok(), "should accept {input}");
    }
}

// hold_key's "shift" alone is a modifier key — a chord must contain a
// non-modifier key.
#[test]
fn hold_key_rejects_modifier_only_chord() {
    assert!(parse_action(&json!({"action": "hold_key", "text": "shift", "ms": 100})).is_err());
}

/// A failed `key` parse must never echo the
/// model's text into the audit log — the model can carry a sensitive string
/// in the text field to probe (`{"action":"key","text":"hunter2"}` used to
/// write that string into the JSONL error field via the error message). The
/// error string only describes the chord shape; the model already knows its
/// own input, so no information is lost.
#[tokio::test]
async fn parse_failure_audit_record_does_not_echo_the_chord_text() {
    let (fixture, _restore) = fixture();
    // Two shape-only rejection paths: "hunter2" is a single unknown token;
    // "h+u+n+t+e+r" exceeds the chord token limit. Neither error may echo
    // the model's text.
    for chord in ["hunter2", "h+u+n+t+e+r"] {
        let result = fixture
            .tool
            .execute(
                json!({"action": "key", "text": chord}),
                &context(&fixture.workspace),
            )
            .await;
        let error = match result {
            Ok(r) => panic!("the secret chord must not parse: {r:?}"),
            Err(e) => e.to_string(),
        };
        // The model still gets a shape-only explanation.
        assert!(
            error.contains("key chord"),
            "expected a shape-only chord error: {error}"
        );
        assert!(!error.contains(chord), "error echoed the chord: {error}");
    }

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    assert!(
        !raw.contains("hunter2") && !raw.contains("h+u+n+t+e+r"),
        "the secret substring must appear nowhere in the audit log: {raw}"
    );
    let records = read_audit_records(&fixture);
    assert_eq!(records.len(), 2, "one record per call: {records:?}");
    for record in &records {
        assert_eq!(record.action, "unparseable", "{records:?}");
        assert_eq!(record.result.as_deref(), Some("rejected"), "{records:?}");
        // Field placement contract: the shape summary rides in `target`,
        // `consent` stays a fixed placeholder (a consumer keying on consent
        // tiers must not see an action shape string there).
        assert_eq!(record.consent, "n/a", "{records:?}");
        assert!(
            record
                .target
                .as_deref()
                .unwrap_or_default()
                .starts_with("action:"),
            "shape summary belongs in target: {records:?}"
        );
        assert!(
            record
                .error
                .as_deref()
                .unwrap_or_default()
                .starts_with("parse failed: Failed to validate input: key chord"),
            "shape-only parse error expected: {records:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Consent gating
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enabling_toggle_serves_existing_tool_instance_without_rebuild() {
    // Engines spawned while the settings toggle is
    // off hold a ComputerUseTool instance (tool_factory construction is
    // unconditional; visibility comes from the disallow list). Flipping the
    // toggle on — everything computer_use_set_enabled does on the tool
    // side — must make THAT already-constructed instance serviceable, so a
    // live session does not have to wait for an engine rebuild. This pins
    // the tool half of that contract: the guard reads the live flag and
    // never a snapshot taken at construction time.
    let (fixture, _restore) = fixture();
    fixture.shared.set_enabled(false);
    let rejected = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = rejected.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("computer use is disabled in settings"),
        "{text}"
    );

    fixture.shared.set_enabled(true);
    let served = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let served = match served {
        Ok(r) => r,
        Err(e) => panic!("execute failed after enabling: {e}"),
    };
    assert!(served.success, "{}", served.content);
    assert!(served.content.contains("16x16 px"), "{}", served.content);
}

#[tokio::test]
async fn input_without_grant_emits_event_and_errors() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("has not granted control"), "{text}");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        events.iter().any(
            |(name, payload)| name == EVENT_GRANT_REQUIRED && payload["session_id"] == "s-test"
        ),
        "expected grant_required event, got {events:?}"
    );
    // Without a grant the backend must never be touched.
    assert!(fixture.mock.lock().clicked.is_empty());
    // Rejected calls must leave a trace: an audit record with
    // result:"rejected" and consent:"rejected:grant-required".
    let records = read_audit_records(&fixture);
    let rejected: Vec<&AuditRecord> = records
        .iter()
        .filter(|r| r.result.as_deref() == Some("rejected") && r.action == "left_click")
        .collect();
    assert_eq!(
        rejected.len(),
        1,
        "the grant-rejected click must leave exactly one audit record: {records:?}"
    );
    assert_eq!(rejected[0].consent, "rejected:grant-required");
}

#[tokio::test]
async fn granted_click_executes_and_attaches_screenshot() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // A benign element covers the (5,6) target (screens Clear).
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 6}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    // Before the click, moved to the mapped input coordinates (16x16, no
    // scaling, input_scale=1 → identity).
    assert_eq!(fixture.mock.lock().moved_to.last().copied(), Some((5, 6)));
    assert_eq!(
        fixture.mock.lock().clicked.last().copied(),
        Some((MouseButton::Left, 1))
    );
    // metadata.images carries the absolute path; the text carries the
    // attachments relative path with the image_analyze fallback hint.
    let images = result
        .metadata
        .as_ref()
        .and_then(|m| m.get("images"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(images.len(), 1, "metadata: {:?}", result.metadata);
    let path = images[0].as_str().unwrap_or_default().to_string();
    assert!(path.ends_with(".png"), "{path}");
    assert!(Path::new(&path).is_file(), "{path} should exist");
    // The screenshot file must be 0600: previously only
    // asserted in the ignored live suite; in CI, nothing would catch
    // capture_and_store degrading to a plain write).
    crate::platform::filesystem::assert_private_file_mode(Path::new(&path));
    assert!(
        result.content.contains("attachments/computer_use/"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("image_analyze"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn out_of_bounds_coordinates_clamp_with_warning() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // A benign element covers the clamped (15,15) point (screens Clear).
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 9999, "y": 50}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(result.content.contains("clamped"), "{}", result.content);
    // 16x16 screenshot → clamped to (15, 15).
    assert_eq!(fixture.mock.lock().moved_to.last().copied(), Some((15, 15)));
}

#[tokio::test]
async fn first_coordinate_action_auto_captures() {
    let (fixture, _restore) = fixture();
    // scroll is an Input-class action: it needs a session
    // grant.
    fixture.shared.grant_session("s-test");
    // A benign element covers the (3,4) screening point (screens Clear).
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let result = fixture
        .tool
        .execute(
            json!({"action": "scroll", "direction": "down", "amount": 2, "x": 3, "y": 4}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        result.content.contains("captured automatically"),
        "{}",
        result.content
    );
    assert!(
        result
            .metadata
            .as_ref()
            .and_then(|m| m.get("images"))
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// T3 consequential actions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t3_denylist_blocks_click_until_user_confirms() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("confirm_id"), "{text}");
    assert!(fixture.mock.lock().clicked.is_empty(), "must not click");

    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let confirm = events
        .iter()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, payload)| payload.clone());
    let payload = match confirm {
        Some(p) => p,
        None => panic!("expected confirm_required event, got {events:?}"),
    };
    assert_eq!(payload["element"], "Buy now (button)");
    let confirm_id = payload["confirm_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // While the dialog is unanswered, no input action is accepted from the
    // session — not even a retry carrying an id: the dialog's own approve
    // control is an ordinary clickable element whose label screens Clear,
    // so letting the retry through would let the model approve itself by
    // clicking it (round-17 self-approval finding).
    let forged = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": "cu-forged"}),
            &context(&fixture.workspace),
        )
        .await;
    let forged_text = forged.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        forged_text.contains("waiting for the user's confirmation"),
        "{forged_text}"
    );

    // After the user confirms (a future computer_use_confirm command mints
    // the token), the retry succeeds — and a forged/replayed id is rejected
    // at the spend as before.
    fixture.shared.mint_confirmation(&confirm_id);
    let forged_after = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": "cu-forged"}),
            &context(&fixture.workspace),
        )
        .await;
    let forged_after_text = forged_after.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        forged_after_text.contains("invalid, expired, or was already used"),
        "{forged_after_text}"
    );
    let confirmed = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let confirmed = match confirmed {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(confirmed.success, "{}", confirmed.content);
    assert_eq!(fixture.mock.lock().clicked.len(), 1);
}

/// Round-17 self-approval pin, tool-level: with the confirmation dialog
/// unanswered, an input action whose screened target is Clear (the dialog's
/// own approve control, e.g. "Allow this once") is still rejected at the
/// gate — the model cannot mint the approval by clicking the dialog.
#[tokio::test]
async fn no_input_executes_while_a_confirmation_dialog_pends() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Pay now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked_text = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked_text.contains("NOT executed"), "{blocked_text}");

    // The dialog is up. A click on a benign-screened control (the approve
    // button the dialog itself renders) must not reach the backend.
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Allow this once".to_string(),
        x: 40,
        y: 40,
        width: 30,
        height: 12,
        secure: false,
        raw_binding: 0,
    });
    let attempt = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 50, "y": 45}),
            &context(&fixture.workspace),
        )
        .await;
    let attempt_text = attempt.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        attempt_text.contains("waiting for the user's confirmation"),
        "{attempt_text}"
    );
    assert!(
        fixture.mock.lock().clicked.is_empty(),
        "the approve click must not execute"
    );
}

// ---------------------------------------------------------------------------
// Observation class
// ---------------------------------------------------------------------------

#[tokio::test]
async fn screenshot_always_attaches_and_reports_geometry() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(result.content.contains("16x16 px"), "{}", result.content);
    assert!(result.content.contains("scale 1.000"), "{}", result.content);
    assert!(
        result
            .metadata
            .as_ref()
            .and_then(|m| m.get("images"))
            .is_some()
    );
}

#[tokio::test]
async fn cursor_position_reports_screenshot_space_after_capture() {
    let (fixture, _restore) = fixture();
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("(7, 9) in screenshot space"), "{text}");
}

// ---------------------------------------------------------------------------
// Layered screening / screening-unavailable passes /
// token binding / capabilities first
// ---------------------------------------------------------------------------

/// P0 regression: mouse_down/mouse_up were once absent from the T3 list,
/// allowing a zero-confirmation click to be decomposed.
#[tokio::test]
async fn mouse_down_up_composition_is_t3_screened() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // The denylist control sits at the cursor (7,9).
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Delete forever".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    for action in ["left_mouse_down", "left_mouse_up"] {
        let result = fixture
            .tool
            .execute(json!({"action": action}), &context(&fixture.workspace))
            .await;
        let text = result.ok().map(|r| r.content).unwrap_or_default();
        if action == "left_mouse_down" {
            assert!(text.contains("NOT executed"), "{action}: {text}");
            assert!(text.contains("confirm_id"), "{action}: {text}");
        } else {
            // The unanswered dialog from the down blocks every further input
            // action from the session: the up is refused at the gate, so the
            // model cannot click its way past its own dialog.
            assert!(
                text.contains("waiting for the user's confirmation"),
                "{action}: {text}"
            );
        }
    }
    assert!(
        !fixture
            .events
            .lock()
            .map(|e| e.clone())
            .unwrap_or_default()
            .is_empty(),
        "confirm_required must have been emitted"
    );
    // Execution-surface assertions: when
    // blocked, down/up must not actually be dispatched (the mock records
    // all five injection surfaces).
    let mock = fixture.mock.lock();
    assert!(
        mock.downed.is_empty(),
        "down must not execute: {:?}",
        mock.downed
    );
    assert!(
        mock.upped.is_empty(),
        "up must not execute: {:?}",
        mock.upped
    );
}

/// Screening being unavailable does not block execution (mainstream
/// position: screening is best-effort category detection, and no product asks
/// for a confirmation over a screening infrastructure failure): a target
/// with an a11y query failure executes as usual without a confirm event; a
/// positive denylist hit still blocks (see the other T3 tests).
#[tokio::test]
async fn a11y_query_error_executes_without_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        !result.content.contains("NOT executed"),
        "an unreadable target must not be gated: {}",
        result.content
    );
    assert_eq!(fixture.mock.lock().clicked.len(), 1, "the click executed");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no confirmation may be requested while screening is unavailable: {events:?}"
    );
}

/// Keyboard input lands on the **focused
/// element**, not at the cursor — when focus is on a password field and the
/// cursor is elsewhere, the old type implementation screened by cursor (found
/// no element) and let the injection through.
#[tokio::test]
async fn focus_on_password_with_cursor_elsewhere_requires_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // Focus is on a password field; no element at all at the cursor (7,9)
    // (element only proves the cursor point is blank).
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXSecureTextField".to_string(),
        name: "Password".to_string(),
        x: 100,
        y: 100,
        width: 5,
        height: 5,
        secure: true,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hunter2"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("password/secure field"), "{text}");
    assert!(fixture.mock.lock().typed.is_empty(), "must not type");

    // key chords are screened by focus too: a consequential control with
    // focus requires confirmation. (The typing leg above left its dialog
    // unanswered; the user's Deny is what lets the next leg proceed.)
    assert!(fixture.shared.deny_newest_pending_for_tests("s-test"));
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Send payment".to_string(),
        x: 100,
        y: 100,
        width: 5,
        height: 5,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "key", "text": "ctrl+s"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("Send payment"), "{text}");
    assert!(fixture.mock.lock().chords.is_empty(), "must not press");
}

/// Only a **positive** hit on the password/secure role confirms: an
/// unreadable focus (query failure) is not a signal — type executes as usual
/// without a confirm event; a focus positively hitting the password role
/// still blocks (two contrasting halves in one test, pin (c)).
#[tokio::test]
async fn unreadable_type_focus_executes_and_password_focus_confirms() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // Focus query fails: does not block execution, no confirm event.
    fixture.mock.lock().focused_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hello"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert_eq!(
        fixture.mock.lock().typed.last().map(String::as_str),
        Some("hello"),
        "an unreadable focus must not block typing"
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no confirmation may be requested while the focus is unreadable: {events:?}"
    );

    // Contrast: focus positively hits the password role → blocked with a
    // confirmation.
    fixture.mock.lock().focused_error = false;
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXSecureTextField".to_string(),
        name: "Password".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: true,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hunter2"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("password/secure field"), "{text}");
    assert_eq!(
        fixture.mock.lock().typed.len(),
        1,
        "only the first type ran"
    );
}

/// Definitively no focused element = nowhere to type; type passes (Ok(None),
/// like Err, is not a confirmation signal; only a positive hit on the
/// password/denylist role blocks — see the other T3 tests).
#[tokio::test]
async fn no_focused_element_allows_typing() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = None;
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hello"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert_eq!(
        fixture.mock.lock().typed.last().map(String::as_str),
        Some("hello")
    );
}

/// Both the drag start and the drop point must be screened (pin (f)): a
/// drop point hitting the denylist (benign start) and a start hitting the
/// denylist (benign drop) both require confirmation.
#[tokio::test]
async fn drag_drop_target_is_screened() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // A benign element covers the (1,1) start point (the start must also be
    // screened and read Clear); the (12,12) drop point hits the denylist.
    fixture.mock.lock().background = vec![benign_element(0, 0, 3, 3)];
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Delete".to_string(),
        x: 10,
        y: 10,
        width: 5,
        height: 5,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 12, "y": 12}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("Delete"), "{text}");
    // When blocked, the drag must not
    // actually be dispatched.
    assert!(
        fixture.mock.lock().drags.is_empty(),
        "drag must not execute"
    );

    // Reverse: the start hits the denylist (benign drop) — blocked as well.
    // (Deny the earlier leg's dialog first: an unanswered dialog rejects all
    // input from the session.)
    assert!(fixture.shared.deny_newest_pending_for_tests("s-test"));
    fixture.mock.lock().background = vec![ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Delete".to_string(),
        x: 0,
        y: 0,
        width: 3,
        height: 3,
        secure: false,
        raw_binding: 0,
    }];
    fixture.mock.lock().element = Some(benign_element(10, 10, 5, 5));
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 12, "y": 12}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("NOT executed"), "{text}");
    assert!(text.contains("Delete"), "{text}");
    assert!(
        fixture.mock.lock().drags.is_empty(),
        "drag must not execute"
    );
}

/// Denial closes the dialog and consumes the pending confirmation — and
/// records NO server-side state (mainstream: decline is model-visible
/// context only). Retrying the denied id fails (the token is spent/unknown,
/// nothing is injected); an identical retry of the SAME action goes through
/// the normal flow again — it emits a fresh confirm_required event and
/// mints a NEW confirm_id.
#[tokio::test]
async fn denied_action_retry_mints_a_fresh_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let first = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        first
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let denied_id = latest_confirm_id(&fixture.events);
    assert!(
        fixture.shared.deny_confirmation(&denied_id),
        "deny must consume the pending"
    );

    // Retrying the denied id: the token is simply invalid and nothing is
    // injected.
    let retry = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": denied_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = retry.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "{text}"
    );
    assert!(fixture.mock.lock().clicked.is_empty());
    assert!(
        !fixture.shared.mint_confirmation(&denied_id),
        "a denied id must not mint"
    );

    // An identical retry of the SAME action is NOT refused server-side: it
    // re-raises the blocking dialog (a fresh confirm_required event, one
    // more than before) — no denial memory.
    let events_before = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let again = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let again_text = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(again_text.contains("NOT executed"), "{again_text}");
    assert!(
        !again_text.contains("denied"),
        "a retry after denial must not be refused: {again_text}"
    );
    let events_after = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert_eq!(
        events_after
            .iter()
            .filter(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
            .count(),
        events_before
            .iter()
            .filter(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
            .count()
            + 1,
        "an identical retry must emit a fresh confirm_required event"
    );
    assert!(fixture.mock.lock().clicked.is_empty());
    let fresh_id = latest_confirm_id(&fixture.events);
    assert_ne!(
        fresh_id, denied_id,
        "a retry after denial must mint a new confirm_id"
    );
    assert!(
        fixture.shared.pending_confirmation(&fresh_id).is_some(),
        "the fresh pending must be live and confirmable"
    );
}

/// Tokens are bound to the action: a confirm_id minted for action A cannot
/// be spent on action B (tool-layer integration).
#[tokio::test]
async fn confirm_token_is_bound_to_the_action() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "button".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let _ = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let confirm_id = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p["confirm_id"].as_str().unwrap_or_default().to_string())
        .expect("confirm event");
    fixture.shared.mint_confirmation(&confirm_id);
    // Replaying a "type" with the click's token — must be rejected.
    let replay = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hi", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = replay.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "{text}"
    );
    assert!(fixture.mock.lock().typed.is_empty());
}

/// mouse_move/scroll are real pointer input and must hold
/// a session grant.
#[tokio::test]
async fn mouse_move_requires_session_grant() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "mouse_move", "x": 3, "y": 4}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("has not granted control"), "{text}");
    assert!(fixture.mock.lock().moved_to.is_empty(), "must not move");
}

/// Capabilities first: a platform without input capability is rejected before
/// the grant gate — no grant prompt, no budget spent.
#[tokio::test]
async fn unsupported_input_platform_is_rejected_before_grant_prompt() {
    let (fixture, _restore) = fixture();
    fixture.mock.lock().no_input_cap = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("input injection is unsupported"), "{text}");
    assert!(
        !text.contains("has not granted control"),
        "must not ask for a grant on an incapable platform: {text}"
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events.iter().any(|(name, _)| name == EVENT_GRANT_REQUIRED),
        "no grant prompt expected, got {events:?}"
    );
    // Capability rejections must leave a trace.
    let records = read_audit_records(&fixture);
    let rejected: Vec<&AuditRecord> = records
        .iter()
        .filter(|r| r.result.as_deref() == Some("rejected") && r.action == "left_click")
        .collect();
    assert_eq!(
        rejected.len(),
        1,
        "the capability-rejected click must leave exactly one audit record: {records:?}"
    );
    assert_eq!(rejected[0].consent, "rejected:capability:input-unsupported");
}

/// The schema enum, the unknown-action error text, and parse_action's
/// dispatch must all agree.
#[tokio::test]
async fn schema_actions_match_parser() {
    let (fixture, _restore) = fixture();
    let schema = fixture.tool.input_schema();
    let enum_values = schema["properties"]["action"]["enum"]
        .as_array()
        .expect("enum");
    let listed: Vec<&str> = enum_values
        .iter()
        .map(|v| v.as_str().expect("string enum entry"))
        .collect();
    assert_eq!(
        listed, SUPPORTED_ACTIONS,
        "schema enum must match SUPPORTED_ACTIONS"
    );
    for action in SUPPORTED_ACTIONS {
        assert!(
            parse_action(&minimal_input(action)).is_ok(),
            "{action} should parse with minimal valid args"
        );
    }
    let err = parse_action(&json!({"action": "bogus"}));
    let text = err.err().map(|e| e.to_string()).unwrap_or_default();
    for action in SUPPORTED_ACTIONS {
        assert!(text.contains(action), "error must list {action}: {text}");
    }
}

/// The `open` launch-form contract is model-facing TEXT — the schema and
/// description are the first guard against the two live-session trap shapes
/// (the `open` launcher as the program, executables inside a bundle;
/// `validate_program` rejects them in code as the second), so the guidance
/// must be present and pinned: a reword that drops the bundle form or
/// softens the prohibition breaks here instead of silently re-opening the
/// trap (a live session stranded its whole input flow behind those shapes
/// when the schema said "a bare name … or an absolute path"). The wording
/// has ONE substance source, [`OPEN_LAUNCH_FORM_RULE`]: the schema embeds
/// it and this test pins the description to it verbatim, so the two
/// always-sent surfaces cannot drift apart.
#[tokio::test]
async fn launch_form_contract_is_pinned_in_the_text() {
    let (fixture, _restore) = fixture();
    let schema = fixture.tool.input_schema();
    let program = schema["properties"]["program"]["description"]
        .as_str()
        .expect("program description");
    // The shared rule, verbatim in the schema:
    assert!(
        program.contains(super::OPEN_LAUNCH_FORM_RULE),
        "the schema must carry the shared launch-form rule: {program}"
    );
    // The load-bearing phrases, pinned against the schema surface itself
    // (a const-only edit cannot silently drop one):
    assert!(
        program.contains("FULL path to a .app bundle"),
        "the schema must name the full bundle path as the macOS form: {program}"
    );
    assert!(
        program.contains("not just the app name"),
        "a bare app name spawns as an executable and fails — must be said: {program}"
    );
    assert!(
        program.contains("/System/Applications/Calculator.app"),
        "the example must be a path that EXISTS on stock macOS (in-box apps \
         live on the sealed system volume, not /Applications): {program}"
    );
    // Each location clause pinned as a distinct phrase ("/Applications" is
    // a substring of "/System/Applications", so a combined contains-check
    // could never catch a dropped clause):
    assert!(
        program.contains("in-box apps live in /System/Applications"),
        "the schema must disclose where in-box apps actually live: {program}"
    );
    assert!(
        program.contains("the system tools in /System/Applications/Utilities"),
        "the schema must disclose the Utilities subfolder: {program}"
    );
    assert!(
        program.contains("user-installed apps in /Applications"),
        "the schema must disclose the user install location: {program}"
    );
    assert!(
        program.contains("on macOS pass the FULL path to a .app bundle"),
        "the rule must scope the bundle form to macOS (elsewhere a bare \
         name is the legitimate form): {program}"
    );
    assert!(
        program.contains("never pass the `open` launcher itself"),
        "the launcher-as-program trap must be forbidden in the schema: {program}"
    );
    assert!(
        program.contains("exit 0 says nothing about the app"),
        "the launcher's misleading exit code must be explained: {program}"
    );
    assert!(
        program.contains("Contents/MacOS binary"),
        "the inner-executable trap must be forbidden in the schema: {program}"
    );
    assert!(
        program.contains("SIGKILL"),
        "the inner-executable failure mode must be named in the schema: {program}"
    );
    assert!(
        program.contains("the launch flow relocates its window into the virtual display"),
        "the schema must attribute the relocation to the launch flow (a \
         best-effort move, not an unconditional outcome): {program}"
    );
    assert!(
        program.contains("on a best-effort basis"),
        "the relocation must be disclosed as best-effort, not an \
         unconditional outcome (the AX move can fail and leave the window \
         on the user's desktop): {program}"
    );
    assert!(
        program.contains("Elsewhere: a bare executable name"),
        "the non-macOS fallback form must be stated: {program}"
    );
    let description = fixture.tool.description();
    assert!(
        description.contains(super::OPEN_LAUNCH_FORM_RULE),
        "the tool description must carry the shared launch-form rule verbatim \
         (single substance source with the schema): {description}"
    );
    assert!(
        description.contains("the `open` action —"),
        "the description must name the action unambiguously, so the \
         parenthetical cannot be read as the launcher: {description}"
    );
    assert!(
        description.contains("elsewhere an executable is spawned directly"),
        "the description must keep the non-macOS spawn rule: {description}"
    );
}

/// The minimal valid arguments for each action (used by the parity test).
fn minimal_input(action: &str) -> Value {
    match action {
        "wait" => json!({"action": "wait", "ms": 1}),
        "element_at_point" => json!({"action": "element_at_point", "x": 1, "y": 2}),
        "mouse_move" => json!({"action": "mouse_move", "x": 1, "y": 2}),
        "scroll" => json!({"action": "scroll", "direction": "down", "amount": 1}),
        "left_click_drag" => {
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 2, "x": 3, "y": 4})
        }
        "type" => json!({"action": "type", "text": "a"}),
        "key" => json!({"action": "key", "text": "a"}),
        "hold_key" => json!({"action": "hold_key", "text": "a", "ms": 10}),
        "open" => json!({"action": "open", "program": "xeyes"}),
        other => json!({"action": other}),
    }
}

// ---------------------------------------------------------------------------
// Confirmation summaries: a plain parameter summary (type N characters); the
// full text goes out via type_preview_full
// ---------------------------------------------------------------------------

/// The Type summary is exactly `type N characters`: no raw text, no
/// fingerprint suffix, no inline preview. For a non-secure target the
/// eligible full text rides `type_preview_full` instead; control characters
/// are the frontend's concern, not the summary's.
#[tokio::test]
async fn type_summary_is_a_plain_character_count() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        // Non-secure denylisted focused element: the action is blocked (T3)
        // but the typing target is NOT a password/secure field.
        role: "AXButton".to_string(),
        name: "Send message".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    // 20 chars, including a control char
    // the old in-summary preview had to escape.
    let text = "hello\u{7}world123456789".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": text}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event carries the action summary");
    // Canonical action name + the English parameter summary under `summary`.
    assert_eq!(payload["action"], "type", "{payload}");
    let summary = payload["summary"].as_str().unwrap_or_default();

    // Exactly the plain character count — no `[fp …]` suffix, nothing else.
    assert_eq!(summary, "type 20 characters", "{summary}");
    // The raw text never rides the dialog summary.
    assert!(!summary.contains("hello"), "{summary}");
    assert!(!summary.contains('\u{7}'), "{summary:?}");
    // Structured typing fields disclose the count and the full preview.
    assert_eq!(payload["text_length"], 20, "{payload}");
    assert_eq!(payload["text_preview"], text, "{payload}");
    assert_eq!(payload["text_preview_truncated"], false, "{payload}");
    // The full text rides type_preview_full for this non-secure target.
    assert_eq!(
        payload["type_preview_full"].as_str(),
        Some(text.as_str()),
        "the expander payload carries the full text: {payload}"
    );
    // Non-execution pin: see the preview tests below.
    assert!(
        fixture.mock.lock().typed.is_empty(),
        "the blocked type must not reach the injection surface"
    );
}

/// For a secure (password) typing target the summary is the masked
/// character count: no plaintext and no full-text preview is ever emitted
/// for it.
#[tokio::test]
async fn type_summary_masks_preview_for_secure_targets() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXSecureTextField".to_string(),
        name: "Password".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: true,
        raw_binding: 0,
    });
    let text = "hunter2secret!".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": text}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event carries the action summary");
    let summary = payload["summary"].as_str().unwrap_or_default();

    // Plaintext must not appear in the summary; the summary is only a
    // character count.
    assert_eq!(summary, "type 14 characters", "{summary}");
    assert!(!summary.contains("hunter2"), "{summary}");
    // Masked target: the count may ride (length only), but no preview of any
    // form and no truncation flag.
    assert_eq!(payload["text_length"], 14, "{payload}");
    assert!(
        payload.get("text_preview").is_none(),
        "secure targets must not carry a preview: {payload}"
    );
    assert_eq!(payload["text_preview_truncated"], false, "{payload}");
    // No full-text preview and no plaintext anywhere in the payload.
    assert!(
        payload.get("type_preview_full").is_none(),
        "secure targets must not carry the full preview: {payload}"
    );
    assert!(
        !serde_json::to_string(&payload)
            .unwrap_or_default()
            .contains("hunter2"),
        "password text must not leak anywhere in the payload: {payload}"
    );
}

// ---------------------------------------------------------------------------
// Audit redaction (single-character chords log only a key count; multi-key
// shortcut chords keep the plaintext)
// ---------------------------------------------------------------------------

/// Single-character chords are audited redacted as `pressed 1 key` — never
/// the character, regardless of the modifier: a password
/// spelled one `alt+x` call at a time would otherwise land in the log as
/// plaintext `keys: alt+x` records; classification is by content, not token
/// position, so duplicate-modifier chords like `shift+shift+h` — which types
/// a capital H — are covered too). Multi-key shortcut chords keep the
/// readable `keys: <chord>` target, and no crypto fields exist in the JSONL.
#[tokio::test]
async fn single_char_key_chord_is_audited_count_only() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    for chord in [
        "p",
        "shift+h",
        "h+shift",
        "shift+shift+h",
        "shift+h+shift",
        "h+shift+shift",
        "ctrl+s",
    ] {
        let result = fixture
            .tool
            .execute(
                json!({"action": "key", "text": chord}),
                &context(&fixture.workspace),
            )
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed for {chord}: {e}"),
        };
        assert!(result.success, "{chord}: {}", result.content);
    }
    // A typing-form hold_key records the held duration on the redacted
    // target (`pressed 1 key held for Nms`).
    let held = fixture
        .tool
        .execute(
            json!({"action": "hold_key", "text": "p", "ms": 10}),
            &context(&fixture.workspace),
        )
        .await;
    let held = match held {
        Ok(r) => r,
        Err(e) => panic!("hold_key execute failed: {e}"),
    };
    assert!(held.success, "{}", held.content);

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    let records = read_audit_records(&fixture);
    let keys: Vec<&AuditRecord> = records.iter().filter(|r| r.action == "key").collect();
    assert_eq!(keys.len(), 7, "seven key calls: {records:?}");
    let holds: Vec<&AuditRecord> = records.iter().filter(|r| r.action == "hold_key").collect();
    assert_eq!(holds.len(), 1, "one hold_key call: {records:?}");

    let typed: Vec<&&AuditRecord> = keys
        .iter()
        .filter(|r| r.target.as_deref() == Some("pressed 1 key"))
        .collect();
    assert_eq!(
        typed.len(),
        7,
        "every single-character chord (any modifier) is audited count-only: {records:?}"
    );
    // No single-character chord keeps a plaintext target — ctrl+s included.
    assert!(
        keys.iter().all(|r| !r
            .target
            .as_deref()
            .unwrap_or_default()
            .starts_with("keys: ")),
        "single-character chords must never log their character: {records:?}"
    );
    // The held typing-form chord carries the held-ms suffix, no character.
    assert_eq!(
        holds[0].target.as_deref(),
        Some("pressed 1 key held for 10ms"),
        "hold_key appends the held duration to the redacted target"
    );
    // No crypto fields exist at all: the audit is a plain log.
    for absent in ["salt", "text_hmac", "text_len", "phase"] {
        assert!(!raw.contains(absent), "{absent} in {raw}");
    }
    // Plaintext of typed-text chords (incl. any shift+char permutation)
    // must never appear in keys: form.
    assert!(!raw.contains("keys: p"));
    assert!(!raw.contains("keys: shift+h"));
    assert!(!raw.contains("keys: h+shift"));
    assert!(!raw.contains("keys: shift+shift+h"));
    assert!(!raw.contains("keys: shift+h+shift"));
    assert!(!raw.contains("keys: h+shift+shift"));
}

/// A chord with character keys
/// (≤4 tokens) spells out text in ≤4-character chunks — the audit logs only
/// the key count (`pressed 4 keys`), never the plaintext. Mixed chords
/// (`p+a+Return`, `esc+h+u+n`) inject their character keys too; the old
/// implementation logged the whole thing as plaintext `keys: <chord>` as long
/// as a named key was mixed in. Pure named-key chords (`Return`) inject no
/// characters and keep the readable `keys: <chord>`.
#[tokio::test]
async fn multi_char_letter_chords_are_audited_as_counts_only() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    for chord in ["p+a+s+s", "h+u+n", "p+a+Return", "esc+h+u+n"] {
        let result = fixture
            .tool
            .execute(
                json!({"action": "key", "text": chord}),
                &context(&fixture.workspace),
            )
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed for {chord}: {e}"),
        };
        assert!(result.success, "{chord}: {}", result.content);
    }
    // A named-key chord is a shortcut/editing action, not spelled text: it
    // keeps the readable plaintext target.
    let named = fixture
        .tool
        .execute(
            json!({"action": "key", "text": "Return"}),
            &context(&fixture.workspace),
        )
        .await;
    let named = match named {
        Ok(r) => r,
        Err(e) => panic!("execute failed for Return: {e}"),
    };
    assert!(named.success, "{}", named.content);

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    assert!(
        !raw.contains("p+a+s+s")
            && !raw.contains("h+u+n")
            && !raw.contains("p+a+Return")
            && !raw.contains("esc+h+u+n"),
        "letter chunks (mixed with named keys or not) must never reach the log as plaintext: {raw}"
    );
    let records = read_audit_records(&fixture);
    let targets: Vec<&str> = records
        .iter()
        .filter(|r| r.action == "key")
        .filter_map(|r| r.target.as_deref())
        .collect();
    assert_eq!(
        targets,
        vec![
            "pressed 4 keys",
            "pressed 3 keys",
            "pressed 3 keys",
            "pressed 4 keys",
            "keys: Return",
        ],
        "any chord carrying a character key logs counts, named keys stay readable: {records:?}"
    );
}

// ---------------------------------------------------------------------------
// Audit fail-open (informational log) / mixed-DPI out-of-bounds guard
// ---------------------------------------------------------------------------

/// The audit is an informational, fail-open log: when the audit directory
/// cannot be created (PINVOU3_HOME points at a plain file), the append
/// fails, the caller warns via eprintln (not captured here), and the action still executes —
/// for every action class.
#[tokio::test]
// ENV_LOCK must be held across the awaits: run() resolves PINVOU3_HOME from
// the process-level env on a spawn_blocking thread, so both the env and the
// lock must live until the test ends (same convention as fixture()).
#[allow(clippy::await_holding_lock)]
async fn audit_unavailable_fails_open_and_actions_still_execute() {
    let _env_lock = crate::platform::paths::tests::ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let previous = std::env::var_os("PINVOU3_HOME");
    let blocker_dir = tempfile::Builder::new()
        .prefix("pinvou3-cu-blocker-")
        .tempdir()
        .expect("temp blocker dir");
    let blocker = blocker_dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"not a directory").expect("write blocker file");
    // SAFETY: holding platform::paths::tests::ENV_LOCK, so env writes are
    // serialized in-process.
    unsafe { std::env::set_var("PINVOU3_HOME", &blocker) };
    // Restore via the fixture's EnvRestore guard: the guard runs even when
    // an assertion (or the awaits) panic, so the overridden env cannot leak
    // into other tests. Declared after env_lock, so the env is restored
    // while the lock is still held.
    let _env_restore = EnvRestore(previous);

    // The workspace is decoupled from the audit directory: it lives in its
    // own temp directory.
    let workspace_dir = tempfile::Builder::new()
        .prefix("pinvou3-cu-nows-")
        .tempdir()
        .expect("temp workspace dir");
    let workspace = workspace_dir.path().to_path_buf();
    let _ = std::fs::create_dir_all(&workspace);

    let shared = Arc::new(ComputerUseShared::new());
    shared.set_enabled(true);
    shared.grant_session("s-test");
    let mock = Arc::new(Mutex::new(MockState::default()));
    let events = Arc::new(StdMutex::new(Vec::new()));
    let mock_for_factory = Arc::clone(&mock);
    let backend = BackendHandle::lazy(move || {
        Ok(Box::new(MockBackend {
            state: mock_for_factory,
        }) as Box<dyn ComputerUseBackend>)
    });
    let tool = ComputerUseTool::with_parts(
        "s-test".to_string(),
        Arc::clone(&shared),
        backend,
        Arc::new(RecordingSink(Arc::clone(&events))),
    );

    // Input class: audit unavailability only degrades to eprintln; the
    // action executes as usual.
    let typed = tool
        .execute(
            json!({"action": "type", "text": "hello"}),
            &context(&workspace),
        )
        .await;
    let typed = match typed {
        Ok(r) => r,
        Err(e) => panic!("type failed: {e}"),
    };
    assert!(typed.success, "{}", typed.content);
    assert_eq!(
        mock.lock().typed.last().map(String::as_str),
        Some("hello"),
        "the action must execute although the audit append failed"
    );

    // Observe class: likewise executes as usual.
    let shot = tool
        .execute(json!({"action": "screenshot"}), &context(&workspace))
        .await;
    let shot = match shot {
        Ok(r) => r,
        Err(e) => panic!("screenshot failed: {e}"),
    };
    assert!(shot.success, "{}", shot.content);
}

/// Mixed-DPI guard: when the cursor is outside the captured monitor,
/// cursor_position does no conversion — it reports the raw input coordinates
/// with warning text attached.
#[tokio::test]
async fn cursor_outside_captured_monitor_reports_input_position_with_warning() {
    let (fixture, _restore) = fixture();
    // The captured monitor spans (-1000,-1000)..(0,0); the cursor (7,9) is on
    // another screen.
    fixture.mock.lock().capture_origin = (-1000, -1000);
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("cursor is at (7, 9) in global input coordinates"),
        "{text}"
    );
    assert!(text.contains("outside the captured monitor"), "{text}");
    assert!(text.contains("warning: cursor is outside"), "{text}");
    assert!(!text.contains("in screenshot space"), "{text}");
}

/// Mixed DPI: when the cursor is outside the captured monitor there is no
/// target to check (never screen with cross-screen junk coordinates) —
/// screening being unavailable does not block execution nor ask for
/// confirmation.
#[tokio::test]
async fn mouse_down_outside_captured_monitor_executes_without_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().capture_origin = (-1000, -1000);
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        !result.content.contains("NOT executed"),
        "an unlocatable cursor must not be gated: {}",
        result.content
    );
    assert_eq!(fixture.mock.lock().downed.len(), 1, "the down executed");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no confirmation may be requested while the target cannot be located: {events:?}"
    );
}

/// Retina-style mixed-DPI regression: capture 200x200 device pixels
/// with input_scale 0.5 (i.e. a 100x100-point monitor). cursor_position
/// reports input coordinates directly:
/// - Cursor at input (60,40) (inside the capture) → the coordinate-less down
///   screens at (60,40), hits a denylist control, and is blocked;
/// - Cursor at input (150,40) (outside the input rect [0,100)) → no target
///   to check; the action executes as usual with zero confirm events;
///   cursor_position reports the raw input coordinates with a warning;
/// - Cursor back at (60,40) → cursor_position reports the exact screenshot
///   coordinates (120, 80) (input_to_shot's ×2 inverse conversion).
#[tokio::test]
async fn retina_input_space_cursor_screens_inside_and_reports_exact_coords() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    {
        let mut mock = fixture.mock.lock();
        mock.capture_size = (200, 200);
        mock.input_scale = (0.5, 0.5);
    }
    // Establish the scale map (shot 200x200; input coordinates = screenshot
    // coordinates × 0.5).
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;

    // A consequential control sits at the cursor (60,40): the coordinate-less
    // down must screen at the input point (60,40).
    fixture.mock.lock().cursor = (60, 40);
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 50,
        y: 30,
        width: 20,
        height: 20,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked_text = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked_text.contains("NOT executed"), "{blocked_text}");
    assert!(
        fixture.mock.lock().downed.is_empty(),
        "a blocked down must not inject"
    );

    // The cursor (150,40) is outside the captured monitor's input rect: no
    // screening, executes, zero confirmations. (Deny the blocked down's
    // dialog first — an unanswered dialog rejects all input.)
    assert!(fixture.shared.deny_newest_pending_for_tests("s-test"));
    fixture.mock.lock().cursor = (150, 40);
    let executed = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let executed = match executed {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(executed.success, "{}", executed.content);
    assert_eq!(fixture.mock.lock().downed.len(), 1, "the down executed");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert_eq!(
        events
            .iter()
            .filter(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
            .count(),
        1,
        "only the blocked down may raise a confirmation: {events:?}"
    );

    // With the cursor outside the rect, cursor_position reports input
    // coordinates + a warning, not screenshot coordinates.
    let outside = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let outside_text = outside.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        outside_text.contains("cursor is at (150, 40) in global input coordinates"),
        "{outside_text}"
    );
    assert!(
        outside_text.contains("outside the captured monitor"),
        "{outside_text}"
    );
    assert!(
        !outside_text.contains("in screenshot space"),
        "{outside_text}"
    );

    // Cursor back at (60,40): converted exactly to the screenshot coordinates
    // (120, 80).
    fixture.mock.lock().cursor = (60, 40);
    let inside = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let inside_text = inside.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        inside_text.contains("cursor is at (120, 80) in screenshot space"),
        "{inside_text}"
    );
}

// ---------------------------------------------------------------------------
// Chords never get a form-based confirmation /
// mouse_move·scroll are not screened
// ---------------------------------------------------------------------------

/// Chords never require a confirmation (pin (d)): chord editing is
/// reversible and no mainstream product gates by chord shape. No matter the
/// modifier combination (cmd+delete, ctrl+Enter, shift+delete…), key executes
/// directly; denylist/password screening of the focused element still applies
/// (see the other T3 tests).
#[tokio::test]
async fn key_chords_never_require_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // Focus is an ordinary text area (denylist verdict Clear) — the old
    // position would have blocked it by chord semantics.
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXTextArea".to_string(),
        name: String::new(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    for chord in [
        "cmd+delete",
        "ctrl+backspace",
        "meta+Enter",
        "ctrl+Enter",
        // The old shift-involved verdict is gone too: shift+delete executes
        // directly.
        "shift+delete",
        "shift+Backspace",
        // Ordinary keys (the main text-editing path) execute directly as
        // before.
        "Return",
        "Delete",
        "Backspace",
        "shift+Return",
    ] {
        let result = fixture
            .tool
            .execute(
                json!({"action": "key", "text": chord}),
                &context(&fixture.workspace),
            )
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed for {chord}: {e}"),
        };
        assert!(result.success, "{chord}: {}", result.content);
        assert!(
            !result.content.contains("NOT executed"),
            "{chord} must not require confirmation: {}",
            result.content
        );
    }
    assert_eq!(
        fixture.mock.lock().chords.len(),
        10,
        "every chord must reach the injection"
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no chord may raise a confirmation: {events:?}"
    );
}

/// mouse_move and scroll never require a confirmation (pin (e)): hover and
/// scroll have no action consequences, consistent with mainstream products —
/// they execute even when the landing point/target sits on a denylist
/// control; the same applies to a move while the left button is held
/// (held-move re-screening was removed; drag screening is fixed at the Drag
/// action's start + end points).
#[tokio::test]
async fn mouse_move_and_scroll_never_require_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // The denylist control "Pay" covers the cursor (7,9) and the whole
    // screenshot: scroll / mouse_move execute as usual.
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Pay".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    for input in [
        json!({"action": "scroll", "direction": "down", "amount": 2}),
        json!({"action": "scroll", "direction": "down", "amount": 1, "x": 3, "y": 4}),
    ] {
        let result = fixture
            .tool
            .execute(input, &context(&fixture.workspace))
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed: {e}"),
        };
        assert!(result.success, "{}", result.content);
        assert!(
            !result.content.contains("NOT executed"),
            "scroll must not require confirmation: {}",
            result.content
        );
    }
    assert_eq!(
        fixture.mock.lock().scrolled.len(),
        2,
        "both scrolls reached the injection"
    );
    let result = fixture
        .tool
        .execute(
            json!({"action": "mouse_move", "x": 3, "y": 4}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        !result.content.contains("NOT executed"),
        "mouse_move must not require confirmation: {}",
        result.content
    );
    let moves_before_held = fixture.mock.lock().moved_to.len();

    // A move while the left button is held (effectively a drag) likewise only
    // executes — no re-screening. The down needs the cursor point to screen
    // Clear: place a benign element first, then swap in a denylist control.
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let down = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let down_text = down.ok().map(|r| r.content).unwrap_or_default();
    assert!(down_text.contains("mouse button is down"), "{down_text}");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Trash".to_string(),
        x: 10,
        y: 10,
        width: 5,
        height: 5,
        secure: false,
        raw_binding: 0,
    });
    let held_move = fixture
        .tool
        .execute(
            json!({"action": "mouse_move", "x": 12, "y": 12}),
            &context(&fixture.workspace),
        )
        .await;
    let held_text = held_move.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        held_text.contains("mouse moved to"),
        "a held move must execute without confirmation: {held_text}"
    );
    // up: the cursor (7,9) is not inside the Trash rect → Clear → executes.
    let up = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_up"}),
            &context(&fixture.workspace),
        )
        .await;
    let up_text = up.ok().map(|r| r.content).unwrap_or_default();
    assert!(up_text.contains("mouse button is up"), "{up_text}");
    assert_eq!(
        fixture.mock.lock().moved_to.len(),
        moves_before_held + 1,
        "exactly the held move injected past the first hover"
    );

    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no scroll/move may raise a confirmation: {events:?}"
    );
}

/// The denylist narrowed to consequence categories (pin (a)): generic
/// affirmatives (OK/Continue/Run) get no confirmation and execute directly;
/// consequence-category words (Pay/Delete/Submit/Accept) still block and ask
/// for confirmation.
#[tokio::test]
async fn trimmed_denylist_affirmatives_execute_and_consequences_confirm() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");

    // Generic affirmatives: execute directly.
    for name in ["OK", "Continue", "Run"] {
        fixture.mock.lock().element = Some(ElementInfo {
            name_screening_hit: false,
            role: "AXButton".to_string(),
            name: name.to_string(),
            x: 0,
            y: 0,
            width: 16,
            height: 16,
            secure: false,
            raw_binding: 0,
        });
        let result = fixture
            .tool
            .execute(
                json!({"action": "left_click", "x": 5, "y": 5}),
                &context(&fixture.workspace),
            )
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed for {name}: {e}"),
        };
        assert!(result.success, "{name}: {}", result.content);
        assert!(
            !result.content.contains("NOT executed"),
            "\"{name}\" must not require confirmation: {}",
            result.content
        );
    }
    assert_eq!(
        fixture.mock.lock().clicked.len(),
        3,
        "all affirmative-label clicks executed"
    );

    // Consequence-category words: block + confirm event.
    for name in ["Pay", "Delete", "Submit", "Accept"] {
        fixture.mock.lock().element = Some(ElementInfo {
            name_screening_hit: false,
            role: "AXButton".to_string(),
            name: name.to_string(),
            x: 0,
            y: 0,
            width: 16,
            height: 16,
            secure: false,
            raw_binding: 0,
        });
        let result = fixture
            .tool
            .execute(
                json!({"action": "left_click", "x": 5, "y": 5}),
                &context(&fixture.workspace),
            )
            .await;
        let text = result.ok().map(|r| r.content).unwrap_or_default();
        assert!(text.contains("NOT executed"), "{name}: {text}");
        assert!(text.contains("confirm_id"), "{name}: {text}");
        // Deny so the next consequence word can raise its own fresh dialog:
        // an unanswered dialog rejects all input from the session.
        assert!(
            fixture.shared.deny_newest_pending_for_tests("s-test"),
            "{name}: expected an answerable dialog"
        );
    }
    assert_eq!(
        fixture.mock.lock().clicked.len(),
        3,
        "no consequence-labeled click may execute"
    );
}

// ---------------------------------------------------------------------------
// Revoke/stop must terminate the persistent OS-level
// grant (registry → release_os_grant)
// ---------------------------------------------------------------------------

/// Revoke triggers an emergency release via the registry (a detached thread,
/// waited on by polling): the physical left button is released first, then
/// the backend's persistent OS-level grant is closed (worker channel
/// serialization guarantees this order). The registration is kept (cleanup is
/// idempotent; a session granted again must still be reachable by a later
/// global stop); a live tool unregisters via Drop's
/// `release_and_unregister`. The Wayland portal session thereby ends with the
/// user's "stop control" instead of living until process exit.
#[tokio::test]
async fn emergency_release_keeps_registration_releases_button_then_os_grant() {
    let (fixture, _restore) = fixture();
    assert!(
        fixture.shared.backends.contains("s-test"),
        "tool construction must register its backend handle"
    );
    // Start the backend first: cleanup of a never-started handle takes the
    // Pending fast path (nothing was ever injected, nothing to release), so
    // this contract test needs a backend that actually ran.
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    fixture.shared.backends.emergency_release("s-test");
    assert!(
        fixture.shared.backends.contains("s-test"),
        "emergency_release must keep the registration (only tool Drop unregisters)"
    );
    // Phase one: the physical left button release reaches the backend first.
    let mut upped = false;
    for _ in 0..300 {
        if !fixture.mock.lock().upped.is_empty() {
            upped = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(upped, "emergency_mouse_up must reach the backend");
    // Phase two: the OS-level grant close arrives afterwards (channel
    // serialization: released can only be incremented after the mouse_up
    // request has finished executing).
    let mut released = false;
    for _ in 0..300 {
        if fixture.mock.lock().released > 0 {
            released = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(released, "release_os_grant must reach the backend");
    let mock = fixture.mock.lock();
    // All three buttons released one by one (the documented contract of
    // emergency_mouse_up, see backend.rs).
    assert_eq!(
        mock.upped,
        vec![MouseButton::Left, MouseButton::Right, MouseButton::Middle]
    );
    assert!(
        !mock.released_before_up,
        "the OS-grant close must never precede the physical releases"
    );
}

/// Tool drop goes through the emergency release: the physical left button
/// and the OS-level grant are cleaned up together (a model that pressed the
/// left button and died must not leave the user's machine in a held-drag
/// state), and the registration is removed.
#[tokio::test]
async fn dropping_the_tool_releases_the_button_and_os_grant() {
    let (fixture, _restore) = fixture();
    assert!(fixture.shared.backends.contains("s-test"));
    // Pending fast path: a never-started handle's cleanup is a no-op, so the
    // drop-cleanup contract needs a backend that actually ran.
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    drop(fixture.tool);
    let mut done = false;
    for _ in 0..300 {
        let mock = fixture.mock.lock();
        if mock.released > 0 && !mock.upped.is_empty() {
            done = true;
            break;
        }
        drop(mock);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(done, "tool drop must release button + OS grant");
    assert!(
        !fixture.shared.backends.contains("s-test"),
        "tool drop must unregister its backend handle"
    );
}

/// Tool drop unregisters: otherwise the registry handle would pin the worker
/// thread (and its portal session) until process exit.
#[tokio::test]
async fn dropping_the_tool_unregisters_its_backend_handle() {
    let (fixture, _restore) = fixture();
    assert!(fixture.shared.backends.contains("s-test"));
    drop(fixture.tool);
    assert!(
        !fixture.shared.backends.contains("s-test"),
        "tool drop must unregister its backend handle"
    );
}

/// Session end = the engine reclaiming the tool
/// (Drop). Drop must revoke this session's grant and wipe its consent
/// artifacts (pending confirmations, minted tokens) — consent state must not
/// outlive the tool holding it; other sessions' grants and artifacts are
/// unaffected.
#[tokio::test]
async fn dropping_the_tool_revokes_the_grant_and_consent_artifacts() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.shared.grant_session("s-other");
    let summary = "left click x1 at Some((5, 5))";
    let own_token = fixture
        .shared
        .new_pending_confirmation("s-test", summary, "Buy now", 0, 0)
        .expect("pending registered");
    assert!(fixture.shared.mint_confirmation(&own_token));
    let other_token = fixture
        .shared
        .new_pending_confirmation("s-other", summary, "Buy now", 0, 0)
        .expect("pending registered");
    assert!(fixture.shared.mint_confirmation(&other_token));

    drop(fixture.tool);

    // This session: the grant and all consent artifacts are wiped.
    assert!(!fixture.shared.has_active_grant("s-test"));
    assert_eq!(
        fixture.shared.begin_input_action("s-test"),
        Err(GuardRejection::GrantRequired)
    );
    assert!(
        fixture
            .shared
            .peek_confirmation(&own_token, "s-test", summary, 0)
            .is_none(),
        "tool drop must wipe the session's minted approval tokens"
    );
    // Other sessions: grants and artifacts kept intact.
    assert!(fixture.shared.has_active_grant("s-other"));
    assert!(
        fixture
            .shared
            .peek_confirmation(&other_token, "s-other", summary, 0)
            .is_some(),
        "tool drop must not touch other sessions' consent artifacts"
    );
}

// ---------------------------------------------------------------------------
// Regression: element-free targets screen Clear / approved tokens spend
// directly / stable audit error code
// ---------------------------------------------------------------------------

/// Latest confirm_id from the most recent confirm_required event.
fn latest_confirm_id(events: &Arc<StdMutex<Vec<(String, Value)>>>) -> String {
    events
        .lock()
        .map(|e| e.clone())
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p["confirm_id"].as_str().unwrap_or_default().to_string())
        .expect("confirm event")
}

/// Regression: a target point with no a11y element screens Clear — unnamed
/// targets are everywhere on real desktops (canvas, hover targets, custom
/// widgets) and the denylist is name-based, so an absent name is not a red
/// flag. The click executes without any confirmation; a query *error* also
/// screens Clear (see `a11y_query_error_executes_without_confirmation`).
#[tokio::test]
async fn click_without_a11y_element_executes_without_confirmation() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // No element at all at the (5,5) target.
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        !result.content.contains("NOT executed"),
        "an unnamed target must not be gated: {}",
        result.content
    );
    assert_eq!(fixture.mock.lock().clicked.len(), 1, "the click executed");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == EVENT_CONFIRM_REQUIRED),
        "no confirmation may be requested for an unnamed target: {events:?}"
    );
}

/// A granted token still spends when the target stopped being consequential.
///
/// The spend path re-screens (see
/// `approved_token_is_refused_on_a_different_target`), but a re-screen that
/// comes back Clear is not a mismatch: executing is exactly what an
/// unapproved run would already do at that point, so the approval is simply
/// spent and no second dialog is raised. This is the arm that keeps the
/// re-screen from turning every benign change in the world into a
/// confirmation loop. The token is single-use afterwards.
#[tokio::test]
async fn approved_token_spends_when_the_target_screens_clear() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // The world changed: the target point now holds a benign element, so the
    // spend-time re-screen returns Clear and the approval executes.
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let replay = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = replay.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        !text.contains("NOT executed"),
        "a granted token must proceed to execution: {text}"
    );
    assert_eq!(fixture.mock.lock().clicked.len(), 1);
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    assert_eq!(
        events
            .iter()
            .filter(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
            .count(),
        1,
        "spending must not re-request confirmation: {events:?}"
    );

    // Single-use: a further replay with the spent token is rejected.
    let again = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "{text}"
    );
    assert_eq!(fixture.mock.lock().clicked.len(), 1, "nothing more ran");
}

/// Regression: the T3 "confirmation required" error is audited with only
/// the stable code in the error field — the element label (on-screen
/// content) must not reach the audit record; the model still receives the
/// full message.
#[tokio::test]
async fn t3_confirmation_error_is_audited_as_stable_code() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    // The model receives the full message (element label included).
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("Buy now"), "{text}");
    assert!(text.contains("NOT executed"), "{text}");

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    let records = read_audit_records(&fixture);
    assert_eq!(records.len(), 1, "one record per call: {records:?}");
    assert_eq!(records[0].result.as_deref(), Some("error"));
    assert_eq!(records[0].action, "left_click");
    assert_eq!(records[0].consent, "input:session-grant");
    assert_eq!(
        records[0].error.as_deref(),
        Some(T3_CONFIRM_REQUIRED_ERROR),
        "audit error field must be the stable code"
    );
    // The element label must not appear anywhere in the audit record.
    assert!(!raw.contains("Buy now"), "element label leaked to audit");
}

/// Audit integration: after the full approval flow of "mint a
/// pending → the user approves (mint) → execute with the confirmation (with
/// a follow-up screenshot)", the confirmed record in the session JSONL
/// satisfies the redaction contract: consent contains "t3-confirmed", target
/// is the count/coords form (coordinate parameters only, no element label
/// text), and the screenshot record carries the sha256 field.
#[tokio::test]
async fn approved_click_audit_record_meets_the_redaction_contract() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });

    // Mint: the blocked click raises one pending.
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        blocked
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // Spend: the approved click executes and attaches a fresh screenshot.
    let approved = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 5, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let approved = match approved {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(approved.success, "{}", approved.content);

    let log = AuditLog::for_session("s-test").expect("audit log for session");
    let raw = std::fs::read_to_string(log.path()).expect("audit jsonl exists");
    let records = read_audit_records(&fixture);
    let confirmed: Vec<&AuditRecord> = records
        .iter()
        .filter(|r| r.consent.contains("t3-confirmed"))
        .collect();
    assert_eq!(
        confirmed.len(),
        1,
        "exactly one t3-confirmed record: {records:?}"
    );
    let record = confirmed[0];
    // The target is the count/coords form: coordinates only, never the
    // screened element's label text.
    assert_eq!(
        record.target.as_deref(),
        Some("left click x1 at Some((5, 5))"),
        "target must be the parameter summary: {record:?}"
    );
    assert_eq!(record.result.as_deref(), Some("ok"), "{record:?}");
    // The attached screenshot rides as sha256 + path, never pixels.
    let sha = record.screenshot_sha256.as_deref().unwrap_or_default();
    assert_eq!(sha.len(), 64, "sha256 field must be present: {record:?}");
    assert!(record.screenshot_path.is_some(), "{record:?}");
    // The element label (on-screen content) never reached the log at all.
    assert!(!raw.contains("Buy now"), "element label leaked: {raw}");
}

// ---------------------------------------------------------------------------
// Regression: failed drag releases a held left button / full type preview
// in the confirm event
// ---------------------------------------------------------------------------

/// Regression: a failed drag must not leave the physical left button stuck
/// held when this tool pressed it earlier — the tool issues a best-effort
/// release, clears the held state, and tells the model to verify.
#[tokio::test]
async fn failed_drag_releases_a_held_left_button() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // A benign element covers the cursor (7,9): the down executes and the
    // tool records the held state.
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let down = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let down_text = down.ok().map(|r| r.content).unwrap_or_default();
    assert!(down_text.contains("mouse button is down"), "{down_text}");

    // The drag now fails at the backend.
    fixture.mock.lock().drag_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("computer use action failed"), "{text}");
    assert!(text.contains("drag backend failed"), "{text}");
    assert!(
        text.contains("best-effort mouse-button release"),
        "the model must be told about the safety-net release: {text}"
    );
    assert_eq!(
        fixture.mock.lock().upped,
        vec![MouseButton::Left],
        "exactly one best-effort left-button release"
    );

    // The held state must be cleared: a second failing drag must NOT issue
    // another best-effort release (the safety net only releases a button the
    // tool itself pressed, and that state was consumed by the first release).
    fixture.mock.lock().element = None;
    let again = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    let again_text = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        again_text.contains("drag backend failed"),
        "the second drag must fail at the backend again: {again_text}"
    );
    assert_eq!(
        fixture.mock.lock().upped,
        vec![MouseButton::Left],
        "exactly one best-effort release: the held state was cleared by the first"
    );
}

/// The held-button flag must track backend truth: a click completes
/// press+release internally, so a left_click after left_mouse_down clears
/// the flag and a later FAILED drag must not issue a best-effort release —
/// the spurious release would lift a button the tool no longer holds, i.e. a
/// button the USER is physically holding.
#[tokio::test]
async fn click_clears_the_held_flag_so_failed_drag_spares_the_button() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let down = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        down.ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("mouse button is down"),
        "setup: the press must execute"
    );

    // The click consumes the press: the button is physically up again.
    let click = fixture
        .tool
        .execute(
            json!({"action": "left_click"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        click
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("click executed"),
        "setup: the click must execute: {}",
        fixture.mock.lock().clicked.len()
    );

    // The drag fails at the backend; with the flag cleared by the click, the
    // safety net must NOT fire.
    fixture.mock.lock().drag_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 5, "y": 5}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("drag backend failed"),
        "setup: the drag must fail at the backend"
    );
    assert!(
        fixture.mock.lock().upped.is_empty(),
        "no best-effort release may fire for a button the tool did not hold: {:?}",
        fixture.mock.lock().upped
    );
}

/// Keyboard T3 screening must not depend on capture availability: type/key
/// screen through the FOCUSED element only, so a broken capture path (e.g.
/// macOS Accessibility granted without Screen Recording) must not stop
/// typing with the auto-capture error (round-15 finding: the shared
/// auto-capture condition hard-failed keyboard actions when no screenshot
/// existed yet).
#[tokio::test]
async fn broken_capture_does_not_block_keyboard_actions() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().capture_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hello"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("typed 5"),
        "the action must succeed without a ScaleMap: {text}"
    );
    // The follow-up capture still degrades to its documented warning; the
    // auto-capture error must not be the action's outcome.
    assert!(
        text.contains("post-action capture failed"),
        "the post-action capture failure must degrade to the documented warning: {text}"
    );
    assert_eq!(
        fixture.mock.lock().typed,
        vec!["hello".to_string()],
        "the typing must execute without a ScaleMap"
    );
}

/// The confirm event carries the full typed text (`type_preview_full`) for
/// long, non-secure type actions so the frontend can offer a "show full
/// text" expander instead of a blind 12-char preview.
#[tokio::test]
async fn confirm_event_carries_full_type_preview_for_long_non_secure_text() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // Non-secure denylisted focused element: the action is blocked (T3) but
    // the typing target is NOT a password/secure field.
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Send message".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let text = "this paragraph is long enough to be truncated in the summary".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": text}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event");
    assert_eq!(
        payload["type_preview_full"].as_str(),
        Some(text.as_str()),
        "full text must ride the confirm event: {payload}"
    );
    // The dialog summary stays a plain character count (the expander is the
    // full view), with the structured typing fields alongside it.
    let summary = payload["summary"].as_str().unwrap_or_default();
    assert_eq!(
        summary,
        format!("type {} characters", text.chars().count()),
        "summary must be the parameter summary: {payload}"
    );
    assert_eq!(payload["text_length"], text.chars().count(), "{payload}");
    assert_eq!(payload["text_preview"], text, "{payload}");
    assert_eq!(payload["text_preview_truncated"], false, "{payload}");
    // Blocked-type non-execution is pinned here too: the
    // event assertions alone would stay green if the blocked path began
    // injecting before raising the confirmation.
    assert!(
        fixture.mock.lock().typed.is_empty(),
        "the blocked type must not reach the injection surface"
    );
}

/// Short type texts DO ride `type_preview_full`: the
/// dialog would otherwise show only "type 2 characters" — approving a
/// length with zero visible content is not informed consent. The old
/// 12-char lower bound was stale logic from the removed inline preview.
#[tokio::test]
async fn confirm_event_carries_full_type_preview_even_for_short_text() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Send message".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hi"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event");
    assert_eq!(
        payload.get("type_preview_full").and_then(|v| v.as_str()),
        Some("hi"),
        "short non-secure text must carry the full preview: {payload}"
    );
}

// ---------------------------------------------------------------------------
// Regressions: cursor moving/unreadable does not block an approved token /
// token binding at summary granularity / injection-surface execution
// assertions
// ---------------------------------------------------------------------------

/// Moving the pointer does not invalidate an approval **while the target is
/// unchanged**: the token is bound to the approved element, not to the cursor
/// origin, so a pointer that drifts within (or back onto) the same control
/// still spends. The redirect case — a pointer moved onto a *different*
/// consequential control — is pinned by
/// [`approved_token_is_refused_on_a_different_target`].
#[tokio::test]
async fn approved_cursor_action_spends_even_after_the_pointer_moved() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // The cursor defaults to (7,9), covered by a consequential target → the
    // down is blocked and a pending minted.
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        blocked
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // Replay after the cursor moved: the token is bound only to the session
    // and the summary; the injection executes as usual.
    fixture.mock.lock().cursor = (3, 4);
    let spend = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let spend = match spend {
        Ok(r) => r,
        Err(e) => panic!("spend execute failed: {e}"),
    };
    assert!(spend.success, "{}", spend.content);
    assert_eq!(
        fixture.mock.lock().downed.len(),
        1,
        "cursor movement after approval must not block the approved action"
    );
    // Single-use: the token has been spent.
    let again = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "{text}"
    );
    assert_eq!(fixture.mock.lock().downed.len(), 1, "nothing more ran");
}

/// A drag's approval is bound to **both** of its screened points.
///
/// `left_click_drag` screens its start and its drop point, but only one of
/// them needs to hit for the dialog to appear. Binding the approval to the
/// hitting point alone would leave the other end free: a model could get a
/// drag approved while the drop point was innocuous, then let the page swap a
/// destructive control in under it and replay the same call — the start still
/// matches, the token spends, and the drop lands somewhere the user never saw.
/// The hit label therefore names every screened point in order, so a change at
/// either end fails the spend-time comparison.
#[tokio::test]
async fn approved_drag_is_refused_when_the_drop_target_changed() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    let start = ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Delete file".to_string(),
        x: 0,
        y: 0,
        width: 4,
        height: 4,
        secure: false,
        raw_binding: 0,
    };
    let benign_drop = ElementInfo {
        name_screening_hit: false,
        role: "AXGroup".to_string(),
        name: "Documents".to_string(),
        x: 12,
        y: 12,
        width: 4,
        height: 4,
        secure: false,
        raw_binding: 0,
    };
    fixture.mock.lock().background = vec![start.clone(), benign_drop];

    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 13, "y": 13}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        blocked.contains("Delete file") && blocked.contains("Documents"),
        "the dialog must name both screened ends: {blocked}"
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // The user approved dropping onto "Documents". The drop target is now a
    // different control; the start is untouched.
    fixture.mock.lock().background = vec![
        start.clone(),
        ElementInfo {
            name_screening_hit: false,
            role: "AXButton".to_string(),
            name: "Trash".to_string(),
            x: 12,
            y: 12,
            width: 4,
            height: 4,
            secure: false,
            raw_binding: 0,
        },
    ];
    let redirected = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 1, "x": 13, "y": 13,
                   "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = redirected.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("NOT executed"),
        "a changed drop target must not inject: {text}"
    );
    assert!(
        text.contains("Trash"),
        "the fresh confirmation must name the new drop target: {text}"
    );
    assert!(
        fixture.mock.lock().drags.is_empty(),
        "no drag may reach the backend once the drop target changed"
    );
}

/// The deny race at the spend window, at tool level.
///
/// `consume_confirmation` reports whether the token was actually spent, and
/// neither spend arm in the tool may execute when it reports false: a Deny
/// landing between the peek and the consume ("approve → changed my mind"
/// while the re-screen's a11y queries run) is a retracted approval. The
/// guard-side unit test pins the report; this pins the tool's use of it —
/// the injection surface itself, which no guard test can see. The mock's
/// `deny_confirm_via` hook denies the live pending from inside
/// `element_at_point`, i.e. exactly inside that window.
#[tokio::test]
async fn deny_during_the_rescreen_stops_the_tool_spend() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    let target = ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    };
    fixture.mock.lock().element = Some(target.clone());
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked.contains("Buy now"), "{blocked}");
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // The user approved "Buy now" and the target is unchanged — the spend
    // would normally go through. But during the re-screen the user hits Deny.
    let shared = Arc::clone(&fixture.shared);
    let pending_id = confirm_id.clone();
    fixture.mock.lock().deny_confirm_via = Some(Arc::new(move |_hook_arg| {
        shared.deny_confirmation(&pending_id)
    }));
    let denied = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = denied.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("denied by the user"),
        "the spend must report the retracted approval: {text}"
    );
    assert!(
        fixture.mock.lock().downed.is_empty(),
        "no injection may reach the backend over a retracted approval"
    );

    // Same race through the CLEAR arm, on the same fixture (fixture() holds
    // the env lock for the test's lifetime; a second call would deadlock):
    // the next pending's approved control disappears — the re-screen comes
    // back Clear, so without the race the carried token would simply be
    // spent and the action executed. A Deny landing during that re-screen
    // must stop it all the same — this is the second abort site.
    fixture.mock.lock().deny_confirm_via = None;
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked.contains("Buy now"), "{blocked}");
    let clear_confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&clear_confirm_id));

    // The approved control disappears — the re-screen now comes back Clear —
    // and the user denies during it. The tool must abort, not spend.
    fixture.mock.lock().deny_confirm_via = Some(Arc::new({
        let shared = Arc::clone(&fixture.shared);
        let pending_id = clear_confirm_id.clone();
        move |_hook_arg| shared.deny_confirmation(&pending_id)
    }));
    fixture.mock.lock().element = None;
    let denied_clear = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": clear_confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = denied_clear.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("denied by the user"),
        "a Clear re-screen must not spend a retracted approval: {text}"
    );
    assert!(
        fixture.mock.lock().downed.is_empty(),
        "the Clear arm must not inject over a retracted approval either"
    );
}

/// An approval may not be redirected onto a different consequential target.
///
/// The action's own parameters do not pin a target: `left_mouse_down` carries
/// no coordinates, so its summary and content hash are identical wherever the
/// cursor happens to be. With the token bound to the session/summary/content
/// only, a model could get the user to approve a benign-looking control, then
/// move the cursor — `mouse_move` is Input class but is never screened — onto
/// a destructive one and replay the same call with the `confirm_id`. The
/// spend path therefore re-screens the current target and refuses a token
/// whose approved element does not match, raising a fresh confirmation that
/// names what is actually under the pointer now.
#[tokio::test]
async fn approved_token_is_refused_on_a_different_target() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked.contains("Buy now"), "{blocked}");
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // The user approved "Buy now". The model now moves the pointer onto a
    // different consequential control and replays the identical call.
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Transfer all funds".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let redirected = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = redirected.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("NOT executed"),
        "the redirected spend must not inject: {text}"
    );
    assert!(
        text.contains("Transfer all funds"),
        "the fresh confirmation must name the real target: {text}"
    );
    assert!(
        text.contains("was NOT spent"),
        "the model must be told the token was kept: {text}"
    );
    assert!(
        fixture.mock.lock().downed.is_empty(),
        "no injection may reach the backend on a redirected spend"
    );

    // The refusal left a fresh dialog on screen, which blocks input from
    // every session until it is answered. The user denies it.
    let fresh_id = latest_confirm_id(&fixture.events);
    assert_ne!(fresh_id, confirm_id, "a fresh confirmation must be minted");
    assert!(fixture.shared.deny_confirmation(&fresh_id));

    // The original token was kept, so a correct retry on the approved target
    // still spends it — a wrong attempt must not burn the user's approval.
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let replay = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let replay = match replay {
        Ok(r) => r,
        Err(e) => panic!("replay execute failed: {e}"),
    };
    assert!(replay.success, "{}", replay.content);
    assert_eq!(fixture.mock.lock().downed.len(), 1);
}

/// The replay comparison binds the **raw** identity, not just the display
/// line: `ElementInfo::name` is sanitized and truncated to 80 chars, so two
/// different elements can render the identical consent label (payloads
/// differing only past the truncation tail, or only in characters
/// sanitization rewrites). A token approved on one must not spend on its
/// display-identical twin — and must still spend on the original.
#[tokio::test]
async fn approved_token_is_refused_on_a_display_identical_twin() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // Two raw names that sanitize and truncate to the same 80-char display
    // line but differ past the truncation tail.
    let raw_a = format!("Buy now{}", "a".repeat(100));
    let raw_b = format!("Buy now{}!", "a".repeat(100));
    assert_eq!(
        platform::sanitize_name(&raw_a, platform::MAX_NAME_CHARS),
        platform::sanitize_name(&raw_b, platform::MAX_NAME_CHARS),
        "test setup: the twins must share the display line"
    );
    let mut element = ElementInfo {
        name_screening_hit: true,
        role: "AXButton".to_string(),
        name: platform::sanitize_name(&raw_a, platform::MAX_NAME_CHARS),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 111,
    };
    fixture.mock.lock().element = Some(element.clone());
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    let blocked = blocked.ok().map(|r| r.content).unwrap_or_default();
    assert!(blocked.contains("Buy now"), "{blocked}");
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // The user approved the original. The model swaps in the twin — same
    // display line, different raw element — and replays the identical call.
    element.name = platform::sanitize_name(&raw_b, platform::MAX_NAME_CHARS);
    element.raw_binding = 222;
    fixture.mock.lock().element = Some(element);
    let twin = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = twin.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("was NOT spent"),
        "the twin spend must be refused even though the label matches: {text}"
    );
    assert!(
        fixture.mock.lock().downed.is_empty(),
        "no injection may reach the backend on a twin spend"
    );

    // The refusal left a fresh dialog (over the same display line, so only
    // the raw binding can tell them apart). Deny it; the kept token must
    // still spend on the element it actually approved.
    let fresh_id = latest_confirm_id(&fixture.events);
    assert_ne!(fresh_id, confirm_id, "a fresh confirmation must be minted");
    assert!(fixture.shared.deny_confirmation(&fresh_id));
    let element = ElementInfo {
        name_screening_hit: true,
        role: "AXButton".to_string(),
        name: platform::sanitize_name(&raw_a, platform::MAX_NAME_CHARS),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 111,
    };
    fixture.mock.lock().element = Some(element);
    let replay = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let replay = match replay {
        Ok(r) => r,
        Err(e) => panic!("replay execute failed: {e}"),
    };
    assert!(replay.success, "{}", replay.content);
    assert_eq!(fixture.mock.lock().downed.len(), 1);
}

/// The token binds the action summary AND the full action content: another
/// text with the same N characters produces the same summary
/// `type 21 characters` but a different content hash, so the swap is rejected
/// (a summary-only binding let the approved preview and the
/// executed content diverge). The user-approved original still spends the
/// token; single-use semantics unchanged.
#[tokio::test]
async fn same_summary_type_text_swap_is_rejected() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXSecureTextField".to_string(),
        name: "Password".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: true,
        raw_binding: 0,
    });
    let approved_text = "correct-horse-battery"; // 21 chars
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "type", "text": approved_text}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        blocked
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    // Same length, different content: same summary (type 21 characters) but
    // a different action binding → the token is NOT spent and nothing
    // injects (the mismatch keeps the token: the user-approved original can
    // still go through).
    let swapped = "XXXXXXXXXXXXXXXXXXXXX"; // 21 chars
    let replay = fixture
        .tool
        .execute(
            json!({"action": "type", "text": swapped, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = replay.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "a same-summary different-content swap must not spend the token: {text}"
    );
    assert!(
        fixture.mock.lock().typed.is_empty(),
        "nothing may inject on a content swap"
    );

    // The user-approved original still spends the token.
    let spend = fixture
        .tool
        .execute(
            json!({"action": "type", "text": approved_text, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let spend = match spend {
        Ok(r) => r,
        Err(e) => panic!("approved replay execute failed: {e}"),
    };
    assert!(spend.success, "{}", spend.content);
    assert_eq!(
        fixture.mock.lock().typed.last().map(String::as_str),
        Some(approved_text),
        "the exact approved content executes"
    );

    // Single-use: the token has been spent; the original text's replay is
    // rejected.
    let again = fixture
        .tool
        .execute(
            json!({"action": "type", "text": approved_text, "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let text = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("invalid, expired, or was already used"),
        "{text}"
    );
    assert_eq!(
        fixture.mock.lock().typed.len(),
        1,
        "only the approved replay injects"
    );
}

/// An unreadable cursor position at spend time (the normal state before the
/// first Wayland move) does not block an approved action. There is no cursor
/// comparison in the binding: an unknown cursor makes screening impossible,
/// which is Clear, and a Clear re-screen spends the token and executes.
#[tokio::test]
async fn unreadable_cursor_at_spend_does_not_block_a_granted_token() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().element = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Buy now".to_string(),
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        secure: false,
        raw_binding: 0,
    });
    let blocked = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        blocked
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let confirm_id = latest_confirm_id(&fixture.events);
    assert!(fixture.shared.mint_confirmation(&confirm_id));

    fixture.mock.lock().cursor_error = true;
    let spend = fixture
        .tool
        .execute(
            json!({"action": "left_mouse_down", "confirm_id": confirm_id}),
            &context(&fixture.workspace),
        )
        .await;
    let spend = match spend {
        Ok(r) => r,
        Err(e) => panic!("spend execute failed: {e}"),
    };
    assert!(spend.success, "{}", spend.content);
    assert_eq!(
        fixture.mock.lock().downed.len(),
        1,
        "an unreadable cursor must not block a granted token"
    );
}

/// The happy paths of drag / scroll / hold_key never
/// asserted "it really executed" — the mock had recording fields but zero
/// assertions, so a refactor silently dropping calls would stay green.
#[tokio::test]
async fn drags_scrolls_and_holds_execute_on_granted_actions() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // No element covers the target → screening Clear; all three actions
    // execute directly.
    let drag = fixture
        .tool
        .execute(
            json!({"action": "left_click_drag", "start_x": 2, "start_y": 3, "x": 8, "y": 9}),
            &context(&fixture.workspace),
        )
        .await;
    let drag = match drag {
        Ok(r) => r,
        Err(e) => panic!("drag execute failed: {e}"),
    };
    assert!(drag.success, "{}", drag.content);
    assert_eq!(
        fixture.mock.lock().drags.len(),
        1,
        "drag must actually reach the backend injection"
    );

    let scroll = fixture
        .tool
        .execute(
            json!({"action": "scroll", "direction": "down", "amount": 3}),
            &context(&fixture.workspace),
        )
        .await;
    let scroll = match scroll {
        Ok(r) => r,
        Err(e) => panic!("scroll execute failed: {e}"),
    };
    assert!(scroll.success, "{}", scroll.content);
    assert_eq!(
        fixture.mock.lock().scrolled.len(),
        1,
        "scroll must actually reach the backend injection"
    );

    let held = fixture
        .tool
        .execute(
            json!({"action": "hold_key", "text": "shift+p", "ms": 10}),
            &context(&fixture.workspace),
        )
        .await;
    let held = match held {
        Ok(r) => r,
        Err(e) => panic!("hold_key execute failed: {e}"),
    };
    assert!(held.success, "{}", held.content);
    assert_eq!(
        fixture.mock.lock().held.len(),
        1,
        "hold_key must actually reach the backend injection"
    );
}

/// The "typed text never reaches
/// the audit" contract of type's success path previously had only
/// construction-side unit tests; no test actually executed a successful type
/// and checked the real JSONL file — a refactor writing text into the target
/// would still be green. Pinned: the file carries only the count
/// ("typed 5 characters"); the original bytes never appear.
#[tokio::test]
async fn type_success_audit_record_carries_counts_never_text() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = None;
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hello"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    assert!(
        !raw.contains("hello"),
        "typed text must never reach the audit log: {raw}"
    );
    assert!(
        raw.contains("typed 5 characters"),
        "the audit target must carry the redacted count: {raw}"
    );
}

/// stop_all's consent-state wipe
/// previously had only grant assertions — the clearing of pendings and
/// minted tokens had no direct pin. After an emergency stop: pendings are
/// gone and unspent tokens are uniformly Unknown.
#[test]
fn stop_all_wipes_pending_confirmations_and_approved_tokens() {
    let shared = ComputerUseShared::new();
    shared.set_enabled(true);
    shared.grant_session("s1");
    // Two sessions: a second pending for the same session would replace the
    // first per "newest wins"; only across sessions can one pending and one
    // minted token coexist.
    shared.grant_session("s2");
    let pending_id = shared
        .new_pending_confirmation("s1", "left click", "Buy now", 0, 0)
        .expect("pending registered");
    let token_id = shared
        .new_pending_confirmation("s2", "type 3 characters", "secret-field", 0, 0)
        .expect("pending registered");
    assert!(shared.pending_confirmation(&pending_id).is_some());
    assert!(shared.mint_confirmation(&token_id));

    shared.stop_all();

    assert!(
        shared.pending_confirmation(&pending_id).is_none(),
        "stop must clear pending confirmations"
    );
    assert!(
        shared
            .peek_confirmation(&token_id, "s2", "type 3 characters", 0)
            .is_none(),
        "stop must wipe minted approval tokens"
    );
}

/// key/hold_key's text length cap: a legal chord is constrained
/// to ≤4 key names after parsing, but the raw text rode verbatim into the
/// confirm event/result payload, and whitespace alone could smuggle in a
/// string of any size. >128 characters is
/// rejected; the error text does not echo it.
#[tokio::test]
async fn key_chord_text_length_is_capped() {
    let (fixture, _restore) = fixture();
    // 129 'a's (a shape with separators would exceed the cap too — here the
    // oversized raw text is constructed directly).
    let oversized = "a".repeat(MAX_KEY_CHORD_TEXT_CHARS + 1);
    let result = fixture
        .tool
        .execute(
            json!({"action": "key", "text": oversized}),
            &context(&fixture.workspace),
        )
        .await;
    let error = match result {
        Ok(r) => panic!("an oversized chord text must not parse: {r:?}"),
        Err(e) => e.to_string(),
    };
    assert!(
        error.contains("too long for key"),
        "expected the length-cap error: {error}"
    );
    // hold_key follows the same rule.
    let result = fixture
        .tool
        .execute(
            json!({"action": "hold_key", "text": "a".repeat(MAX_KEY_CHORD_TEXT_CHARS + 1), "ms": 10}),
            &context(&fixture.workspace),
        )
        .await;
    let hold_error = match result {
        Ok(r) => panic!("an oversized hold_key text must not parse: {r:?}"),
        Err(e) => e.to_string(),
    };
    assert!(
        hold_error.contains("too long for hold_key"),
        "expected the hold_key length-cap error, mirroring the key leg: {hold_error}"
    );
}

/// confirm_id's length cap, same shape as the chord cap above: the id is
/// model-supplied free text and is looked up in the approval-token map as
/// given, so an uncapped string would be pure memory abuse (round-4 review
/// finding). Real minted ids are far below the cap; over it is rejected as a
/// parse error whose text does not echo the string.
#[tokio::test]
async fn confirm_id_length_is_capped() {
    let (fixture, _restore) = fixture();
    let oversized = "a".repeat(MAX_CONFIRM_ID_CHARS + 1);
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "confirm_id": oversized}),
            &context(&fixture.workspace),
        )
        .await;
    let error = match result {
        Ok(r) => panic!("an oversized confirm_id must not parse: {r:?}"),
        Err(e) => e.to_string(),
    };
    assert!(
        error.contains("confirm_id exceeds"),
        "expected the confirm_id cap error: {error}"
    );
    assert!(
        !error.contains(&oversized),
        "the cap error must not echo the oversized string: {error}"
    );
}

/// The bounds returned by
/// element_at_point must be in **screenshot pixel space** — a11y element
/// rectangles are input/screen coordinates; when the screenshot's long edge
/// is downsampled, the two coordinate sets drift apart by the scale factor,
/// and a click using bounds as screenshot coordinates would silently land
/// offset. In the Retina scenario (shot 200x200, input = shot × 0.5): the
/// input rect (50,30,20x20) must be reported as the screenshot rect
/// (100,60,40x40).
#[tokio::test]
async fn element_at_point_reports_bounds_in_screenshot_space() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    {
        let mut mock = fixture.mock.lock();
        mock.capture_size = (200, 200);
        mock.input_scale = (0.5, 0.5);
        mock.element = Some(ElementInfo {
            name_screening_hit: false,
            role: "AXButton".to_string(),
            name: "Buy now".to_string(),
            x: 50,
            y: 30,
            width: 20,
            height: 20,
            secure: false,
            raw_binding: 0,
        });
    }
    // Establish the scale map.
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;

    // The query point (120, 80) in screenshot pixel space → input (60, 40)
    // → hits the element.
    let result = fixture
        .tool
        .execute(
            json!({"action": "element_at_point", "x": 120, "y": 80}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        result
            .content
            .contains("bounds=(100, 60, 40x40) in screenshot space"),
        "bounds must be converted to screenshot space: {}",
        result.content
    );
    assert!(
        !result.content.contains("(50, 30, 20x20)"),
        "raw input-space bounds must not leak into the output: {}",
        result.content
    );
}

// ---------------------------------------------------------------------------
// Screenshot failure, execution-error redaction, and preview-cap pins
// ---------------------------------------------------------------------------

/// The screenshot action's capture IS the action — a
/// capture failure must propagate as a failed result (success=false), not
/// degrade to success+warning with an ok audit record (the old behavior made
/// the "capture unavailable" platform state invisible to both the model and
/// the audit).
#[tokio::test]
async fn screenshot_failure_fails_the_action_instead_of_warning() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().capture_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(
        !result.success,
        "a failed capture must fail the screenshot action: {}",
        result.content
    );
    assert!(
        result.content.contains("capture denied"),
        "the capture error must reach the model: {}",
        result.content
    );
    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    assert!(
        raw.contains("\"result\":\"error\""),
        "the audit record must carry the failure, not ok: {raw}"
    );
    assert!(
        !raw.contains("\"result\":\"ok\""),
        "no ok record may exist for the failed screenshot: {raw}"
    );
}

/// Audit redaction on the execution-error path was
/// previously verified only on the construction side — no test actually
/// executed a failing type and checked the file bytes. Pinned: the error
/// message goes into the audit (the backend error constructors guarantee it
/// carries no input content), but the typed text never appears.
#[tokio::test]
async fn type_execution_error_audits_the_error_never_the_text() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().type_error = Some("mock: type injection failed".to_string());
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hunter2"}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(!result.success, "{}", result.content);

    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    assert!(
        !raw.contains("hunter2"),
        "typed text must never reach the audit log, even on execution errors: {raw}"
    );
    assert!(
        raw.contains("mock: type injection failed"),
        "the execution error itself is audited: {raw}"
    );
}

/// type_preview_full's 4096 truncation: a non-secure
/// type of 4097 characters must not carry the full-text
/// preview (the dialog falls back to the character-count summary).
#[tokio::test]
async fn confirm_event_drops_full_preview_above_4096_chars() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    fixture.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Send message".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let text = "x".repeat(4097);
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": text}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event");
    assert!(
        payload["type_preview_full"].is_null(),
        "preview must be dropped above the 4096 cap: {}",
        payload["type_preview_full"]
    );
}

/// Character-key chords are typing too — on a non-secure
/// target the `key "h+a+c+k"` confirm event must carry the character-sequence
/// preview (the same transparency as type, the same 4096 cap), otherwise the
/// user is blind-signing chunk by chunk. Secure targets still get a count
/// only.
#[tokio::test]
async fn char_carrying_chord_confirm_carries_preview_on_non_secure_target() {
    let (fixture_plain, _restore_plain) = fixture();
    fixture_plain.shared.grant_session("s-test");
    fixture_plain.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXButton".to_string(),
        name: "Send message".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    });
    let result = fixture_plain
        .tool
        .execute(
            json!({"action": "key", "text": "h+a+c+k"}),
            &context(&fixture_plain.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture_plain
        .events
        .lock()
        .map(|e| e.clone())
        .unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event");
    assert_eq!(
        payload["type_preview_full"].as_str(),
        Some("hack"),
        "the typed characters must ride the confirm event: {payload}"
    );
}

/// The secure-target side of the same contract: chord typing on a password
/// field gets a count only; the preview never appears (the masking contract
/// is unchanged). A separate test: calling `fixture()` twice inside the same
/// fn would self-deadlock on ENV_LOCK (std Mutex is not reentrant; the first
/// phase's guard is still alive).
#[tokio::test]
async fn char_carrying_chord_confirm_stays_masked_on_secure_target() {
    let (fixture_secure, _restore_secure) = fixture();
    fixture_secure.shared.grant_session("s-test");
    fixture_secure.mock.lock().focused = Some(ElementInfo {
        name_screening_hit: false,
        role: "AXTextField".to_string(),
        name: "Password".to_string(),
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: true,
        raw_binding: 0,
    });
    let result = fixture_secure
        .tool
        .execute(
            json!({"action": "key", "text": "h+a+c+k"}),
            &context(&fixture_secure.workspace),
        )
        .await;
    assert!(
        result
            .ok()
            .map(|r| r.content)
            .unwrap_or_default()
            .contains("NOT executed")
    );
    let events = fixture_secure
        .events
        .lock()
        .map(|e| e.clone())
        .unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_CONFIRM_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("confirm event");
    assert!(
        payload["type_preview_full"].is_null(),
        "secure targets never carry the preview: {payload}"
    );
    // The same contract on the structured confirm line: the raw characters
    // must not ride the chord field (round-15 leak), the masked count does.
    assert!(
        payload["chord"].is_null(),
        "a pure character chord keeps no named keys on a secure target: {payload}"
    );
    assert_eq!(
        payload["chord_masked_chars"].as_u64(),
        Some(4),
        "the masked-character count must replace the raw characters: {payload}"
    );
    // The get_status replay serves the SAME stored payload (the masked one
    // built for the event), not a rebuild from raw fields — a rebuild from
    // raw action data would leak the chord here while every event-side
    // assert above stays green (round-16: the replay half of the claim had
    // no test).
    let replay = fixture_secure
        .shared
        .pending_payload_for_session("s-test")
        .expect("get_status replay serves the live pending");
    assert!(
        replay["type_preview_full"].is_null() && replay["chord"].is_null(),
        "the replay must be exactly as masked as the event: {replay}"
    );
    assert_eq!(replay["chord_masked_chars"].as_u64(), Some(4), "{replay}");
    assert_eq!(replay["confirm_id"], payload["confirm_id"]);
}

/// Retention: only the newest [`MAX_RETAINED_SCREENSHOTS`] PNGs stay in the
/// screenshot directory — older files are pruned on write, and files that
/// are not screenshots are never touched (screens can show secrets;
/// unbounded accumulation is a privacy liability).
#[test]
fn screenshot_retention_prunes_oldest_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..5 {
        std::fs::write(
            dir.path().join(format!("20260921-000000-000{i}.png")),
            b"png",
        )
        .expect("write");
    }
    // Non-screenshot files in the same directory are never touched.
    std::fs::write(dir.path().join("notes.txt"), b"x").expect("write");
    super::prune_old_screenshots(dir.path(), 2, "20260921-000000-0005.png");
    let mut remaining: Vec<String> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("utf8")
        })
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            "20260921-000000-0003.png".to_string(),
            "20260921-000000-0004.png".to_string(),
            "notes.txt".to_string(),
        ]
    );
}

/// Round-17 pin: the just-written screenshot is never a prune victim — a
/// backwards local-clock step (DST fall-back, NTP correction, VM snapshot
/// resume) used to make the fresh capture sort oldest, so it was unlinked
/// moments after the model was told its path. The protection does not lift
/// the retention cap: the fresh capture counts toward `keep`, so the oldest
/// pre-existing file is evicted instead and the directory stays within the
/// promised maximum (an earlier version kept `keep + 1` files here).
#[test]
fn prune_never_deletes_the_just_written_screenshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..3 {
        std::fs::write(
            dir.path().join(format!("20260921-010000-000{i}.png")),
            b"png",
        )
        .expect("write");
    }
    // The fresh capture's name sorts BEFORE every retained file (the clock
    // stepped backwards between those writes).
    let fresh = "20260921-000000-0000.png";
    std::fs::write(dir.path().join(fresh), b"png").expect("write");
    super::prune_old_screenshots(dir.path(), 3, fresh);
    assert!(
        dir.path().join(fresh).exists(),
        "the just-written capture must survive the prune"
    );
    let mut remaining: Vec<String> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("utf8")
        })
        .filter(|name| name.ends_with(".png"))
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            "20260921-000000-0000.png".to_string(),
            "20260921-010000-0001.png".to_string(),
            "20260921-010000-0002.png".to_string(),
        ],
        "the fresh capture counts toward the cap: exactly 3 PNGs stay"
    );
}

/// Retention honors the production cap exactly: with the directory already
/// over [`MAX_RETAINED_SCREENSHOTS`], one more capture leaves exactly the
/// constant's worth of PNGs — the fresh one plus the newest others (an
/// earlier version protected the fresh file on top of the full budget and
/// let the directory reach 101 files against the promised 100).
#[test]
fn retention_holds_the_production_cap_with_the_fresh_file_counted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let keep = super::MAX_RETAINED_SCREENSHOTS;
    for i in 0..keep + 5 {
        std::fs::write(
            dir.path().join(format!("20260921-010000-{i:04}.png")),
            b"png",
        )
        .expect("write");
    }
    let fresh = "20260921-000000-0000.png";
    std::fs::write(dir.path().join(fresh), b"png").expect("write");
    super::prune_old_screenshots(dir.path(), keep, fresh);
    let pngs = std::fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
        .count();
    assert_eq!(
        pngs, keep,
        "the total retained count must honor the cap, fresh file included"
    );
    assert!(
        dir.path().join(fresh).exists(),
        "the fresh capture must still survive the cap-enforcing prune"
    );
}

/// Round-17 pin: crash-orphaned atomic-write temp files (complete screen
/// PNGs, potential passwords on screen) older than the sweep age are
/// reclaimed; fresh temps and everything else are left alone.
#[test]
fn prune_sweeps_stale_atomic_write_temps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stale = dir.path().join(".pinvou-private-write-123.tmp");
    let fresh = dir.path().join(".pinvou-private-write-456.tmp");
    std::fs::write(&stale, b"png").expect("write");
    std::fs::write(&fresh, b"png").expect("write");
    // Age the "stale" temp past the sweep age; the fresh temp keeps its
    // just-now mtime from the write above.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    // Method form only: the std::fs::set_times free function is stable
    // since Rust 1.99, past this workspace's MSRV (1.90).
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .expect("open stale temp")
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .expect("set mtime");
    super::prune_old_screenshots(dir.path(), 100, "x.png");
    assert!(!stale.exists(), "the stale temp must be swept");
    assert!(fresh.exists(), "a fresh temp must not be swept");
}

/// The cross-session physical input lock: while session A holds the lock,
/// session B's input action is rejected with InputBusy and never injects.
/// The rejection path itself waits out the bounded lock-acquisition timeout,
/// so the test temporarily shrinks it to ~50ms; the production value is
/// restored on drop (panic-safe, so the short timeout cannot leak into other
/// tests).
struct RestoreLockTimeout;
impl Drop for RestoreLockTimeout {
    fn drop(&mut self) {
        set_physical_input_lock_timeout_for_tests(PHYSICAL_INPUT_LOCK_TIMEOUT);
    }
}

#[tokio::test]
async fn held_input_lock_rejects_other_sessions_to_inject() {
    let (fixture, _restore) = fixture();
    set_physical_input_lock_timeout_for_tests(std::time::Duration::from_millis(50));
    let _timeout_reset = RestoreLockTimeout;
    fixture.shared.grant_session("s-test");
    let mock2 = Arc::new(Mutex::new(MockState::default()));
    let events2 = Arc::new(StdMutex::new(Vec::new()));
    let mock2_for_factory = Arc::clone(&mock2);
    let backend2 = BackendHandle::lazy(move || {
        Ok(Box::new(MockBackend {
            state: mock2_for_factory,
        }) as Box<dyn ComputerUseBackend>)
    });
    let tool2 = ComputerUseTool::with_parts(
        "s-other".to_string(),
        Arc::clone(&fixture.shared),
        backend2,
        Arc::new(RecordingSink(Arc::clone(&events2))),
    );
    fixture.shared.grant_session("s-other");

    // Session 1 holds the lock (simulating an in-flight injection action).
    let guard = fixture
        .shared
        .lock_physical_input()
        .expect("lock is free at test start");
    let result = tool2
        .execute(
            json!({"action": "left_click", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await;
    drop(guard);
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(
        !result.success,
        "the blocked session must not report success: {}",
        result.content
    );
    assert!(
        result
            .content
            .contains("another session is performing a physical input action"),
        "the rejection must be the explicit InputBusy message: {}",
        result.content
    );
    assert!(
        mock2.lock().clicked.is_empty(),
        "the blocked session must never reach the injection surface"
    );
}

/// When the same-session factory re-enters, a late stale
/// tool's Drop previously revoked the session's grant unconditionally — the
/// registry-side identity check is extended to the consent revocation. When
/// the new tool has registered and then the old tool Drops, the new tool's
/// grant and dialogs must be kept intact.
#[test]
fn stale_tool_drop_keeps_a_same_session_successors_grant() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");

    // The successor tool: registered for the same session (with_parts'
    // internal insert replaces the old entry).
    let mock2 = Arc::new(Mutex::new(MockState::default()));
    let events2 = Arc::new(StdMutex::new(Vec::new()));
    let mock2_for_factory = Arc::clone(&mock2);
    let backend2 = BackendHandle::lazy(move || {
        Ok(Box::new(MockBackend {
            state: mock2_for_factory,
        }) as Box<dyn ComputerUseBackend>)
    });
    let tool2 = ComputerUseTool::with_parts(
        "s-test".to_string(),
        Arc::clone(&fixture.shared),
        backend2,
        Arc::new(RecordingSink(Arc::clone(&events2))),
    );

    // The old tool now Drops: it must not revoke s-test's grant (the
    // successor is already in the registry).
    drop(fixture.tool);

    assert!(
        fixture.shared.has_active_grant("s-test"),
        "the successor's grant must survive the stale tool's Drop"
    );
    // The successor tool can still actually inject (the grant is available
    // and the backend registration is intact).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = rt
        .block_on(tool2.execute(
            json!({"action": "left_click", "x": 3, "y": 4}),
            &context(&fixture.workspace),
        ))
        .expect("execute on the successor tool");
    assert!(result.success, "{}", result.content);
    assert_eq!(
        mock2.lock().clicked.len(),
        1,
        "the successor must still reach the injection surface"
    );
}

// ---------------------------------------------------------------------------
// Execution-surface pins: click-variant button/count mapping, capability bits,
// no-screenshot branches, wait bounds, ui_tree pass-through, last-moment
// consent re-check
// ---------------------------------------------------------------------------

/// Execution-level pin for the click-variant mapping: right_click injects
/// (Right, 1), double_click (Left, 2), triple_click (Left, 3) — the mock
/// records the injected button/count, so a mapping regression cannot stay
/// green behind a generic "clicked" assertion.
#[tokio::test]
async fn click_variants_map_to_the_right_button_and_count() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // No element covers the targets (screening Clear); the auto-captured
    // 16x16 screenshot maps (5, 6) identically to input coordinates.
    let cases: &[(&str, MouseButton, u8)] = &[
        ("right_click", MouseButton::Right, 1),
        ("double_click", MouseButton::Left, 2),
        ("triple_click", MouseButton::Left, 3),
    ];
    for (action, button, count) in cases {
        let result = fixture
            .tool
            .execute(
                json!({"action": action, "x": 5, "y": 6}),
                &context(&fixture.workspace),
            )
            .await;
        let result = match result {
            Ok(r) => r,
            Err(e) => panic!("execute failed for {action}: {e}"),
        };
        assert!(result.success, "{action}: {}", result.content);
        let mock = fixture.mock.lock();
        assert_eq!(
            mock.moved_to.last().copied(),
            Some((5, 6)),
            "{action} must move to the target first"
        );
        assert_eq!(
            mock.clicked.last().copied(),
            Some((*button, *count)),
            "{action} must inject the mapped button/count"
        );
    }
}

/// Capabilities first for the a11y-observation actions: without the ui_tree
/// capability bit, ui_tree and element_at_point are rejected with the
/// explicit "accessibility tree is unsupported" error before any a11y query.
#[tokio::test]
async fn unsupported_ui_tree_capability_rejects_ui_tree_and_element_at_point() {
    let (fixture, _restore) = fixture();
    fixture.mock.lock().ui_tree_cap = false;
    for input in [
        json!({"action": "ui_tree"}),
        json!({"action": "element_at_point", "x": 1, "y": 2}),
    ] {
        let result = fixture
            .tool
            .execute(input, &context(&fixture.workspace))
            .await;
        let text = result.ok().map(|r| r.content).unwrap_or_default();
        assert!(
            text.contains("the accessibility tree is unsupported"),
            "{text}"
        );
    }
}

/// Without the screenshot capability bit, the screenshot action is rejected
/// with the explicit "screen capture is unsupported" error instead of running
/// all the way to a degraded success with no image.
#[tokio::test]
async fn unsupported_screenshot_capability_rejects_screenshot() {
    let (fixture, _restore) = fixture();
    fixture.mock.lock().screenshot_cap = false;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("screen capture is unsupported"), "{text}");
}

/// cursor_position before any screenshot: no ScaleMap exists, so the raw
/// input coordinates are reported with the explicit "no screenshot has been
/// taken this session" explanation.
#[tokio::test]
async fn cursor_position_without_screenshot_reports_input_coordinates() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("cursor is at (7, 9) in global input coordinates"),
        "{text}"
    );
    assert!(
        text.contains("no screenshot has been taken this session"),
        "{text}"
    );
}

/// The coordinate-carrying actions' "no screenshot yet" execution branches:
/// when run() has no ScaleMap for them (the defensive `None` arm of
/// execute_action), each action fails with its own "take one before …"
/// message instead of injecting against a missing coordinate space.
#[test]
fn coordinate_actions_without_a_map_fail_with_take_one_first() {
    let shared = Arc::new(ComputerUseShared::new());
    // The round-14 last-instant consent gate sits ahead of the injecting
    // calls inside execute_action; enable + grant so the test exercises the
    // missing-map errors rather than the consent rejection.
    shared.set_enabled(true);
    shared.grant_session("s-test");
    let mock = Arc::new(Mutex::new(MockState::default()));
    let backend = BackendHandle::lazy({
        let mock = Arc::clone(&mock);
        move || Ok(Box::new(MockBackend { state: mock }) as Box<dyn ComputerUseBackend>)
    });
    let parts = Parts {
        session_id: "s-test".to_string(),
        shared,
        backend,
        events: Arc::new(RecordingSink(Arc::new(StdMutex::new(Vec::new())))),
        state: Arc::new(Mutex::new(ToolState::default())),
    };
    let cases: &[(&str, Value, &str)] = &[
        (
            "element_at_point",
            json!({"action": "element_at_point", "x": 1, "y": 2}),
            "take one before element_at_point",
        ),
        (
            "mouse_move",
            json!({"action": "mouse_move", "x": 1, "y": 2}),
            "take one before mouse_move",
        ),
        (
            "scroll with coordinates",
            json!({"action": "scroll", "direction": "down", "amount": 1, "x": 1, "y": 2}),
            "take one before scroll with coordinates",
        ),
        (
            "click with coordinates",
            json!({"action": "left_click", "x": 1, "y": 2}),
            "take one before clicking with coordinates",
        ),
        (
            "left_click_drag",
            json!({"action": "left_click_drag", "start_x": 1, "start_y": 2, "x": 3, "y": 4}),
            "take one before dragging",
        ),
    ];
    for (name, input, expected) in cases {
        let parsed = parse_action(input).expect("parses");
        let mut warnings = Vec::new();
        let error = execute_action(&parts, &parsed.action, None, &mut warnings)
            .expect_err("a missing scale map must fail the action");
        assert!(
            error.to_string().contains(expected),
            "{name}: expected `{expected}` in {error}"
        );
    }
    // Nothing may have been injected on any of the failed branches.
    let mock = mock.lock();
    assert!(mock.moved_to.is_empty(), "no move may be injected");
    assert!(mock.clicked.is_empty(), "no click may be injected");
    assert!(mock.scrolled.is_empty(), "no scroll may be injected");
    assert!(mock.drags.is_empty(), "no drag may be injected");
}

/// wait executes through the tool (an Observe-class action: no grant needed),
/// sleeps the requested duration and attaches a fresh screenshot.
#[tokio::test]
async fn wait_executes_and_attaches_a_screenshot() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "wait", "ms": 50}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        result.content.contains("waited 50 ms"),
        "{}",
        result.content
    );
    assert!(
        result
            .metadata
            .as_ref()
            .and_then(|m| m.get("images"))
            .is_some(),
        "wait attaches a follow-up screenshot: {:?}",
        result.metadata
    );
}

/// The ms upper bound is inclusive: exactly MAX_WAIT_MS parses, one
/// millisecond over is rejected with the explicit bound and the offending
/// value in the message.
#[test]
fn wait_ms_boundary_is_inclusive_at_the_cap() {
    let err = parse_action(&json!({"action": "wait", "ms": MAX_WAIT_MS + 1}))
        .expect_err("above the cap must reject")
        .to_string();
    assert!(err.contains("ms must be <= 30000"), "{err}");
    assert!(err.contains("30001"), "{err}");
    assert!(
        parse_action(&json!({"action": "wait", "ms": MAX_WAIT_MS})).is_ok(),
        "exactly the cap is accepted"
    );
}

/// ui_tree's backend output passes through to the model verbatim (the mock
/// tree text), plus the coordinate-space disclaimer that keeps the model from
/// reading a11y rectangles as screenshot-space coordinates.
#[tokio::test]
async fn ui_tree_output_passes_through_to_the_model() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "ui_tree", "max_depth": 3, "max_nodes": 100}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        result.content.contains("window \"Mock\"\n  button \"OK\""),
        "the backend tree must reach the model verbatim: {}",
        result.content
    );
    assert!(
        result
            .content
            .contains("bounds above are global input/screen coordinates"),
        "{}",
        result.content
    );
}

/// The last-moment re-check before injection: a revoke landing after the
/// consent gate (here inside the screening query, i.e. after the automatic
/// screenshot) must abort the action with the grant error instead of
/// injecting.
#[tokio::test]
async fn revoke_during_screening_aborts_before_injection() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    {
        let mut mock = fixture.mock.lock();
        mock.revoke_grant_via = Some(Arc::clone(&fixture.shared));
    }
    // A coordinate click with no prior screenshot: run() auto-captures, the
    // consent gate passes, then the screening query revokes the grant — the
    // re-check before the capability check/injection must catch it.
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 6}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("has not granted control"),
        "the revoke must surface as the grant error: {text}"
    );
    assert!(
        fixture.mock.lock().clicked.is_empty(),
        "the revoked action must never reach the injection surface"
    );
}

/// Between-injections pin (click): an emergency stop landing after the
/// move_to request of a coordinate click completed — but before the click
/// request registers — must abort the click. The click request would carry a
/// fresh cancel flag that cannot inherit the stop, so only the re-verify
/// between the two injections prevents a post-stop click landing after the
/// stop's emergency releases.
#[tokio::test]
async fn stop_between_move_and_click_aborts_the_click() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    {
        let mut mock = fixture.mock.lock();
        mock.stop_via_move_to = Some(Arc::clone(&fixture.shared));
    }
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 5, "y": 6}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("stopped by the user"),
        "the between-injections stop must surface as the stopped error: {text}"
    );
    assert_eq!(
        fixture.mock.lock().moved_to.len(),
        1,
        "the move itself ran; the stop landed after it"
    );
    assert!(
        fixture.mock.lock().clicked.is_empty(),
        "the click must never execute after the stop"
    );
}

/// Between-injections pin (scroll): the revoke flavor — the grant dying
/// between the move_to request and the scroll request must abort the scroll
/// instead of injecting with a stale entry-gate verdict.
#[tokio::test]
async fn revoke_between_move_and_scroll_aborts_the_scroll() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    {
        let mut mock = fixture.mock.lock();
        mock.revoke_via_move_to = Some(Arc::clone(&fixture.shared));
    }
    let result = fixture
        .tool
        .execute(
            json!({"action": "scroll", "direction": "down", "amount": 2, "x": 5, "y": 6}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("has not granted control"),
        "the between-injections revoke must surface as the grant error: {text}"
    );
    assert!(
        fixture.mock.lock().scrolled.is_empty(),
        "the scroll must never execute after the revoke"
    );
}

/// First-screenshot pin (cleanup fast-path reverse race): a stop landing
/// after the async consent gate passed — while the run is still queued on
/// the blocking pool, exactly the moment the emergency cleanup's Pending
/// fast path skips the never-started handle as "nothing to release" — must
/// abort the observe action before the backend is engaged. The screenshot
/// request's cancel flag registers only at send time, so it cannot inherit
/// that stop, and the fast-path cleanup performs no cancellation of its own;
/// the last-moment re-check before the first backend call is the only gate
/// left. Invoking run() directly past the (already-passed) entry gate with
/// the stop flag latched is the deterministic form of that timing: without
/// the re-check this test's screenshot would start the lazy backend, capture,
/// and return success.
#[test]
fn stop_before_first_screenshot_aborts_without_starting_the_backend() {
    let (fixture, _restore) = fixture();
    fixture.shared.stop_all();
    let parsed = parse_action(&json!({"action": "screenshot"})).expect("screenshot parses");
    let result = run(
        fixture.tool.parts.clone(),
        parsed,
        fixture.workspace.clone(),
    );
    assert!(
        !result.success,
        "the post-gate stop must fail the screenshot, got: {}",
        result.content
    );
    assert!(
        result.content.contains("stopped by the user"),
        "the post-gate stop must surface as the stopped error: {}",
        result.content
    );
    assert_eq!(
        fixture.mock.lock().captured,
        0,
        "no capture may run after the stop: the backend must stay unstarted"
    );
}

/// The R9 read-only gate precheck (Input lane) must refuse a gate-rejected
/// call BEFORE the capability read: the read constructs the backend, and on
/// a virtual-target host the factory spawns the whole display stack and
/// registers the session "active" — a call the gate refuses anyway must
/// pay neither cost. Mutation pin (the R10 review found this fix documented
/// but untested): moving the capability read back above the precheck boots
/// the factory here and registers the row, failing both assertions. The
/// Observe-lane twin is
/// `stop_before_first_screenshot_aborts_without_starting_the_backend`.
#[tokio::test]
async fn gate_refused_input_does_not_boot_the_backend() {
    let (fixture, _restore) = fixture();
    // Master switch off → the Disabled gate rejects every Input call.
    fixture.shared.set_enabled(false);
    let boots = Arc::new(AtomicUsize::new(0));
    let boots_for_factory = Arc::clone(&boots);
    let mock = Arc::new(Mutex::new(MockState::default()));
    let mock_for_factory = Arc::clone(&mock);
    let backend = BackendHandle::lazy(move || {
        boots_for_factory.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(MockBackend {
            state: mock_for_factory,
        }) as Box<dyn ComputerUseBackend>)
    });
    let events = Arc::new(StdMutex::new(Vec::new()));
    let tool = ComputerUseTool::with_parts(
        "s-test".to_string(),
        Arc::clone(&fixture.shared),
        backend,
        Arc::new(RecordingSink(Arc::clone(&events))),
    );
    // An INPUT action: the precheck covers the Input class only (the
    // Observe lane has its own twin pin).
    let result = tool
        .execute(
            json!({"action": "left_click", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await
        .expect("a gate refusal is a soft result, not an execution error");
    assert!(
        !result.success,
        "the disabled gate must refuse the call: {}",
        result.content
    );
    assert_eq!(
        boots.load(Ordering::SeqCst),
        0,
        "a gate-refused Input call must not construct the backend: the \
         capability read would boot the whole virtual display stack for a \
         call the gate refuses anyway"
    );
    assert!(
        fixture.shared.session_target("s-test").is_none(),
        "a gate-refused Input call must not register the session as active \
         (the settings hint would claim a live session)"
    );
}

/// Wait-window pin (observe follow-up capture): a stop landing after the
/// pre-backend re-check but during the wait sleep — hooked here via
/// capabilities, which runs immediately before the sleep — must abort the
/// follow-up capture. A wait's whole product is the fresh screenshot, and
/// its sleep is the one wide pre-capture window in the observe lane, so the
/// capture re-checks the stop flag instead of screenshotting after the stop
/// returned.
#[tokio::test]
async fn stop_during_wait_sleep_aborts_the_followup_capture() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.stop_via_capabilities = Some(Arc::clone(&fixture.shared));
    }
    let result = fixture
        .tool
        .execute(
            json!({"action": "wait", "ms": 20}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        text.contains("stopped by the user"),
        "the stop landing during the wait sleep must abort the capture: {text}"
    );
    assert_eq!(
        fixture.mock.lock().captured,
        0,
        "no capture may run after a stop that landed during the wait sleep"
    );
}

// ---------------------------------------------------------------------------
// Round-14 fix-wave regressions
// ---------------------------------------------------------------------------

/// The denylist verdict must come from the **raw** accessible name, not from
/// the display-truncated one: an attacker-controlled label can pad past the
/// 80-char display window so a consequential term never reaches the matcher
/// ("AAA…A Pay now"). The platform layer decides on the raw text and carries
/// the verdict as `name_screening_hit`.
#[test]
fn denylist_matches_beyond_the_display_truncation_window() {
    let padded = format!("{} Pay now", "A".repeat(120));
    let display_name = crate::features::computer_use::platform::sanitize_name(&padded, 80);
    assert!(!display_name.contains("Pay now"));
    let element = ElementInfo {
        role: "Button".into(),
        name_screening_hit: crate::features::computer_use::platform::screening_hit(&padded),
        name: display_name,
        x: 0,
        y: 0,
        width: 10,
        height: 10,
        secure: false,
        raw_binding: 0,
    };
    assert!(
        element.name_screening_hit,
        "the raw label must screen as a hit"
    );
    assert!(matches!(screen_element(&element), T3Screening::Blocked(_)));
    // The display name on its own carries no verdict: screening must never
    // fall back to it, or the padding would win again.
    let mut no_hit = element.clone();
    no_hit.name_screening_hit = false;
    assert!(matches!(screen_element(&no_hit), T3Screening::Clear));
}

/// The structured confirm fields must ride the real serialization path
/// (round-13's chord/hold_ms fields shipped without any pin; a serde rename
/// would have silently degraded the localized dialog lines to the English
/// fallback).
#[test]
fn confirm_payload_pins_structured_fields() {
    let payload_for = |action: ComputerUseAction| {
        build_confirm_payload(
            "s1", "cu-test", &action, "summary", "element", None, false, "physical",
        )
    };
    let key = payload_for(ComputerUseAction::KeyChord {
        keys: vec![Key::Char('s')],
        chord: "ctrl+s".into(),
    });
    assert_eq!(key["chord"], "ctrl+s", "{key}");
    let hold = payload_for(ComputerUseAction::HoldKey {
        keys: vec![Key::Char('a')],
        chord: "a".into(),
        ms: 1500,
    });
    assert_eq!(hold["chord"], "a", "{hold}");
    assert_eq!(hold["hold_ms"], 1500, "{hold}");
    let drag = payload_for(ComputerUseAction::Drag {
        start: (10, 20),
        end: (30, 40),
    });
    assert_eq!(drag["point"]["x"], 10, "{drag}");
    assert_eq!(drag["point"]["y"], 20, "{drag}");
    assert_eq!(drag["end_point"]["x"], 30, "{drag}");
    assert_eq!(drag["end_point"]["y"], 40, "{drag}");
    // Scroll never blocks (requires_t3_check excludes it), so the payload
    // must not pretend otherwise: no direction/amount fields exist.
    let scroll = payload_for(ComputerUseAction::Scroll {
        direction: crate::features::computer_use::types::ScrollDirection::Down,
        amount: 3,
        at: Some((1, 2)),
    });
    assert!(scroll.get("direction").is_none(), "{scroll}");
    assert!(scroll.get("amount").is_none(), "{scroll}");
    // Masked (secure) targets: character keys are typed content, so the raw
    // chord must not ride the payload — named keys plus the masked-character
    // count replace it (round-15 finding: the raw "h+a+c+k" chord surfaced
    // verbatim in the dialog on password fields, and the count replays the
    // same way through get_status).
    let masked = build_confirm_payload(
        "s1",
        "cu-test",
        &ComputerUseAction::KeyChord {
            keys: vec![
                Key::Char('h'),
                Key::Char('a'),
                Key::Char('c'),
                Key::Char('k'),
            ],
            chord: "h+a+c+k".into(),
        },
        "summary",
        "element",
        None,
        true,
        "physical",
    );
    assert!(
        masked.get("chord").is_none(),
        "a pure character chord carries no named keys to keep: {masked}"
    );
    assert_eq!(masked["chord_masked_chars"], 4, "{masked}");
    let masked_mixed = build_confirm_payload(
        "s1",
        "cu-test",
        &ComputerUseAction::KeyChord {
            keys: vec![Key::Control, Key::Char('p')],
            chord: "ctrl+p".into(),
        },
        "summary",
        "element",
        None,
        true,
        "physical",
    );
    assert_eq!(
        masked_mixed["chord"], "ctrl",
        "only the named (non-secret) keys survive masking: {masked_mixed}"
    );
    assert_eq!(masked_mixed["chord_masked_chars"], 1, "{masked_mixed}");
}

// ---------------------------------------------------------------------------
// Virtual display target disclosure (§2/§4): markers, payloads, audit
// ---------------------------------------------------------------------------

/// The screenshot result carries the stable per-target marker (§4): frozen
/// strings the model reads and the frontend never parses (it reads only the
/// path). Both spellings are pinned; a reword breaks consumers that key on
/// them.
#[test]
fn shot_result_text_carries_the_stable_target_marker() {
    let shot = ShotOutcome {
        abs_path: PathBuf::from("/tmp/shot.png"),
        rel_path: "attachments/computer_use/shot.png".to_string(),
        png: Vec::new(),
        map: ScaleMap {
            shot_w: 16,
            shot_h: 16,
            dev_w: 16,
            dev_h: 16,
            origin_x: 0,
            origin_y: 0,
            input_scale_x: 1.0,
            input_scale_y: 1.0,
            input_aligned: true,
        },
    };
    let physical = shot_result_text(&shot, DisplayTarget::Physical);
    assert!(
        physical.contains("[target: user's desktop]"),
        "physical marker missing: {physical}"
    );
    let virtual_shot = shot_result_text(&shot, DisplayTarget::Virtual);
    assert!(
        virtual_shot.contains("[target: isolated virtual display]"),
        "virtual marker missing: {virtual_shot}"
    );
    assert!(
        !virtual_shot.contains("[target: user's desktop]"),
        "the two markers must be mutually exclusive: {virtual_shot}"
    );
}

/// The AUTO-captured screenshot (a session's first coordinate action) is
/// rendered through the same shot_result_text path as explicit/follow-up
/// captures (review finding): the model must see the frozen "[target: …]"
/// marker and the coordinate-space header even when the action attaches NO
/// follow-up capture — mouse_move is exactly that action (needs a map, attaches
/// nothing), so its result text is the only screenshot text the model gets.
#[tokio::test]
async fn auto_captured_screenshot_carries_the_target_marker() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    // A benign element covers the screening point (screens Clear); the mock
    // reports the default Physical target, so the physical marker must appear.
    fixture.mock.lock().element = Some(benign_element(0, 0, 16, 16));
    let result = fixture
        .tool
        .execute(
            json!({"action": "mouse_move", "x": 3, "y": 4}),
            &context(&fixture.workspace),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("execute failed: {e}"),
    };
    assert!(result.success, "{}", result.content);
    assert!(
        result.content.contains("captured automatically"),
        "fixture: the auto-capture notice must be present: {}",
        result.content
    );
    assert!(
        result.content.contains("screenshot saved:"),
        "the auto-captured outcome must ride shot_result_text (coordinate header): {}",
        result.content
    );
    assert!(
        result.content.contains("[target: user's desktop]"),
        "the auto-captured screenshot must carry the target marker: {}",
        result.content
    );
    assert!(
        !result
            .content
            .contains("[target: isolated virtual display]"),
        "a physical mock must never claim the virtual marker: {}",
        result.content
    );
}

/// `open` reaches the backend (execution surface), reports the pid in the
/// receipt, requires the session grant like every Input action, is NOT
/// screened for T3 (nothing is on screen yet), and carries the pid +
/// follow-up-screenshot reminder. Also pins the schema/parser/SUPPORTED-
/// ACTIONS parity leg for the new action.
#[tokio::test]
async fn open_action_executes_through_the_backend_and_reports_the_pid() {
    let (fixture, _restore) = fixture();
    // `open` is virtual-only (the physical-target refusal is pinned in
    // open_action_fails_explicitly_on_a_physical_backend): point the mock
    // at the virtual target so the success contract runs.
    fixture.mock.lock().display_target = DisplayTarget::Virtual;
    fixture.shared.grant_session("s-test");
    let result = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "xeyes", "args": ["-foo", "bar"]}),
            &context(&fixture.workspace),
        )
        .await;
    let content = result
        .ok()
        .map(|r| r.content)
        .expect("open succeeds against the mock backend");
    assert!(
        content.contains("spawned xeyes with 2 arg(s) (pid 4321)"),
        "receipt must carry program, arg count and pid (\"spawned\", not \
         \"opened\" — Linux/Windows report the pid without a \
         window-appeared check, R14): {content}"
    );
    assert!(
        content.contains("exits immediately"),
        "the receipt must state the spawn-then-exit residual: {content}"
    );
    assert!(
        content.contains("fresh screenshot"),
        "receipt must point the model at a settled follow-up screenshot: {content}"
    );
    let mock = fixture.mock.lock();
    assert_eq!(
        mock.opened.as_slice(),
        [(
            "xeyes".to_string(),
            vec!["-foo".to_string(), "bar".to_string()]
        )],
        "the backend must receive program + args verbatim"
    );
    // No clicks/typing happened: `open` is its own action, not a composite.
    assert!(mock.clicked.is_empty() && mock.typed.is_empty());
    // The follow-up screenshot contract is real for `open` (types.rs puts
    // Open in the attaches_screenshot set): the run must have captured the
    // aftermath instead of only reporting the pid (R13: deleting Open from
    // that set used to pass every test silently).
    assert!(
        mock.captured >= 1,
        "open must capture the follow-up screenshot (the receipt says it is attached)"
    );
}

/// The Linux virtual stack reports an app that exits right after launch as
/// a backend warning, never an `Err` (the note quotes the program's own
/// output, and error text lands in the audit log verbatim). The receipt is
/// then the one place the model learns WHY nothing appeared — pinned at the
/// tool layer, where the drain happens. Without it the model saw "spawned
/// … (pid N)" plus a black screenshot and relaunched the same app forever.
#[tokio::test]
async fn open_receipt_carries_the_backends_early_exit_note() {
    let (fixture, _restore) = fixture();
    fixture.mock.lock().display_target = DisplayTarget::Virtual;
    fixture.shared.grant_session("s-test");
    // The backend records the note while `open_app` runs; the tool layer
    // drains it once the action has executed.
    let note = "the program exited 50 ms after launch (exit status: 46) and is not \
               running on the display. Its last output: cannot track application \
               process";
    fixture.mock.lock().pending_warnings.push(note.to_string());
    let result = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "chromium", "args": ["about:blank"]}),
            &context(&fixture.workspace),
        )
        .await;
    let content = result
        .ok()
        .map(|r| r.content)
        .expect("a spawn that exited is still a successful spawn");
    assert!(
        content.contains("spawned chromium with 1 arg(s) (pid 4321)"),
        "the spawn receipt stays: {content}"
    );
    assert!(
        content.contains(&format!("\nwarning: {note}")),
        "the early-exit note must follow the receipt verbatim: {content}"
    );
    // Drained exactly once: the next action's receipt must not repeat it.
    fixture.mock.lock().display_target = DisplayTarget::Virtual;
    let again = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let again = again.ok().map(|r| r.content).unwrap_or_default();
    assert!(
        !again.contains("exited 50 ms"),
        "the note rides one receipt only: {again}"
    );
}

/// R15: a pid-0 launch (the macOS stack's honest "launched, owner unknown")
/// must be explained IN the receipt, not only in the once-per-session
/// target note — a model that missed the note would treat 0 as a handle.
#[tokio::test]
async fn open_receipt_states_pid_zero_semantics() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Virtual;
        mock.open_pid = 0;
    }
    fixture.shared.grant_session("s-test");
    let result = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "xeyes"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("open").content;
    assert!(
        text.contains("(pid 0)") && text.contains("cannot be driven"),
        "the receipt must explain pid 0 in place: {text}"
    );
}

/// R14: an admitted run re-asserts the session's display-target row. A
/// stop clears the rows while the tool itself stays registered — the same
/// session re-granting and running again must get its row back from the
/// backend's recorded decision, or the settings hint would describe a live
/// PHYSICAL session with the isolated-display vocabulary ("ready") and the
/// banner would lose its server truth (the contradiction class the
/// R8/R11/R12 rounds closed). A stopped session that never runs again
/// keeps no row: the R12 "no state survives a stop" contract is unchanged
/// for it (the refused attempt below re-pins that side).
#[tokio::test]
async fn admitted_run_reasserts_the_display_target_row_after_a_stop() {
    let (fixture, _restore) = fixture();
    // The default mock target is Physical — the contradiction case.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(result.is_ok(), "the first admitted run must succeed");
    assert_eq!(
        fixture.shared.session_target("s-test"),
        Some(DisplayTarget::Physical),
        "an admitted run must (re-)assert the row from the backend's decision"
    );
    // The stop sweep clears the row (R12 contract, unchanged) ...
    fixture.shared.stop_all();
    assert_eq!(fixture.shared.session_target("s-test"), None);
    // ... and a refused attempt while stopped must not re-assert it.
    let _ = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    assert_eq!(
        fixture.shared.session_target("s-test"),
        None,
        "a stopped session must keep no row"
    );
    // ... but the resume plus a new admitted run re-asserts it (screenshot
    // is Observe class: only the switch and the stop latch gate it).
    fixture.shared.set_enabled(true);
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(result.is_ok(), "the resumed admitted run must succeed");
    assert_eq!(
        fixture.shared.session_target("s-test"),
        Some(DisplayTarget::Physical),
        "the admitted run after the stop must re-assert the row"
    );
}

/// R15: a single-session revoke (the deny/revoke path) must leave no
/// display-target row — the same R12 contract `stop_all` is pinned under
/// in guard.rs. The run-level shape (write after an admitted run, gone
/// after the revoke) mirrors
/// `admitted_run_reasserts_the_display_target_row_after_a_stop`.
#[tokio::test]
async fn revoked_session_keeps_no_display_target_row() {
    let (fixture, _restore) = fixture();
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(result.is_ok(), "the admitted run must succeed");
    assert_eq!(
        fixture.shared.session_target("s-test"),
        Some(DisplayTarget::Physical),
        "the admitted run must have written the row"
    );
    fixture.shared.revoke_session("s-test");
    assert_eq!(
        fixture.shared.session_target("s-test"),
        None,
        "a revoked session must keep no display-target row (the deny path \
         must not leave the settings hint reporting a live session)"
    );
}

/// R15: the run-level re-assert must not win the row back once a stop has
/// landed — a stop during an in-flight run used to be undone by the
/// unconditional re-assert, leaving the stopped session reported live
/// until idle reaping dropped the tool. The stop latch is re-read at the
/// re-assert; the next admitted run after resume re-asserts honestly.
#[test]
fn reassert_skips_the_row_when_a_stop_has_landed() {
    let (fixture, _restore) = fixture();
    fixture.shared.stop_all();
    // The race state: the backend's decision is already cached in the tool
    // state, the row is gone (the stop swept it), and the in-flight run
    // reaches the re-assert.
    fixture.tool.parts.state.lock().display_target = Some(DisplayTarget::Physical);
    assert!(
        !reassert_display_target_row(&fixture.tool.parts),
        "the re-assert must refuse to write a row for a stopped session"
    );
    assert_eq!(
        fixture.shared.session_target("s-test"),
        None,
        "no row may appear after a stop has landed"
    );
    // After resume the same call re-asserts honestly.
    fixture.shared.set_enabled(true);
    assert!(
        reassert_display_target_row(&fixture.tool.parts),
        "after the stop is lifted the re-assert writes the row again"
    );
    assert_eq!(
        fixture.shared.session_target("s-test"),
        Some(DisplayTarget::Physical)
    );
}

/// The exclusion is observable behavior — with a screenshot and a denylisted
/// element under the cursor, a screened action would mint a dialog — so
/// deleting the `Open` arm from `requires_t3_check` must fail here rather
/// than ship behind a green suite (R13: the behavioral test above could not
/// detect that deletion, because a map-less session screens Clear).
#[test]
fn open_is_not_t3_screened_but_stays_input_class() {
    let open = ComputerUseAction::Open {
        program: "xeyes".to_string(),
        args: Vec::new(),
    };
    assert!(
        !requires_t3_check(&open),
        "open must stay excluded from the per-action T3 gate"
    );
    assert_eq!(open.class(), ActionClass::Input);
    assert!(
        !t3_screening_needs_scale_map(&open),
        "open must not drag the keyboard-only screening path into the capture dependency"
    );
}

/// A physical backend keeps the trait's explicit-unsupported default: the
/// model sees an honest error (never a silent desktop launch). The mock here
/// overrides nothing beyond the default because MockBackend implements
/// open_app, so this pins the TOOL layer's error surfacing of the default
/// via a minimal inline backend. The failed `open` still appends a real
/// audit record, so the test redirects `PINVOU3_HOME` like `fixture()` —
/// without the redirect every run leaked an audit line into the ambient
/// `~/.pinvou3` (R8 minor).
#[tokio::test]
async fn open_action_fails_explicitly_on_a_physical_backend() {
    let _env_lock = crate::platform::paths::tests::ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let previous = std::env::var_os("PINVOU3_HOME");
    let home_dir = tempfile::Builder::new()
        .prefix("pinvou3-cu-home-noopen-")
        .tempdir()
        .expect("temp home dir");
    // SAFETY: holding platform::paths::tests::ENV_LOCK, so env writes are
    // serialized in-process; `EnvRestore` undoes this on drop.
    unsafe { std::env::set_var("PINVOU3_HOME", home_dir.path()) };
    let _restore = EnvRestore(previous);
    struct NoOpenBackend;
    impl ComputerUseBackend for NoOpenBackend {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                screenshot: true,
                input: true,
                ui_tree: false,
                notes: "no-open".to_string(),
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
            Err(ComputerUseError::unsupported("element_at_point", "mock"))
        }
        // open_app intentionally NOT overridden: the trait default is the
        // physical-backend contract under test.
    }
    let shared = Arc::new(ComputerUseShared::new());
    shared.set_enabled(true);
    let events: Arc<StdMutex<Vec<(String, Value)>>> = Arc::new(StdMutex::new(Vec::new()));
    let backend =
        BackendHandle::lazy(|| Ok(Box::new(NoOpenBackend) as Box<dyn ComputerUseBackend>));
    let tool = ComputerUseTool::with_parts(
        "s-test".to_string(),
        Arc::clone(&shared),
        backend,
        Arc::new(RecordingSink(Arc::clone(&events))),
    );
    shared.grant_session("s-test");
    let result = tool
        .execute(
            json!({"action": "open", "program": "xeyes"}),
            &ToolContext::new(std::path::PathBuf::from(
                std::env::temp_dir().join("pinvou3-cu-open-physical"),
            )),
        )
        .await;
    // Gate/backend failures come back as a soft error result (the tool never
    // throws for backend errors — the model reads the message).
    let content = result
        .ok()
        .map(|r| r.content)
        .expect("execution returns a result");
    assert!(
        content.contains("only available on a virtual display target"),
        "the explicit unsupported text must surface: {content}"
    );
    // R14: the refusal fires in the capability precheck — BEFORE the
    // consent gate — so a physical-target `open` must not spend a
    // real-desktop grant dialog (the R9 "unsupported precedes the grant
    // prompt" rule at action granularity).
    let emitted = events.lock().map(|e| e.clone()).unwrap_or_default();
    assert!(
        !emitted.iter().any(|(name, _)| name == EVENT_GRANT_REQUIRED),
        "no grant prompt expected for a virtual-only action on a physical \
         session, got {emitted:?}"
    );
    // Capability rejections must leave a trace.
    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    let rejected = raw
        .lines()
        .filter(|line| {
            let value: Value = serde_json::from_str(line).expect("valid jsonl line");
            value["result"] == "rejected" && value["action"] == "open"
        })
        .count();
    assert_eq!(
        rejected, 1,
        "the refused open must leave exactly one audit record: {raw}"
    );
    assert!(
        raw.contains("rejected:capability:open-physical-target"),
        "the refusal must be attributed to the open-physical capability rule: {raw}"
    );
}

/// R18: `MockState.open_error` existed but NO test ever set it — the field's
/// doc claimed it pins that "a failed open propagates without a receipt
/// pid" while the tool layer's failed-open path (error result, no receipt,
/// execution surface untouched, failed audit record) was untested.
#[tokio::test]
async fn open_error_surfaces_without_a_receipt() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Virtual;
        mock.open_error = Some("the open cleanup tracker failed".to_string());
    }
    fixture.shared.grant_session("s-test");
    let result = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "xeyes", "args": ["-foo"]}),
            &context(&fixture.workspace),
        )
        .await;
    // Backend failures come back as a soft error result (the tool never
    // throws for backend errors — the model reads the message).
    let content = result
        .ok()
        .map(|r| r.content)
        .expect("execution returns a result");
    assert!(
        content.contains("the open cleanup tracker failed"),
        "the backend error must surface verbatim: {content}"
    );
    assert!(
        !content.contains("spawned") && !content.contains("pid "),
        "a failed open must NOT carry a receipt pid (a success receipt would \
         make the model judge the desktop against an app it believes runs): \
         {content}"
    );
    {
        let mock = fixture.mock.lock();
        assert!(
            mock.opened.is_empty(),
            "the failed open must not reach the execution surface: {:?}",
            mock.opened
        );
    }
    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    let value: Value = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("valid jsonl line"))
        .find(|value| value["action"] == "open")
        .expect("the failed open must leave an audit record");
    assert_eq!(
        value["result"], "error",
        "the open failure must be audited as an error, not ok: {raw}"
    );
}

/// R18: the registry row must outrank the preference+probe re-derivation in
/// `resolved_display_target` — a regression reordering the legs mislabels a
/// live virtual session's audit records whenever the row and the probe
/// disagree. Discriminator (host-independent): a Virtual registry row +
/// preference OFF + a COLD cache — the master switch is OFF, so the input
/// precheck's Disabled rejection fires BEFORE any capability read (the
/// R9 read-only precheck), keeping `ToolState.display_target` None — and
/// the preference+probe re-derivation would answer physical (preference
/// off collapses the decision to physical regardless of the probe), so a
/// probe-first reordering flips this record's display_target to
/// "physical", exactly the mislabel the row-first chain exists to prevent.
#[tokio::test]
async fn rejected_audit_target_trusts_the_registry_row_before_the_probe() {
    let (fixture, _restore) = fixture();
    fixture.shared.set_display_pref(false);
    // The switch flips the session rows clear (revoke_all_sessions), so the
    // row is written AFTER the flip — mirroring a factory that registered a
    // target before the switch landed mid-creation.
    fixture.shared.set_enabled(false);
    fixture
        .shared
        .set_session_target("s-test", DisplayTarget::Virtual);
    let _ = fixture
        .tool
        .execute(
            json!({"action": "mouse_move", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await;
    let raw = std::fs::read_to_string(session_audit_path()).expect("audit jsonl exists");
    let value: Value = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("valid jsonl line"))
        .find(|value| value["action"] == "mouse_move")
        .expect("the Disabled-rejected call must leave an audit record");
    assert_eq!(
        value["display_target"], "virtual",
        "the registry row must outrank the preference+probe re-derivation \
         (a probe-first reordering answers \"physical\" here): {raw}"
    );
}

/// `open` parameter validation mirrors the schema: program required and
/// non-empty, NUL rejected, args must be strings, over-cap inputs rejected.
#[test]
fn open_parameter_validation_matches_the_schema_bounds() {
    let parsed = parse_action(&json!({"action": "open", "program": "xeyes"}))
        .expect("args-less open parses");
    match parsed.action {
        ComputerUseAction::Open { program, args } => {
            assert_eq!(program, "xeyes");
            assert!(args.is_empty(), "missing args default to empty");
        }
        other => panic!("wrong action parsed: {other:?}"),
    }
    for (input, expected) in [
        (json!({"action": "open"}), "program is required for open"),
        (json!({"action": "open", "program": ""}), "non-empty string"),
        (json!({"action": "open", "program": "a\u{0}b"}), "NUL"),
        (json!({"action": "open", "program": 42}), "must be a string"),
        (
            json!({"action": "open", "program": "x", "args": "not-an-array"}),
            "array of strings",
        ),
        (
            json!({"action": "open", "program": "x", "args": [1]}),
            "array of strings",
        ),
        (
            json!({"action": "open", "program": "x", "args": ["a\u{0}"]}),
            "NUL",
        ),
        (
            json!({"action": "open", "program": "x", "extra": 1}),
            "not accepted for open",
        ),
    ] {
        let err = parse_action(&input)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains(expected),
            "expected {expected} in the rejection for {input}: {err}"
        );
    }
    // Over-cap program and args.
    let long = "x".repeat(MAX_OPEN_PROGRAM_CHARS + 1);
    let err = parse_action(&json!({"action": "open", "program": long}))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("too long for open"), "{err}");
    let many: Vec<String> = (0..=MAX_OPEN_ARGS).map(|i| i.to_string()).collect();
    let err = parse_action(&json!({"action": "open", "program": "x", "args": many}))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("more than"), "{err}");
}

/// The lazy factory's creation helper refreshes the cached availability
/// snapshot on BOTH creation outcomes, so a runtime install/removal of the
/// virtual stack (e.g. `xvfb`) flips the settings hint on the next status
/// read without a restart. The FAILURE arm under an on preference records
/// the SPAWN VERDICT (deterministic wording, the exact strings below): a
/// plain probe refresh would flip the hint back to "ready" for a stack
/// that just demonstrably failed to start, which is the regression this pin
/// guards. The pref-off resolution ("disabled" + "") is frozen and
/// host-independent, so it pins the flip path separately. The success arm
/// falls through to the probe refresh (the verdict rides a real creation).
#[test]
fn create_backend_reporting_availability_refreshes_snapshot_on_both_outcomes() {
    // Failure arm: the SPAWN VERDICT, not a probe refresh.
    let shared = ComputerUseShared::new();
    let placeholder = shared.virtual_availability();
    assert_eq!(placeholder.state, "unavailable");
    assert!(
        placeholder.detail.contains("not been probed yet"),
        "fixture assumption: fresh state carries the placeholder: {placeholder:?}"
    );
    let err = match create_backend_reporting_availability(&shared, true, |_prefer| {
        (
            Err(ComputerUseError::unavailable("mock: creation failed")),
            platform::TargetDecision::Virtual,
        )
    }) {
        // No expect_err: the backend trait object is not Debug, and the
        // failure arm (not a panic helper) is the point of this pin.
        Err(error) => error,
        Ok(_) => panic!("the injected failure must propagate"),
    };
    assert!(err.to_string().contains("mock: creation failed"), "{err}");
    let refreshed = shared.virtual_availability();
    assert_eq!(
        refreshed.state, "unavailable",
        "a failed virtual creation must record the failure verdict, never the \
         probe's (possibly green) answer: {refreshed:?}"
    );
    assert!(
        refreshed
            .detail
            .contains("the last virtual session failed to start")
            && refreshed.detail.contains("mock: creation failed"),
        "the failure wording must name the virtual spawn verdict: {refreshed:?}"
    );

    // The frozen pref-off resolution: deterministic on every host (the
    // preference collapses the snapshot to "disabled" with an empty detail).
    shared.set_display_pref(false);
    let disabled = shared.virtual_availability();
    assert_eq!(
        disabled.state, "disabled",
        "pref off resolves to the frozen disabled state regardless of the probe"
    );
    assert_eq!(disabled.detail, "");

    // Success arm: the same refresh rides a successful creation (probe
    // verdict; host-dependent, so only the placeholder inequality is pinned
    // here — the failure arm above carries the deterministic assertions).
    let shared = ComputerUseShared::new();
    let mock = Arc::new(Mutex::new(MockState::default()));
    let backend = create_backend_reporting_availability(&shared, true, |_prefer| {
        (
            Ok(Box::new(MockBackend { state: mock }) as Box<dyn ComputerUseBackend>),
            platform::TargetDecision::Virtual,
        )
    })
    .expect("the injected success propagates");
    let _ = backend.capabilities();
    let snapshot = shared.virtual_availability();
    assert_ne!(
        snapshot.detail, placeholder.detail,
        "the placeholder must never survive a refresh (success arm)"
    );
}

/// R12: a preference flipped OFF while a virtual creation is IN FLIGHT must
/// get the plain probe refresh, not the failure record — the guard reads the
/// CURRENT preference, and the factory-time capture (`prefer_virtual: true`)
/// alone would brand the snapshot "the last virtual session failed to start"
/// against a feature the user just switched off.
#[test]
fn create_backend_reporting_availability_honors_a_mid_flight_pref_flip_off() {
    let shared = Arc::new(ComputerUseShared::new());
    let flip = Arc::clone(&shared);
    let err = match create_backend_reporting_availability(&shared, true, move |_prefer| {
        // The user flips OFF while the (slow) virtual creation runs.
        flip.set_display_pref(false);
        (
            Err(ComputerUseError::unavailable("mock: creation failed")),
            platform::TargetDecision::Virtual,
        )
    }) {
        Err(error) => error,
        Ok(_) => panic!("the injected failure must propagate"),
    };
    assert!(err.to_string().contains("mock: creation failed"), "{err}");
    let refreshed = shared.virtual_availability();
    assert_eq!(
        refreshed.state, "disabled",
        "a mid-flight flip-off must leave the frozen pref-off snapshot, never \
         the failure verdict: {refreshed:?}"
    );
    assert!(
        !refreshed.detail.contains("failed to start"),
        "the failure attribution must not describe a target the user declined: \
         {refreshed:?}"
    );
}

/// The failure ATTRIBUTION follows the resolved decision, not the
/// preference: a failed PHYSICAL creation (the probe chose physical, e.g.
/// Xvfb missing, and the physical stack then failed) must not be recorded
/// as "the last virtual session failed to start" — the settings hint would
/// blame a virtual stack that was never attempted.
#[test]
fn create_backend_reporting_availability_attributes_physical_failures_to_physical() {
    let shared = ComputerUseShared::new();
    let err = match create_backend_reporting_availability(&shared, true, |_prefer| {
        (
            Err(ComputerUseError::unavailable("mock: physical stack failed")),
            platform::TargetDecision::Physical,
        )
    }) {
        Err(error) => error,
        Ok(_) => panic!("the injected failure must propagate"),
    };
    assert!(
        err.to_string().contains("mock: physical stack failed"),
        "{err}"
    );
    let snapshot = shared.virtual_availability();
    assert_eq!(snapshot.state, "unavailable");
    assert!(
        snapshot
            .detail
            .contains("the computer use backend failed to start"),
        "a failed physical build must be attributed to the physical backend: {snapshot:?}"
    );
    assert!(
        !snapshot.detail.contains("virtual session"),
        "the virtual wording must not appear for a physical failure: {snapshot:?}"
    );
}

/// The grant_required payload discloses the display target (frozen
/// vocabulary). The mock reports Physical, so the payload must read
/// "physical"; the frozen spellings are "virtual" | "physical" and the
/// frontend treats a missing field as physical (fail-neutral), so presence
/// + spelling is the contract. The vehicle is `left_click`: `open` on a
/// physical target is refused in the capability precheck before the grant
/// flow (R14), so a physical-target grant payload can only be minted by a
/// non-open Input action.
#[tokio::test]
async fn grant_required_payload_carries_the_display_target() {
    let (fixture, _restore) = fixture();
    // No grant: the first Input action fails with GrantRequired and emits.
    let result = fixture
        .tool
        .execute(
            json!({"action": "left_click", "x": 1, "y": 2}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(result.is_ok(), "gate rejections are soft results");
    let events = fixture.events.lock().map(|e| e.clone()).unwrap_or_default();
    let payload = events
        .iter()
        .rev()
        .find(|(name, _)| name == EVENT_GRANT_REQUIRED)
        .map(|(_, p)| p.clone())
        .expect("grant_required emitted");
    assert_eq!(payload["session_id"], "s-test", "{payload}");
    assert_eq!(
        payload["target"], "physical",
        "the mock's recorded target must ride the grant payload: {payload}"
    );
}

/// The audit record's `display_target` reflects the backend's recorded
/// decision: physical for the default mock (a "virtual" value here would
/// mean the fallback decided wrongly), and absent from nothing — every
/// executed/rejected action that passed the capability read carries it.
#[tokio::test]
async fn audit_record_carries_the_display_target() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");
    let result = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "xeyes"}),
            &context(&fixture.workspace),
        )
        .await;
    assert!(result.is_ok());
    let records = read_audit_records(&fixture);
    let record = records
        .iter()
        .find(|r| r.action == "open")
        .expect("the open call is audited");
    assert_eq!(
        record.display_target.as_deref(),
        Some("physical"),
        "the audit must record the mock's physical target: {records:?}"
    );
}

/// A VIRTUAL-target session drives the whole spine: the screenshot receipt
/// carries the virtual marker, the per-OS fidelity note surfaces exactly
/// once (and only on a SUCCESSFUL action — a failed first action must not
/// burn the once-per-session surfacing, since `warnings` never reach the
/// model on an error return), and the audit records the virtual spelling.
/// The Physical-mock twins pin the other direction; no other test drives a
/// Virtual target through the spine at all.
#[tokio::test]
async fn virtual_target_session_surfaces_note_markers_and_audit() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Virtual;
        mock.target_note = "per-OS fidelity note".to_string();
        mock.fidelity_notes = "per-OS residual notes".to_string();
    }
    fixture.shared.grant_session("s-test");

    // First action FAILS (capture error): the error reaches the model, the
    // fidelity note must NOT be considered surfaced yet.
    fixture.mock.lock().capture_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot failure is a soft result").content;
    assert!(
        !text.contains("per-OS fidelity note"),
        "a failed action renders no warnings; the note must stay unsurfaced: {text}"
    );
    assert!(
        !text.contains("per-OS residual notes"),
        "the residual notes ride the same once-per-session channel: {text}"
    );

    // Second action succeeds: the note surfaces WITH the virtual marker, and
    // the audit records the virtual spelling.
    fixture.mock.lock().capture_error = false;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: per-OS fidelity note"),
        "the fidelity note must surface on the first successful action: {text}"
    );
    assert!(
        text.contains("warning: per-OS residual notes"),
        "the virtual target's deeper residual notes must surface on the same \
         channel — they were previously reachable only through error paths: {text}"
    );
    assert!(
        text.contains("[target: isolated virtual display]"),
        "the receipt must carry the virtual marker: {text}"
    );
    let records = read_audit_records(&fixture);
    let shot = records
        .iter()
        .filter(|r| r.action == "screenshot" && r.result == Some("ok".to_string()))
        .next_back()
        .expect("the successful screenshot is audited");
    assert_eq!(
        shot.display_target.as_deref(),
        Some("virtual"),
        "the audit must record the mock's virtual target: {records:?}"
    );

    // Third action: exactly-once — no repeated note.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        !text.contains("per-OS fidelity note"),
        "the fidelity note must surface exactly once per session: {text}"
    );
    assert!(
        !text.contains("per-OS residual notes"),
        "the residual notes must surface exactly once per session: {text}"
    );
}

/// A disclosure the backend appends to the target note AFTER the
/// once-per-session channel spent itself — the concrete case is a
/// mid-session macOS park failure, whose honest overlap disclosure lands
/// in the note while captures already mix in the user's windows — rides
/// the next successful action's warnings as the delta beyond the
/// already-rendered length. Mutation pins: deleting the delta block fails
/// the mid-session assertion below; advancing the snapshot at push time
/// instead of render time drops the delta whenever the carrying action
/// fails — the failing-action legs at the end of this test drive exactly
/// that shape (a failed action between the append and the next successful
/// render must neither show the delta nor lose it).
#[tokio::test]
async fn late_target_note_append_surfaces_as_delta() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Virtual;
        mock.target_note = "base note".to_string();
        mock.fidelity_notes = String::new();
    }
    fixture.shared.grant_session("s-test");

    // First action: the base note surfaces once.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: base note"),
        "the first action surfaces the base note: {text}"
    );

    // Mid-session append (the park-failure shape): the delta rides the next
    // action's warnings and the base note does not repeat.
    fixture.mock.lock().target_note =
        "base note; the display may overlap the user's screens".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: the display may overlap the user's screens"),
        "the appended disclosure must reach the model on the next action: {text}"
    );
    assert!(
        !text.contains("warning: base note"),
        "the base note must not repeat: {text}"
    );

    // The delta is exactly-once too.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        !text.contains("warning: the display may overlap the user's screens"),
        "the delta must surface exactly once: {text}"
    );

    // A SECOND append consumed by a FAILING carrying action: the failed
    // action renders no warnings AND must not advance the snapshot (a
    // push-time advance — the mutation the doc below names — would swallow
    // the delta here). The next success must deliver it.
    fixture.mock.lock().target_note = "base note; the display may overlap \
         the user's screens; and a second appended disclosure"
        .to_string();
    fixture.mock.lock().capture_error = true;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot failure is a soft result").content;
    assert!(
        !text.contains("a second appended disclosure"),
        "a failed carrying action renders no warnings: {text}"
    );
    fixture.mock.lock().capture_error = false;
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: and a second appended disclosure"),
        "a delta consumed by a failed carrying action must surface on the \
         next success — advancing the snapshot before the render would \
         drop it: {text}"
    );
    assert!(
        !text.contains("warning: base note") && !text.contains("warning: the display may overlap"),
        "the earlier base note and delta must not repeat: {text}"
    );
}

/// R15: the late-delta channel is CONTENT-diffed, not length-compared. The
/// macOS park-failure note SHRINKS when a re-park repair clears the
/// disclosure, and a later failure regrows it — with the old
/// strictly-greater length trigger, a regrowth to the previously rendered
/// byte length was invisible, so the second (and every later) failure
/// episode never reached the model. Shrink re-renders the whole note
/// (replacing the model's stale copy); the regrowth then differs from the
/// shrunk snapshot and surfaces as an append again.
#[tokio::test]
async fn target_note_shrink_and_regrowth_resurface_as_deltas() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Virtual;
        mock.target_note = "base note; overlap disclosure".to_string();
        mock.fidelity_notes = String::new();
    }
    fixture.shared.grant_session("s-test");

    // Episode 1: the first action surfaces the whole note.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: base note; overlap disclosure"),
        "the first action surfaces the note: {text}"
    );

    // Repair: the note shrinks back to the base (the macOS re-park
    // cleared the flag) — the whole note re-renders, replacing the model's
    // stale copy.
    fixture.mock.lock().target_note = "base note".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: base note"),
        "a shrunken note re-renders in full: {text}"
    );
    assert!(
        !text.contains("overlap disclosure"),
        "the cleared disclosure must be gone from the re-render: {text}"
    );

    // Recurrence: the note regrows to EXACTLY its previously rendered
    // content — the shape the length comparison went blind on. The delta
    // must still surface.
    fixture.mock.lock().target_note = "base note; overlap disclosure".to_string();
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: overlap disclosure"),
        "a regrown disclosure must re-surface as a delta (the length \
         comparison made this invisible): {text}"
    );

    // Exactly-once holds for the re-surfaced delta too.
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        !text.contains("warning: overlap disclosure") && !text.contains("warning: base note"),
        "the re-surfaced delta must not repeat: {text}"
    );
}

/// The notes-surfacing channel is VIRTUAL-only: a physical session never
/// gains a `warning:` line from `Capabilities.notes` (their notes stay on the
/// unsupported/error interpolations, the pre-R8 shape). Mutation pin for the
/// `target == DisplayTarget::Virtual` gate — dropping the gate fails the
/// assertion below.
#[tokio::test]
async fn physical_session_never_surfaces_the_notes_list() {
    let (fixture, _restore) = fixture();
    {
        let mut mock = fixture.mock.lock();
        mock.display_target = DisplayTarget::Physical;
        mock.target_note = "physical target note".to_string();
        mock.fidelity_notes = "physical residual notes".to_string();
    }
    fixture.shared.grant_session("s-test");
    let result = fixture
        .tool
        .execute(
            json!({"action": "screenshot"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("screenshot").content;
    assert!(
        text.contains("warning: physical target note"),
        "the target-note channel itself is target-agnostic: {text}"
    );
    assert!(
        !text.contains("physical residual notes"),
        "a physical session must not surface the notes list: {text}"
    );
}

/// The `open` audit target stays free-text-free: the program name is
/// model-supplied and a secret can be chunk-spelled across open calls
/// (`open "p"`, `open "a"`, …), exactly the channel the chord redaction
/// exists to keep closed — so the audit records only the arg count and the
/// display target; the model-facing receipt still names the program.
/// Mutation pin (R7 MAJOR-3): reverting to `open {program} with {n} args`
/// fails the first assertion.
#[tokio::test]
async fn open_audit_target_withholds_the_model_free_text() {
    let (fixture, _restore) = fixture();
    // `open` runs only on a virtual target (the physical arm is refused in
    // the precheck, R14) — point the mock at the virtual target so the
    // run-record's redacted target is what gets pinned.
    fixture.mock.lock().display_target = DisplayTarget::Virtual;
    fixture.shared.grant_session("s-test");
    let _ = fixture
        .tool
        .execute(
            json!({"action": "open", "program": "xeyes", "args": ["-a", "-b"]}),
            &context(&fixture.workspace),
        )
        .await;
    let records = read_audit_records(&fixture);
    let record = records
        .iter()
        .find(|r| r.action == "open")
        .expect("the open call is audited");
    let target = record.target.clone().unwrap_or_default();
    assert_eq!(
        target, "open with 2 args",
        "the audit target must carry only the count, never the program text: {target}"
    );
    assert!(
        !target.contains("xeyes") && !target.contains("-a"),
        "neither the program nor the args may ride the audit target line: {target}"
    );
}

/// The backend warnings channel attributes advisories to exactly the action
/// that produced them: a FAILED action's advisory is drained and discarded
/// (it names that action's target, so letting it ride a later action's
/// receipt would misattribute it), while a successful action's advisory
/// renders on its own receipt.
#[tokio::test]
async fn failed_action_drains_backend_warnings_off_the_next_receipt() {
    let (fixture, _restore) = fixture();
    fixture.shared.grant_session("s-test");

    // Action 1 FAILS after the backend recorded its advisory (the real
    // Windows shape: the packaged-target push precedes the fallible run).
    fixture.mock.lock().type_warns_packaged = true;
    fixture.mock.lock().type_error = Some("mock: type failed".to_string());
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hi"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.ok().map(|r| r.content).unwrap_or_default();
    assert!(text.contains("mock: type failed"), "{text}");
    assert!(
        !text.contains("packaged app"),
        "the failed action's advisory must not render on the error receipt: {text}"
    );

    // Action 2 SUCCEEDS: the stranded advisory was drained-and-discarded on
    // the error path, so nothing rides this receipt.
    let result = fixture
        .tool
        .execute(
            json!({"action": "cursor_position"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("cursor_position succeeds").content;
    assert!(
        !text.contains("packaged app"),
        "a stale advisory must never ride a later action's receipt: {text}"
    );

    // Control: the same type SUCCEEDS and its OWN advisory renders.
    fixture.mock.lock().type_error = None;
    let result = fixture
        .tool
        .execute(
            json!({"action": "type", "text": "hi"}),
            &context(&fixture.workspace),
        )
        .await;
    let text = result.expect("type succeeds").content;
    assert!(
        text.contains("packaged app"),
        "a successful action's advisory must render on its receipt: {text}"
    );
}

/// The physical-input lock's dispatch skip (virtual targets) is safe only
/// with the mint path re-locking — the coupling doc in `run` prescribes
/// exactly that now the hidden-desktop stack answers the accessibility
/// queries with a real tree (its Input actions CAN mint a pending). The
/// mint path has no runtime seam on the CI legs (no virtual stack, no
/// physical co-session), so the wiring is pinned at source level — BOTH
/// halves: the binding exists, and the lock call INSIDE it actually runs
/// (r5: a mutant keeping the binding but substituting a no-op for
/// `lock_physical_input()` previously passed everything).
#[test]
fn mint_path_restores_the_physical_input_lock_for_virtual_targets() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/features/computer_use/tool.rs"
    ))
    .expect("tool.rs readable");
    assert!(
        src.contains("let _mint_lock_guard = if target_is_virtual {"),
        "the mint site must take the physical-input lock for virtual targets \
         — the dialog-under-injection window the lock exists to close reopens \
         if a virtual session can mint outside it"
    );
    assert_eq!(
        src.matches(".lock_physical_input()").count(),
        2,
        "exactly two lock acquisitions: the dispatch skip's input-class \
         guard and the mint site's own take — a mint site that keeps the \
         binding but drops the call reopens the dialog-under-injection \
         window with every count and gate still green"
    );
    assert_eq!(
        src.matches(".map_err(|rejection| rejection.message())?,")
            .count(),
        1,
        "the mint binding's Some arm must END in the lock acquisition's own \
         error mapping (an arm that returns a no-op guard compiles but \
         never serializes the mint against physical input). Single-line \
         anchors only: Windows runners check out CRLF, so a `\\n` anchor \
         counts 0 there while every Linux gate stays green (r5 fixwave)"
    );
    assert_eq!(
        src.matches(".then(|| parts.shared.lock_physical_input())")
            .count(),
        1,
        "the dispatch-side skip must stay the OTHER lock consumer (the \
         complement that makes the mint re-take necessary)"
    );
}

/// The ui_tree parser caps, the schema maximums, and the backends' hard
/// ceilings must state ONE value (r6 pin; r7 extended it to actually pin
/// the backend leg): the r5 fixwave aligned the schema to 24/2000 but left
/// the parser at 64/10000 — a schema-validating client could never exceed
/// 24/2000 while a non-validating one was silently shrunk by the backend
/// clamp, so a model re-requesting "larger" per the truncation footer
/// would loop. The parser constants must equal the schema's declared
/// maximums AND the backend ceilings (helpers.rs MAX_TREE_DEPTH/
/// MAX_TREE_NODES — asserted directly here since r7; before that the
/// docstring claimed this leg was pinned while no assertion read it, so a
/// backend drift re-silenced the exact accept-then-shrink gap this pin
/// names).
#[test]
fn ui_tree_parser_caps_match_the_schema_maximums_and_backend_ceilings() {
    // Interface maximums (review P2): the parser and schema stay at the
    // historical 64/10000 — the unchanged Linux AT-SPI writer feeds these
    // values straight into its TreeWriter with no clamp, so tightening the
    // INTERFACE removed previously legal Linux requests. The per-stack
    // EFFECTIVE ceilings are narrower and separately pinned below; the
    // truncation footer is cap-aware so an at-ceiling walk no longer
    // advises larger values (the r6 loop's driver), keeping the
    // accept-then-silently-shrink gap closed without narrowing the
    // interface.
    assert_eq!(MAX_UI_TREE_DEPTH, 64, "interface depth cap");
    assert_eq!(MAX_UI_TREE_NODES, 10_000, "interface node cap");
    let src = include_str!("../tool.rs");
    assert!(
        src.contains("\"maximum\": 64,") && src.contains("\"maximum\": 10000,"),
        "the schema must declare the same maximums the parser enforces — \
         a schema/parser drift reopens the accept-vs-schema gap \
         (the trailing comma makes the needle exact: the old prefix form \
         also matched \"maximum\": 640)"
    );
    // The effective-stack leg (r7, kept): every backend's clamp applies
    // (`tree_budget` and its physical inlining read these exact
    // constants). A drift here would silently change the disclosed
    // effective cap. The platform's `helpers` module is private, so the
    // ceiling DECLARATIONS are pinned at their source instead of through a
    // widened import.
    let helpers = include_str!("../platform/helpers.rs");
    assert!(
        helpers.contains("MAX_TREE_DEPTH: u32 = 24")
            && helpers.contains("MAX_TREE_NODES: u32 = 2000"),
        "the backend ceilings must stay at the disclosed 24/2000 — \
         they are what the macOS/Windows clamps apply and what the \
         description and cap-aware footer disclose"
    );
}
