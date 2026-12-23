//! Windows backend: in-repo GDI BitBlt screen capture (see
//! `capture_monitor_physical` for why xcap's monitor path is not used) +
//! enigo (SendInput) input injection + uiautomation (UI Automation)
//! accessibility tree.
//!
//! Coordinate contract: the process is made Per-Monitor-V2 DPI aware via tao (the thread DPI
//! awareness is read and checked at `new()` time, see the `capabilities` notes), so capture
//! pixels, UIA BoundingRectangle, and SendInput absolute coordinates are all **device physical
//! pixels**; hence `Capture.input_scale_x/y = 1.0`. The multi-monitor virtual desktop origin
//! can be negative and is passed through as-is.
//!
//! **Absolute mouse movement bypasses enigo**: enigo 0.6.1's `Coordinate::Abs` normalizes only
//! against the primary screen (`SM_CXSCREEN`) and does not set `MOUSEEVENTF_VIRTUALDESK`, so
//! when the cursor is on a secondary screen the coordinates get folded onto the primary screen.
//! This module calls `SendInput` directly via windows-sys, normalized against the entire
//! virtual desktop (`move_mouse_abs`); button press/release and keyboard still go through
//! enigo — its click events are relative to the current cursor position (dx=dy=0, no ABSOLUTE
//! flag), so an absolute move landing first is correct.
//!
//! Threads and COM: all objects are constructed, used, and dropped on the backend worker
//! thread (see `super::super::backend::BackendHandle`) and never move across threads. `Enigo`
//! is held inside the struct; `uiautomation::UIAutomation` does not enter the struct because
//! the windows-rs COM interfaces are `!Send` — `new()` initializes COM once on that thread as
//! MTA, and afterwards every UIA call builds and drops a client on the fly. All UIA calls stay
//! on this windowless worker thread, avoiding deadlocks with the WebView UI thread.
//!
//! Known limitations (UIPI / secure desktop / UIA timeouts):
//! - This process runs at medium IL without `uiAccess`, so for target windows **run as
//!   administrator**, SendInput injection is dropped by UIPI and UIA reads return access
//!   denied. Both failure classes are detectable and mapped to explicit `unavailable`: UIA's
//!   access denied (HRESULT 0x80070005) and enigo's reported injection shortfall
//!   (see `map_input_err`).
//! - During the secure desktop (lock screen / UAC consent dialog) and display sleep, capture
//!   is all black and injection and UIA all stop working: an all-black frame is returned as an
//!   explicit `unavailable` error, and things recover automatically after wake.
//! - UIA reads have no transaction timeout: a hung target application can block the call until
//!   the system default COM timeout. The precise semantics have two phases: while a call is in
//!   flight, subsequent requests of that session are **rejected immediately** by the in-flight
//!   flag (no queueing); only after the caller gives up at the call budget timeout do
//!   subsequent requests queue and each burn the entire call budget before erroring. The
//!   worker thread may remain stuck inside the OS call up to the system COM timeout (inherent
//!   limitation).
//! - `\n`/`\t` are split out of typed text and injected as real Return/Tab key clicks: enigo's
//!   `text()` queues both the keystroke and the Unicode control character, double-injecting
//!   newlines on targets that handle both message kinds. `\r` is normalized to `\n` first —
//!   enigo's `text()` injects a bare CR as an ambiguous U+000D key event (extra break/submit
//!   depending on the target), so normalizing keeps one break per line break. Newline
//!   keys go through the regular key path, so a foreground IME treats them like a physical
//!   Enter.
//! - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` and DRM-protected content appear as
//!   black blocks in captures; this is expected system behavior.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

use enigo::{Button, Direction, Enigo, Keyboard, Mouse, Settings};
use uiautomation::UIAutomation;
use uiautomation::types::{ControlType, Point, TreeScope, UIProperty};
use windows::Win32::UI::Accessibility::TreeScope as RawTreeScope;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetWindowDC, HBITMAP, HDC, HGDIOBJ,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput, VkKeyScanExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::super::backend::ComputerUseBackend;
use super::super::guard::raw_element_binding;
use super::super::types::{
    Capabilities, Capture, ComputerUseError, DisplayTarget, ElementInfo, Key, MouseButton,
    ScrollDirection, UiTreeOptions,
};
use super::helpers::{
    CHORD_HOLD_MS, CLICK_SETTLE_MS, DEFAULT_TREE_MAX_DEPTH, DEFAULT_TREE_MAX_NODES,
    DRAG_PRESS_SETTLE_MS, DRAG_STEP_DELAY_MS, DRAG_STEPS, HOLD_CANCEL_POLL_MS, MAX_NAME_CHARS,
    MAX_TREE_DEPTH, MAX_TREE_NODES, MULTI_CLICK_INTERVAL_MS, TYPE_CHUNK_CHARS, TypeRun,
    append_tree_truncation_footers, combine_drag_errors, combine_hold_errors, drag_waypoints,
    map_scroll, map_xcap_err, normalize_typed_newlines, pick_monitor, release_reverse,
    sanitize_name, screening_hit, split_type_runs,
};

/// Defensive cap for climbing from the focused element up to its owning window.
const MAX_ANCESTOR_CLIMB: u32 = 16;

/// Modifier bits of the high byte returned by `VkKeyScanExW` (Win32 docs): bit0=Shift (0x01),
/// bit1=Ctrl (0x02), bit2=Alt (0x04, AltGr = Ctrl+Alt). A nonzero high byte means producing
/// the character requires modifier keys; high bits beyond bit0-2 are undefined in Win32, and
/// the injection plan treats them all fail-closed as "needs a modifier key"
/// (see `char_injection_from_scan`); the check relies only on "high byte nonzero", so no
/// per-bit constants are needed.

/// Return value of `GetAwarenessFromDpiAwarenessContext`: Per-Monitor awareness.
/// (windows-sys `Win32_UI_HiDpi`'s `DPI_AWARENESS_PER_MONITOR_AWARE`.)
const DPI_AWARENESS_PER_MONITOR_AWARE: i32 = 2;
/// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` pseudo-handle (-4).
const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;

// These three user32 entry points live behind the `Win32_UI_HiDpi` feature in
// windows-sys 0.61, which Cargo.toml does not enable; declare them by hand here rather than
// adding the dependency feature (signatures verbatim-identical to the windows-sys HiDpi
// module). Minimum requirement is Windows 10 1607, above the Tauri 2 / WebView2 Win10 baseline.
#[allow(non_snake_case)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetThreadDpiAwarenessContext() -> *mut core::ffi::c_void;
    fn GetAwarenessFromDpiAwarenessContext(value: *mut core::ffi::c_void) -> i32;
    fn AreDpiAwarenessContextsEqual(a: *mut core::ffi::c_void, b: *mut core::ffi::c_void) -> i32;
}

/// Win32 `E_ACCESSDENIED` (0x80070005): the typical signal of a UIA read denied across
/// integrity levels.
const E_ACCESSDENIED: i32 = -2147024891;

/// Whether the thread DPI awareness is Per-Monitor-V2: the awareness level is
/// PER_MONITOR_AWARE(2) and the thread context really is the PMv2 pseudo-handle
/// (Per-Monitor v1 satisfies the former but not the latter). Pure function, easy to unit
/// test; `context_is_pmv2` is `AreDpiAwarenessContextsEqual(ctx, PMv2)`.
fn thread_is_pmv2(awareness: i32, context_is_pmv2: bool) -> bool {
    awareness == DPI_AWARENESS_PER_MONITOR_AWARE && context_is_pmv2
}

/// Whether the current thread's DPI awareness is PMv2 (see `thread_is_pmv2`).
fn thread_dpi_is_pmv2() -> bool {
    // SAFETY: GetThreadDpiAwarenessContext/GetAwarenessFromDpiAwarenessContext
    // are thread-info queries with no lifetime or ownership constraints; a
    // null context is explicitly checked below.
    unsafe {
        let ctx = GetThreadDpiAwarenessContext();
        if ctx.is_null() {
            return false;
        }
        let awareness = GetAwarenessFromDpiAwarenessContext(ctx);
        let is_pmv2_context = AreDpiAwarenessContextsEqual(
            ctx,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 as *mut core::ffi::c_void,
        ) != 0;
        thread_is_pmv2(awareness, is_pmv2_context)
    }
}

/// Injection plan for a single-character key (from the `VkKeyScanExW` layout query).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharInjection {
    /// Layout sends it directly: no modifier needed (plain ASCII letters/digits/punctuation
    /// that needs no Shift), via the existing enigo virtual-key path (shift-state high byte
    /// is 0, enigo's VK conversion is correct).
    Direct,
    /// Producing the character requires a modifier key (Shift/AltGr etc.). enigo sends the
    /// `VkKeyScanExW` shift-state high byte along as a VK too (SendInput succeeds but the
    /// target never receives the character), so the VK chord path must not be used.
    NeedsModifier,
    /// The layout has no such character (e.g. CJK on an English layout); enigo automatically
    /// falls back to KEYEVENTF_UNICODE events on mapping failure, so keep the current path.
    NotInLayout,
}

/// `VkKeyScanExW` return value → injection plan (pure function, easy to unit test). The low
/// byte is the VK, the high byte the modifier bits (`VKSHIFT_*`); a negative return means the
/// layout cannot produce the character. Any nonzero bit of the high byte is treated as
/// "needs a modifier key" (fail-closed): Win32 only defines bit0-2, and unknown high-bit
/// combinations must ask for the modifier rather than inject directly — treating them as
/// Direct would contradict the fail-closed promise made by the module docs/unit tests.
fn char_injection_from_scan(scan: i16) -> CharInjection {
    if scan < 0 {
        return CharInjection::NotInLayout;
    }
    if (scan >> 8) != 0 {
        CharInjection::NeedsModifier
    } else {
        CharInjection::Direct
    }
}

/// Query the injection plan for a character under the target thread's keyboard layout. The
/// layout is taken from the foreground window's thread (consistent with enigo's conversion
/// target), falling back to the current thread's layout when no foreground window exists.
fn char_injection(c: char) -> CharInjection {
    let mut utf16 = [0u16; 2];
    if c.encode_utf16(&mut utf16).len() != 1 {
        // Characters outside the BMP (surrogate pairs) cannot map to a single VK.
        return CharInjection::NotInLayout;
    }
    // SAFETY: GetForegroundWindow/GetWindowThreadProcessId/GetKeyboardLayout
    // are read-only queries; a null hwnd falls back to the thread's layout,
    // and the null_mut pointer arg is the documented "no pid out" form.
    let layout: HKL = unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            GetKeyboardLayout(0)
        } else {
            GetKeyboardLayout(GetWindowThreadProcessId(hwnd, std::ptr::null_mut()))
        }
    };
    // SAFETY: VkKeyScanExW only reads the layout handle and the single
    // UTF-16 code unit produced above.
    char_injection_from_scan(unsafe { VkKeyScanExW(utf16[0], layout) })
}

/// Single axis of a screen/virtual-desktop coordinate → SendInput absolute normalized
/// coordinate (0..=65535). `origin`/`extent` are the origin and size of the normalization
/// domain (the virtual desktop origin can be negative). Pure function, easy to unit test.
fn normalize_abs_axis(value: i32, origin: i32, extent: i32) -> i32 {
    if extent <= 1 {
        // Degenerate (single-pixel/invalid): 0 and 65535 are equivalent, take 0.
        return 0;
    }
    let delta = i64::from(value - origin);
    let den = i64::from(extent - 1);
    // Round half up; negative values (outside the domain) are clamped right after.
    let scaled = (delta * i64::from(65535) + den / 2) / den;
    scaled.clamp(0, i64::from(65535)) as i32
}

/// Read the virtual desktop metrics: (origin x, origin y, width, height), covering all
/// monitors (the origin can be negative).
fn virtual_desktop_metrics() -> (i32, i32, i32, i32) {
    // SAFETY: GetSystemMetrics with SM_*VIRTUALSCREEN indices are pure
    // metric queries returning i32 values; no pointers involved.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Validate the SendInput injection result: a mismatch between injected and requested counts
/// (typically an elevated target window with UIPI blocking the injection) maps to
/// `unavailable` instead of a generic failed — the upper layer can use this to advise the user.
fn check_injection(context: &str, requested: u32, sent: u32) -> Result<(), ComputerUseError> {
    if sent == requested {
        return Ok(());
    }
    Err(ComputerUseError::unavailable(format!(
        "{context}: SendInput injected {sent}/{requested} events — the input was likely blocked \
         by UIPI because the target window is elevated (run as administrator), or because the \
         secure desktop (lock screen / UAC prompt) is active; \
         run Pinvou elevated or use an unelevated target window"
    )))
}

/// BitBlts one monitor's pixels into an RGBA buffer, replicating xcap 0.9.8's
/// `capture_monitor` with two correctness fixes. xcap 0.9.8 (still the newest
/// release upstream) discards `SelectObject`'s previous-object return and lets
/// its cleanup guards drop LIFO, so `DeleteObject` runs while the bitmap is
/// still selected into the memory DC — where it fails silently — leaking one
/// GDI bitmap handle per screenshot until the ~10,000-handle per-process cap
/// makes captures fail process-wide. It also calls `GetDIBits` while the
/// bitmap is still selected into the passed DC, which its documentation
/// explicitly requires against. This version stores and restores the previous
/// object (deselecting before `GetDIBits`), so every object is deletable at
/// cleanup time and nothing leaks.
fn capture_monitor_physical(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ComputerUseError> {
    let Ok(width) = i32::try_from(width) else {
        return Err(ComputerUseError::failed(format!(
            "screen capture: monitor width {width} does not fit i32"
        )));
    };
    let Ok(height) = i32::try_from(height) else {
        return Err(ComputerUseError::failed(format!(
            "screen capture: monitor height {height} does not fit i32"
        )));
    };
    if width <= 0 || height <= 0 {
        return Err(ComputerUseError::failed(format!(
            "screen capture: degenerate monitor size {width}x{height}"
        )));
    }
    // SAFETY: each DC and GDI object below is released before returning, in
    // reverse acquisition order; the bitmap is deselected before both
    // `GetDIBits` and `DeleteObject`.
    unsafe {
        let hwnd = GetDesktopWindow();
        let hdc_window = GetWindowDC(hwnd);
        if hdc_window.is_null() {
            return Err(ComputerUseError::unavailable(
                "screen capture: cannot obtain the desktop window DC",
            ));
        }
        let mut mem_dc: HDC = std::ptr::null_mut();
        let mut bitmap: HBITMAP = std::ptr::null_mut();
        let grabbed: Result<Vec<u8>, ComputerUseError> = (|| {
            mem_dc = CreateCompatibleDC(hdc_window);
            if mem_dc.is_null() {
                return Err(ComputerUseError::unavailable(
                    "screen capture: cannot create a compatible memory DC",
                ));
            }
            bitmap = CreateCompatibleBitmap(hdc_window, width, height);
            if bitmap.is_null() {
                return Err(ComputerUseError::unavailable(
                    "screen capture: cannot create the capture bitmap",
                ));
            }
            let previous = SelectObject(mem_dc, bitmap as HGDIOBJ);
            let blit = BitBlt(mem_dc, 0, 0, width, height, hdc_window, x, y, SRCCOPY);
            // Deselect before GetDIBits (MSDN requirement) — this also makes
            // the DeleteObject below succeed, closing the upstream leak.
            SelectObject(mem_dc, previous);
            if blit == 0 {
                return Err(ComputerUseError::unavailable(
                    "screen capture: BitBlt failed (secure desktop or display sleep?)",
                ));
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height: top-down rows (no bottom-up flip to undo).
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let len = (width as usize) * (height as usize) * 4;
            let mut buffer = vec![0u8; len];
            let lines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                height as u32,
                buffer.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            if lines == 0 {
                return Err(ComputerUseError::unavailable(
                    "screen capture: GetDIBits returned no scan lines",
                ));
            }
            // GetDIBits (BI_RGB, 32bpp) yields B,G,R,x per pixel: swizzle to
            // RGBA in place (xcap's bgra_to_rgba equivalent).
            for pixel in buffer.chunks_exact_mut(4) {
                pixel.swap(0, 2);
                pixel[3] = 255;
            }
            Ok(buffer)
        })();
        // Cleanup in reverse acquisition order, tolerating partial
        // acquisition; failures here are non-fatal (the grab result carries
        // the real error).
        if !bitmap.is_null() {
            DeleteObject(bitmap as HGDIOBJ);
        }
        if !mem_dc.is_null() {
            DeleteDC(mem_dc);
        }
        ReleaseDC(hwnd, hdc_window);
        grabbed
    }
}

fn map_input_err(context: &str, err: enigo::InputError) -> ComputerUseError {
    // enigo returns Simulate("...blocked by UIPI") when SendInput's injected count falls
    // short — the typical scenario is a target window running as administrator with UIPI
    // silently dropping the injected events. Map it to `unavailable` (detectable, with
    // guidance) instead of a generic failed.
    if let enigo::InputError::Simulate(msg) = &err {
        if msg.contains("UIPI") {
            return ComputerUseError::unavailable(format!(
                "{context}: input was blocked by UIPI — the target window is likely elevated \
                 (run as administrator), or the secure desktop (lock screen / UAC prompt) is \
                 active; run Pinvou elevated or use an unelevated target window"
            ));
        }
    }
    ComputerUseError::failed(format!("{context}: {err}"))
}

/// `TreeScope_Element | TreeScope_Children` as the raw UIA flag value. UIA's
/// `TreeScope` is a bitmask; the `uiautomation` crate models it as a plain
/// enum, so the combination the per-node descent needs has no variant.
const TREE_SCOPE_ELEMENT_AND_CHILDREN: i32 = 3;

/// The tree range a cache request covers.
///
/// Not `uiautomation::types::TreeScope`, which cannot express
/// `Element | Children` (see [`TREE_SCOPE_ELEMENT_AND_CHILDREN`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheScope {
    /// The retrieved element only.
    Element,
    /// The retrieved element **and** its direct children.
    ElementAndChildren,
}

pub(crate) fn map_uia_err(context: &str, err: uiautomation::Error) -> ComputerUseError {
    if err.code() == E_ACCESSDENIED {
        ComputerUseError::unavailable(format!(
            "{context}: access denied reading UI Automation data — the target window is likely \
             elevated (run as administrator); UIPI blocks cross-integrity-level access"
        ))
    } else {
        ComputerUseError::failed(format!("{context}: {err}"))
    }
}

/// The result of `map_key`. Ordinary keys yield an enigo key; characters that need a modifier
/// (like '+') require switching to the direct Unicode injection channel when they are the
/// whole chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MappedKey {
    Key(enigo::Key),
    /// The character needs a modifier to be produced and the chord contains only it: inject
    /// directly via `Keyboard::text` and KEYEVENTF_UNICODE (independent of layout and IME).
    /// Note this channel does down+up immediately, so `hold_key`'s held semantics do not apply.
    UnicodeOnly(char),
}

/// Map according to the `Key::Char` layout injection plan and the chord length (pure
/// function, easy to unit test). Characters that need a modifier (like '+'; enigo would send
/// the `VkKeyScanExW` shift-state high byte along as a VK and the target would never receive
/// the character):
/// - the chord has other keys besides the character → error explicitly;
/// - the chord is only the character → return [`MappedKey::UnicodeOnly`] and let the caller
///   take the Unicode channel.
fn map_char_with_plan(
    c: char,
    plan: CharInjection,
    chord_len: usize,
) -> Result<MappedKey, ComputerUseError> {
    match plan {
        // Direct: enigo's VK conversion is correct; NotInLayout: enigo automatically falls
        // back to Unicode events.
        CharInjection::Direct | CharInjection::NotInLayout => {
            Ok(MappedKey::Key(enigo::Key::Unicode(c)))
        }
        CharInjection::NeedsModifier => {
            if chord_len > 1 {
                // No echo of the character (this string lands in the audit
                // log's error field verbatim), and no "requires shift"
                // claim: the blocker is any modifier keyboard state
                // (Shift/AltGr) that a chord cannot express.
                Err(ComputerUseError::failed(
                    "character cannot be typed as part of a modifier chord (it needs a \
                     Shift/AltGr keyboard state chords cannot express); use the type action \
                     for text",
                ))
            } else {
                Ok(MappedKey::UnicodeOnly(c))
            }
        }
    }
}

/// This crate's `Key` → enigo key. `Char` first goes through `VkKeyScanExW` for the layout
/// injection plan (see [`map_char_with_plan`]); named keys map directly. The layout is taken
/// from the foreground window's thread, consistent with enigo's conversion target.
fn map_key(key: Key, chord_len: usize) -> Result<MappedKey, ComputerUseError> {
    use enigo::Key as EK;
    let mapped = match key {
        Key::Control => EK::Control,
        Key::Alt => EK::Alt,
        Key::Shift => EK::Shift,
        Key::Meta => EK::Meta,
        Key::Enter => EK::Return,
        Key::Escape => EK::Escape,
        Key::Tab => EK::Tab,
        Key::Space => EK::Space,
        Key::Backspace => EK::Backspace,
        Key::Delete => EK::Delete,
        Key::Insert => EK::Insert,
        Key::Up => EK::UpArrow,
        Key::Down => EK::DownArrow,
        Key::Left => EK::LeftArrow,
        Key::Right => EK::RightArrow,
        Key::Home => EK::Home,
        Key::End => EK::End,
        Key::PageUp => EK::PageUp,
        Key::PageDown => EK::PageDown,
        Key::Function(n) => match n {
            1 => EK::F1,
            2 => EK::F2,
            3 => EK::F3,
            4 => EK::F4,
            5 => EK::F5,
            6 => EK::F6,
            7 => EK::F7,
            8 => EK::F8,
            9 => EK::F9,
            10 => EK::F10,
            11 => EK::F11,
            12 => EK::F12,
            other => {
                return Err(ComputerUseError::failed(format!(
                    "function key f{other} is outside the supported f1..=f12 range"
                )));
            }
        },
        Key::Char(c) => return map_char_with_plan(c, char_injection(c), chord_len),
    };
    Ok(MappedKey::Key(mapped))
}

fn map_mouse_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

/// Node budget and sequence numbers for tree serialization.
pub(crate) struct TreeWriter {
    pub(crate) next_index: u32,
    pub(crate) remaining: u32,
    pub(crate) truncated: bool,
    /// The depth budget cut off descendants that exist but were not serialized;
    /// surfaced in the footer alongside node-budget truncation.
    pub(crate) truncated_by_depth: bool,
}

/// Single-line format: `[i] role "name" (x,y,w,h) flags`, with flags omitted when there are none.
fn format_tree_line(
    index: u32,
    depth: u32,
    element: &uiautomation::UIElement,
) -> Result<String, ComputerUseError> {
    let control_type = element
        .get_cached_control_type()
        .map_err(|e| map_uia_err("ui_tree control type", e))?;
    let name = sanitize_name(
        &element
            .get_cached_name()
            .map_err(|e| map_uia_err("ui_tree name", e))?,
        MAX_NAME_CHARS,
    );
    let rect = element
        .get_cached_bounding_rectangle()
        .map_err(|e| map_uia_err("ui_tree bounds", e))?;
    let mut flags = String::new();
    if !element.is_cached_enabled().unwrap_or(true) {
        flags.push_str(" disabled");
    }
    if element.has_cached_keyboard_focus().unwrap_or(false) {
        flags.push_str(" focused");
    }
    if element.is_cached_offscreen().unwrap_or(false) {
        flags.push_str(" offscreen");
    }
    if element.is_cached_password().unwrap_or(false) {
        flags.push_str(" password");
    }
    let mut line = String::new();
    let _ = write!(
        line,
        "{indent}[{index}] {control_type:?} \"{name}\" ({x},{y},{w},{h}){flags}",
        indent = "  ".repeat(depth as usize),
        x = rect.get_left(),
        y = rect.get_top(),
        // Saturating, not plain subtraction (r7): the rect comes from a
        // cross-process UIA provider, and a hostile one can answer
        // left = i32::MIN, right = i32::MAX — the plain difference
        // overflows (debug panic; release wraps negative, clamped to a
        // bogus 0-size row).
        w = rect.get_right().saturating_sub(rect.get_left()).max(0),
        h = rect.get_bottom().saturating_sub(rect.get_top()).max(0),
    );
    Ok(line)
}

/// Assemble an [`ElementInfo`] from a single element fetched with an Element-scope cache
/// request (used by `focused_element` and `element_at_point`). Fail-closed: any property
/// read failure errors out, never producing a partial ElementInfo — most critically
/// `is_cached_password`, the authoritative signal for a password field (the password
/// variant of an Edit control must have it set; browser-drawn password fields expose it
/// too): `unwrap_or(false)` would silently pass password fields off as ordinary elements,
/// defeating the T3 screening. `context` prefixes the error messages.
pub(crate) fn element_info_from_cache(
    context: &str,
    element: &uiautomation::UIElement,
) -> Result<ElementInfo, ComputerUseError> {
    let control_type = element
        .get_cached_control_type()
        .map_err(|e| map_uia_err(&format!("{context} control type"), e))?;
    let name = element
        .get_cached_name()
        .map_err(|e| map_uia_err(&format!("{context} name"), e))?;
    let rect = element
        .get_cached_bounding_rectangle()
        .map_err(|e| map_uia_err(&format!("{context} bounds"), e))?;
    let secure = element
        .is_cached_password()
        .map_err(|e| map_uia_err(&format!("{context} password"), e))?;
    let display_name = sanitize_name(&name, MAX_NAME_CHARS);
    let role = format!("{control_type:?}");
    // Bound while the raw strings are still in scope (see `raw_binding`).
    // Disclosed collapse: an element whose cached name is empty binds
    // hash("", role), so every empty-named element of the same role shares
    // one binding — and the binding is (name, role), not element identity,
    // so raw-identical labels in different windows bind alike. The macOS and
    // Linux producers collapse the same way and the tool description
    // discloses the class; distinguishing true identity needs a
    // platform-stable element id and is tracked as a follow-up.
    let raw_binding = raw_element_binding(&name, &role);
    Ok(ElementInfo {
        role,
        name_screening_hit: screening_hit(&name),
        raw_binding,
        name: display_name,
        x: rect.get_left(),
        y: rect.get_top(),
        // Saturating like format_tree_line (r7): a hostile provider's
        // extreme rect must not overflow the width/height subtraction.
        width: rect.get_right().saturating_sub(rect.get_left()).max(0),
        height: rect.get_bottom().saturating_sub(rect.get_top()).max(0),
        secure,
    })
}

/// Serialize a subtree: fetch "this node + direct children" per node via a Children-scope
/// cache request; the node budget (`writer.remaining`) bounds the number of cross-process
/// round-trips — the total fetch scale of the whole tree is thereby bounded. Elements may be
/// destroyed while queued: a single-node fetch failure is treated as "this branch ended" and
/// does not sink the whole fetch. `cancel` is the caller-timeout flag (same flag the
/// type/drag/hold paths receive): it is polled adjacent to every node fetch, so a traversal
/// the caller already abandoned stops at the next fetch instead of burning the remaining
/// node budget on cross-process COM calls. One in-flight fetch itself stays uninterruptible
/// up to the COM timeout (inherent, see the module docs).
pub(crate) fn write_tree_node(
    element: &uiautomation::UIElement,
    cache: &uiautomation::core::UICacheRequest,
    depth: u32,
    max_depth: u32,
    writer: &mut TreeWriter,
    out: &mut String,
    cancel: Option<&AtomicBool>,
) -> Result<(), ComputerUseError> {
    if writer.remaining == 0 {
        writer.truncated = true;
        return Ok(());
    }
    // Cancellation checkpoint adjacent to the fetch: after the caller's timeout latches the
    // flag, thousands of queued node fetches (up to MAX_TREE_NODES) must not keep issuing
    // COM round-trips.
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(ComputerUseError::unavailable(
            "ui_tree was cancelled (caller timeout or stop); the remaining nodes were \
             not fetched",
        ));
    }
    // Fetch failures do not consume budget: destroyed elements must not crowd out slots for
    // visible nodes.
    //
    // Access denied is the exception, and this is the leg where it actually
    // happens: `build_updated_cache` is the cross-process call, so an elevated
    // target blocked by UIPI fails HERE. (The cached getters below read a
    // local record; per UIA they report "not in the cache", never
    // E_ACCESSDENIED.) Swallowing it returned an empty tree and `Ok` — the
    // caller could not tell "nothing on screen" from "not allowed to look".
    //
    // It is only propagated while the tree is still empty. Once any node has
    // been serialized the denial is a single inaccessible branch inside a
    // usable tree, which is the same churn the tolerated arm exists for, and
    // failing the whole call over it would be worse than the partial answer.
    let cached = match element.build_updated_cache(cache) {
        Ok(cached) => cached,
        Err(error) if writer.next_index == 0 && error.code() == E_ACCESSDENIED => {
            return Err(map_uia_err("ui_tree node fetch", error));
        }
        Err(_) => return Ok(()),
    };
    writer.remaining -= 1;
    let index = writer.next_index;
    writer.next_index += 1;
    // Line formatting reads the cached name/control type; a cached property
    // read can still fail for an element dying between the cache fill and
    // serialization — the same churn the fetch leg tolerates. Treat it as
    // "this branch ended" too: fall back to a nameless line for this node
    // and keep the tree usable instead of failing the whole call.
    //
    // Access denied is NOT churn and is not tolerated: it means the target is
    // elevated and UIPI is blocking the read, which the caller has to be told
    // about instead of being handed an anonymous tree. Swallowing every error
    // class here is what let a cache request that never cached the node's own
    // properties render an entire tree as `<unreadable element>` without one
    // error surfacing.
    // `format_tree_line` has already run its errors through `map_uia_err`, so
    // the access-denied class arrives as `Unavailable`; every other read
    // failure is `Failed` and stays tolerated.
    let line = match format_tree_line(index, depth, &cached) {
        Ok(line) => line,
        Err(error @ ComputerUseError::Unavailable { .. }) => return Err(error),
        Err(_) => format!(
            "{}[{}] <unreadable element>",
            "  ".repeat(depth as usize),
            index
        ),
    };
    let _ = writeln!(out, "{line}");
    // Children were already fetched in the same cache request; enumeration failure is likewise
    // treated as "this branch ended".
    let Ok(children) = cached.get_cached_children() else {
        return Ok(());
    };
    if depth >= max_depth {
        // Descendants exist below the depth budget but are skipped: flag truncation
        // (same contract as a spent node budget) so the footer tells the caller to
        // raise max_depth.
        if children.first().is_some() {
            writer.truncated_by_depth = true;
        }
        return Ok(());
    }
    let mut children = children.iter();
    while let Some(child) = children.next() {
        write_tree_node(child, cache, depth + 1, max_depth, writer, out, cancel)?;
        // Budget spent is real truncation only when a further child actually
        // exists and is skipped: hitting zero on the last child means the
        // tree was serialized completely (the entry check above is the
        // authoritative signal for a genuinely skipped node).
        if writer.remaining == 0 && children.next().is_some() {
            writer.truncated = true;
            break;
        }
    }
    Ok(())
}

pub(super) struct WindowsComputerUseBackend {
    enigo: Enigo,
    /// The thread DPI awareness conclusion read once at `new()`: when not Per-Monitor-V2,
    /// `capabilities().notes` declares that the coordinate assumption is doubtful (no hard failure).
    dpi_pmv2: bool,
    /// Cancel flag set after the caller times out: the type/chord/drag/click/ui_tree paths
    /// poll it at their between-step cancellation checkpoints, so abandoned requests stop
    /// issuing further injections/reads at the next checkpoint (one in-flight OS call stays
    /// uninterruptible, see the module docs).
    cancel: Option<Arc<AtomicBool>>,
    // Note: does not hold uiautomation::UIAutomation — the windows-rs COM interface types are
    // !Send (IUIAutomation contains NonNull), while ComputerUseBackend requires Send.
    // Instead, new() initializes COM MTA once on the worker thread, and every UIA call builds
    // and drops a client via uia_client() on the fly (CoCreateInstance overhead is negligible
    // for once-per-turn calls).
}

/// Free wrapper for the helper process (crate-internal): the identical cache
/// request the physical backend builds, addressable without a backend value
/// and with a name that reads like the physical stack's cache entry point
/// (a widened associated function would serve the same purpose — this
/// wrapper is the named alias the helper imports by path).
pub(crate) fn build_tree_cache(
    uia: &UIAutomation,
) -> Result<uiautomation::core::UICacheRequest, ComputerUseError> {
    WindowsComputerUseBackend::property_cache(uia, CacheScope::ElementAndChildren)
}

/// Free wrapper for the helper process (crate-internal): the SINGLE-ELEMENT
/// cache request the physical stack's `element_at_point`/`focused_element`
/// build (`CacheScope::Element` — the single-element serializer never reads
/// cached children, so the ElementAndChildren enumeration would be pure
/// per-query overhead riding every keystroke-path read).
pub(crate) fn build_element_cache(
    uia: &UIAutomation,
) -> Result<uiautomation::core::UICacheRequest, ComputerUseError> {
    WindowsComputerUseBackend::property_cache(uia, CacheScope::Element)
}

impl WindowsComputerUseBackend {
    fn new() -> Result<Self, ComputerUseError> {
        let enigo = Enigo::new(&Settings::default()).map_err(|err| {
            ComputerUseError::unavailable(format!("cannot initialize SendInput backend: {err}"))
        })?;
        // Initialize COM as MTA on the worker thread (UIAutomation::new includes
        // CoInitializeEx), then drop the client; an MTA apartment is
        // process-wide — it lives until CoUninitialize balances the init or
        // the process exits, not until this thread ends (the crate does not
        // CoUninitialize; r7 wording).
        let _com_mta_init = UIAutomation::new().map_err(|err| {
            ComputerUseError::unavailable(format!(
                "cannot initialize UI Automation (COM MTA): {err}"
            ))
        })?;
        // The coordinate contract presumes the process is Per-Monitor-V2 DPI aware (set by
        // tao). Read the thread awareness once to verify; when not PMv2, only declare it in
        // the capabilities notes (no hard failure).
        let dpi_pmv2 = thread_dpi_is_pmv2();
        Ok(Self {
            enigo,
            dpi_pmv2,
            cancel: None,
        })
    }

    /// Build a UIA client on the fly. Requires COM to be initialized on the current thread
    /// (guaranteed by new()).
    fn uia_client(&self) -> Result<UIAutomation, ComputerUseError> {
        UIAutomation::new_direct().map_err(|err| {
            ComputerUseError::unavailable(format!("cannot create UI Automation client: {err}"))
        })
    }

    /// Property cache request: merges many per-node cross-process COM round-trips into a
    /// single batched read. `scope` gives the tree range of the cached fetch (`ui_tree`'s
    /// per-node descent needs the element **and** its children; single-element reads need
    /// the element); scopes beyond `Element` apply the control-view filter, consistent with
    /// the UIA standard view.
    fn property_cache(
        uia: &UIAutomation,
        scope: CacheScope,
    ) -> Result<uiautomation::core::UICacheRequest, ComputerUseError> {
        let cache = uia
            .create_cache_request()
            .map_err(|e| map_uia_err("ui_tree cache request", e))?;
        for property in [
            UIProperty::Name,
            UIProperty::ControlType,
            UIProperty::BoundingRectangle,
            UIProperty::IsEnabled,
            UIProperty::HasKeyboardFocus,
            UIProperty::IsOffscreen,
            UIProperty::IsPassword,
        ] {
            cache
                .add_property(property)
                .map_err(|e| map_uia_err("ui_tree cache request", e))?;
        }
        match scope {
            CacheScope::Element => cache
                .set_tree_scope(TreeScope::Element)
                .map_err(|e| map_uia_err("ui_tree cache scope", e))?,
            CacheScope::ElementAndChildren => {
                // UIA caches the retrieved element's own properties only when the scope
                // includes `TreeScope_Element`: "if you set only TreeScope_Children ... the
                // properties of children of that element are cached, but not those of the
                // element itself. To ensure that caching is done for the retrieved element
                // itself, you must include TreeScope_Element." With `Children` alone every
                // `get_cached_*` on the node failed, and because `write_tree_node` treats a
                // formatting failure as element churn the descent emitted a correctly shaped
                // tree in which every node read `<unreadable element>`.
                //
                // The crate's `TreeScope` enum cannot express the combination (no combined
                // variant, and `Subtree` would restore the unbounded whole-subtree fetch the
                // per-node descent replaced), so the value is set on the underlying COM
                // interface.
                // SAFETY: `cache` owns the interface for the duration of the call and
                // `SetTreeScope` only stores a scalar on it.
                unsafe {
                    cache
                        .as_ref()
                        .SetTreeScope(RawTreeScope(TREE_SCOPE_ELEMENT_AND_CHILDREN))
                }
                .map_err(|e| ComputerUseError::failed(format!("ui_tree cache scope: {e}")))?;
            }
        }
        if scope != CacheScope::Element {
            let control_view = uia
                .get_control_view_condition()
                .map_err(|e| map_uia_err("ui_tree cache filter", e))?;
            cache
                .set_tree_filter(control_view)
                .map_err(|e| map_uia_err("ui_tree cache filter", e))?;
        }
        Ok(cache)
    }

    /// The tree's root: the top-level window owning the focused element. When the focus
    /// cannot be obtained, fail explicitly (fail-closed), **never fall back to the desktop
    /// root** — the full desktop tree can reach tens of thousands of nodes, and a fallback
    /// would render the per-level budgets meaningless.
    fn focused_window_root(
        uia: &UIAutomation,
    ) -> Result<uiautomation::UIElement, ComputerUseError> {
        let focused = uia
            .get_focused_element()
            .map_err(|e| map_uia_err("ui_tree (no focused element)", e))?;
        let walker = match uia.get_raw_view_walker() {
            Ok(walker) => walker,
            Err(_) => return Ok(focused),
        };
        let mut current = focused;
        for _ in 0..MAX_ANCESTOR_CLIMB {
            if current.get_control_type() == Ok(ControlType::Window) {
                return Ok(current);
            }
            match walker.get_parent(&current) {
                Ok(parent) => {
                    // Defend against a self-looping parent chain (the desktop root's parent
                    // is itself or the call fails outright).
                    if uia.compare_elements(&parent, &current).unwrap_or(false) {
                        return Ok(current);
                    }
                    current = parent;
                }
                Err(_) => return Ok(current),
            }
        }
        Ok(current)
    }

    /// Press all keys (rolling back those already pressed on error), pause, then release in reverse.
    fn chord(&mut self, keys: &[Key], hold: Duration) -> Result<(), ComputerUseError> {
        let mut pressed: Vec<enigo::Key> = Vec::with_capacity(keys.len());
        for key in keys {
            let mapped = match map_key(*key, keys.len()) {
                Ok(MappedKey::Key(mapped)) => mapped,
                // Only possible when the chord is this single character: switch to the direct
                // Unicode injection (same channel as type_text; KEYEVENTF_UNICODE does not
                // depend on the layout).
                Ok(MappedKey::UnicodeOnly(c)) => {
                    return self
                        .enigo
                        .text(&c.to_string())
                        .map_err(|err| map_input_err("key chord", err));
                }
                Err(err) => {
                    // Chord resolution failed midway: release the pressed modifiers first to
                    // avoid stuck keys.
                    let _ = release_reverse(&pressed, &mut self.enigo);
                    return Err(err);
                }
            };
            if let Err(err) = self.enigo.key(mapped, Direction::Press) {
                let _ = release_reverse(&pressed, &mut self.enigo);
                return Err(map_input_err("key press", err));
            }
            pressed.push(mapped);
        }
        // Chunk the hold so a stop/timeout latches within HOLD_CANCEL_POLL_MS
        // instead of waiting out the whole hold (up to 30 s). The keys are
        // always released by the common release below, whether the hold ran
        // out or was cancelled — and a FAILED release is surfaced, never the
        // all-clear (the shared combine_hold_errors merge — the same helper
        // the virtual stacks and the other physical paths use, R18).
        let mut remaining = hold;
        while remaining > Duration::ZERO {
            if self
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return combine_hold_errors(
                    Err(ComputerUseError::unavailable(
                        "hold was cancelled (caller timeout or stop)",
                    )),
                    release_reverse(&pressed, &mut self.enigo)
                        .map_err(|err| map_input_err("key release", err)),
                );
            }
            let step = remaining.min(Duration::from_millis(HOLD_CANCEL_POLL_MS));
            sleep(step);
            remaining -= step;
        }
        release_reverse(&pressed, &mut self.enigo).map_err(|err| map_input_err("key release", err))
    }

    /// Multi-monitor-correct absolute movement: calls `SendInput` directly via windows-sys,
    /// normalized against the entire virtual desktop (`MOUSEEVENTF_VIRTUALDESK`, whose origin
    /// can be negative). enigo 0.6.1's `Coordinate::Abs` normalizes only against the primary
    /// screen (`SM_CXSCREEN`), so a click while the cursor is on a secondary screen would land
    /// on the primary screen; hence absolute movement must be self-implemented. Button events
    /// are relative to the current cursor position, so landing the move first suffices.
    fn move_mouse_abs(&mut self, x: i32, y: i32) -> Result<(), ComputerUseError> {
        let (vx, vy, vw, vh) = virtual_desktop_metrics();
        // Construct the union via field literals (safe) rather than zeroing and patching.
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: normalize_abs_axis(x, vx, vw),
                    dy: normalize_abs_axis(y, vy, vh),
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: SendInput copies the single fully-initialized INPUT by
        // value from a valid reference; the size matches the pointed-to type.
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        check_injection("mouse move", 1, sent)
    }
}

impl ComputerUseBackend for WindowsComputerUseBackend {
    fn capabilities(&self) -> Capabilities {
        let mut notes = "windows: physical-pixel coordinates on the full virtual desktop \
                         (multi-monitor safe); elevated (run as administrator) target windows \
                         are blocked by UIPI — detection is best-effort (injection shortfalls \
                         and UIA access-denied are reported as unavailable), actions should be \
                         verified with a follow-up screenshot; display sleep / secure desktop \
                         (lock screen / UAC) surfaces as black-frame capture errors; UIA reads \
                         have no transaction timeout — a hung target app can stall the call up \
                         to the system default COM timeout (session-level call timeout still \
                         applies)"
            .to_string();
        if !self.dpi_pmv2 {
            notes.push_str(
                "; DPI: thread is not per-monitor-v2 aware — the physical-pixel coordinate \
                 assumption may not hold and coordinates may be virtualized",
            );
        }
        Capabilities {
            screenshot: true,
            input: true,
            ui_tree: true,
            notes,
            target: DisplayTarget::Physical,
            target_note: String::new(),
        }
    }

    fn capture(&mut self) -> Result<Capture, ComputerUseError> {
        let cursor = self.cursor_position().ok();
        let monitor = pick_monitor(cursor)?;
        let origin_x = monitor
            .x()
            .map_err(|err| map_xcap_err("monitor origin", err))?;
        let origin_y = monitor
            .y()
            .map_err(|err| map_xcap_err("monitor origin", err))?;
        let width = monitor
            .width()
            .map_err(|err| map_xcap_err("monitor size", err))?;
        let height = monitor
            .height()
            .map_err(|err| map_xcap_err("monitor size", err))?;
        // In-repo GDI grab (see `capture_monitor_physical`): xcap 0.9.8's
        // monitor path leaks one GDI bitmap handle per screenshot.
        let mut rgba = capture_monitor_physical(origin_x, origin_y, width, height)?;
        // The alpha channel is already opaque (set during the BGRx→RGBA
        // swizzle); this pass additionally detects all-black frames (secure
        // desktop / protected content / genuinely black screens).
        let mut all_black = true;
        for pixel in rgba.chunks_exact_mut(4) {
            if all_black && (pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0) {
                all_black = false;
            }
        }
        if all_black {
            return Err(ComputerUseError::unavailable(
                "captured frame is entirely black — likely the secure desktop (lock screen or \
                 UAC prompt) or capture-protected content; an entirely black fullscreen app or \
                 a powered-off display can look the same, so verify with a follow-up capture \
                 after any display change",
            ));
        }
        Ok(Capture {
            rgba,
            width,
            height,
            origin_x,
            origin_y,
            input_scale_x: 1.0,
            input_scale_y: 1.0,
            input_aligned: true,
        })
    }

    fn cursor_position(&mut self) -> Result<(i32, i32), ComputerUseError> {
        self.enigo
            .location()
            .map_err(|err| map_input_err("cursor position", err))
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<(), ComputerUseError> {
        // Absolute movement takes the own SendInput path (full virtual-desktop normalization,
        // multi-monitor safe).
        self.move_mouse_abs(x, y)
    }

    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), ComputerUseError> {
        let button = map_mouse_button(button);
        // Let the previous move settle before clicking, avoiding a click at the stale cursor position.
        sleep(Duration::from_millis(CLICK_SETTLE_MS));
        for i in 0..count.max(1) {
            // Same abandonment contract as type/drag: a multi-click request the caller
            // already abandoned (up to 255 clicks × MULTI_CLICK_INTERVAL_MS) must stop at
            // the next iteration; clicks already injected are not undone.
            if self
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Err(ComputerUseError::unavailable(
                    "click was cancelled (caller timeout or stop); already injected clicks \
                     are not undone",
                ));
            }
            self.enigo
                .button(button, Direction::Click)
                .map_err(|err| map_input_err("mouse click", err))?;
            if i + 1 < count {
                sleep(Duration::from_millis(MULTI_CLICK_INTERVAL_MS));
            }
        }
        Ok(())
    }

    fn mouse_down(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.enigo
            .button(map_mouse_button(button), Direction::Press)
            .map_err(|err| map_input_err("mouse down", err))
    }

    fn mouse_up(&mut self, button: MouseButton) -> Result<(), ComputerUseError> {
        self.enigo
            .button(map_mouse_button(button), Direction::Release)
            .map_err(|err| map_input_err("mouse up", err))
    }

    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<(), ComputerUseError> {
        self.move_mouse_abs(from.0, from.1)?;
        sleep(Duration::from_millis(CLICK_SETTLE_MS));
        self.enigo
            .button(Button::Left, Direction::Press)
            .map_err(|err| map_input_err("drag press", err))?;
        sleep(Duration::from_millis(DRAG_PRESS_SETTLE_MS));
        let result = (|| {
            for (x, y) in drag_waypoints(from, to, DRAG_STEPS) {
                // Same abandonment contract as type_text and the Linux drag:
                // a request the caller already abandoned must stop at the
                // next waypoint — otherwise it keeps holding the physical
                // button for the whole interpolated path. The common release
                // below always runs.
                if self
                    .cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::SeqCst))
                {
                    return Err(ComputerUseError::unavailable(
                        "drag was cancelled (caller timeout or stop); the button is \
                         released and the pointer stays at the last waypoint",
                    ));
                }
                self.move_mouse_abs(x, y)?;
                sleep(Duration::from_millis(DRAG_STEP_DELAY_MS));
            }
            Ok(())
        })();
        // The button must be released regardless of whether the path movement errored, so the
        // mouse does not stay stuck pressed.
        let release = self
            .enigo
            .button(Button::Left, Direction::Release)
            .map_err(|err| map_input_err("drag release", err));
        combine_drag_errors(result, release)
    }

    fn scroll(&mut self, direction: ScrollDirection, clicks: u32) -> Result<(), ComputerUseError> {
        let (axis, length) = map_scroll(direction, clicks);
        self.enigo
            .scroll(length, axis)
            .map_err(|err| map_input_err("scroll", err))
    }

    fn type_text(&mut self, text: &str) -> Result<(), ComputerUseError> {
        // Direct Unicode injection (KEYEVENTF_UNICODE), bypassing the IME — Chinese lands
        // straight in the focused field. enigo's text() builds the whole text into one
        // SendInput, but low-level keyboard hooks (AV/anti-keylogger products) process each
        // event synchronously, and long text can legitimately exceed the call budget in such
        // environments — chunking plus between-run cancellation checks shrink the upper
        // bound of zombie injection after a caller timeout from the whole text to one run.
        // enigo's text() queues BOTH a Return/Tab click and the Unicode control character
        // for '\n'/'\t', double-injecting newlines on targets that handle both — so
        // newlines and tabs are split out and injected as real key clicks (same shape as
        // the Linux backend's real Return). '\r' stays in no Text chunk at all: it is
        // normalized to '\n' up front (see normalize_typed_newlines).
        let text = normalize_typed_newlines(text);
        for run in split_type_runs(&text, TYPE_CHUNK_CHARS) {
            if let Some(flag) = &self.cancel {
                if flag.load(Ordering::SeqCst) {
                    return Err(ComputerUseError::unavailable(
                        "type text was cancelled (caller timeout or stop); characters \
                         already injected are not undone",
                    ));
                }
            }
            let result = match run {
                TypeRun::Text(chunk) => self
                    .enigo
                    .text(&chunk)
                    .map_err(|err| map_input_err("type text", err)),
                TypeRun::Return => self
                    .enigo
                    .key(enigo::Key::Return, Direction::Click)
                    .map_err(|err| map_input_err("type text newline", err)),
                TypeRun::Tab => self
                    .enigo
                    .key(enigo::Key::Tab, Direction::Click)
                    .map_err(|err| map_input_err("type text tab", err)),
            };
            result?;
        }
        Ok(())
    }

    fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) {
        self.cancel = flag;
    }

    fn key_chord(&mut self, keys: &[Key]) -> Result<(), ComputerUseError> {
        self.chord(keys, Duration::from_millis(CHORD_HOLD_MS))
    }

    fn hold_key(&mut self, keys: &[Key], ms: u64) -> Result<(), ComputerUseError> {
        self.chord(keys, Duration::from_millis(ms))
    }

    fn ui_tree(&mut self, opts: &UiTreeOptions) -> Result<String, ComputerUseError> {
        let max_depth = opts
            .max_depth
            .unwrap_or(DEFAULT_TREE_MAX_DEPTH)
            .min(MAX_TREE_DEPTH);
        let max_nodes = opts
            .max_nodes
            .unwrap_or(DEFAULT_TREE_MAX_NODES)
            .min(MAX_TREE_NODES);
        let uia = self.uia_client()?;
        let root = Self::focused_window_root(&uia)?;
        // Per-node descent: each node fetches "itself + direct children" via a Children-scope
        // cache request; the number of cross-process round-trips is bounded by the max_nodes
        // budget. Previously one Subtree fetch grabbed the whole tree — the fetch scale was
        // unbounded by the budget (a desktop-level fallback can be tens of thousands of
        // nodes) and MAX_TREE_NODES only governed serialization. The serialization-layer
        // MAX_TREE_NODES/MAX_TREE_DEPTH semantics stay unchanged.
        let cache = Self::property_cache(&uia, CacheScope::ElementAndChildren)?;
        let mut out = String::new();
        let mut writer = TreeWriter {
            next_index: 0,
            remaining: max_nodes,
            truncated: false,
            truncated_by_depth: false,
        };
        // The cancel flag flows the same way as into type/drag/hold: checked adjacent to
        // each node fetch, so a request the caller already abandoned stops at the next
        // cross-process fetch instead of after the whole node budget.
        write_tree_node(
            &root,
            &cache,
            0,
            max_depth,
            &mut writer,
            &mut out,
            self.cancel.as_deref(),
        )?;
        // The shared footer builder (r5): the physical stack previously
        // inlined the same literals the virtual walk and the UIA helper
        // emit through `append_tree_truncation_footers` — byte-identical
        // today, but a one-stack edit could desync the model-visible
        // format with no test catching it. `cap_bounded` is false: this
        // walk's root is the focused window's subtree and has no
        // top-level cap.
        append_tree_truncation_footers(
            writer.truncated,
            writer.truncated_by_depth,
            false,
            writer.next_index,
            max_depth,
            &mut out,
        );
        Ok(out)
    }

    fn focused_element(&mut self) -> Result<Option<ElementInfo>, ComputerUseError> {
        let uia = self.uia_client()?;
        let cache = Self::property_cache(&uia, CacheScope::Element)?;
        let element = uia
            .get_focused_element_build_cache(&cache)
            .map_err(|e| map_uia_err("focused_element", e))?;
        Ok(Some(element_info_from_cache("focused_element", &element)?))
    }

    fn element_at_point(
        &mut self,
        x: i32,
        y: i32,
    ) -> Result<Option<ElementInfo>, ComputerUseError> {
        let uia = self.uia_client()?;
        let cache = Self::property_cache(&uia, CacheScope::Element)?;
        let element = uia
            .element_from_point_build_cache(Point::new(x, y), &cache)
            .map_err(|e| map_uia_err("element_at_point", e))?;
        Ok(Some(element_info_from_cache("element_at_point", &element)?))
    }
}

pub(super) fn create_backend() -> Result<Box<dyn ComputerUseBackend>, ComputerUseError> {
    Ok(Box::new(WindowsComputerUseBackend::new()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    use xcap::Monitor;

    /// Unwrap [`MappedKey::Key`] (test helper).
    fn unwrap_mapped(plan: Result<MappedKey, ComputerUseError>) -> Option<enigo::Key> {
        match plan {
            Ok(MappedKey::Key(key)) => Some(key),
            Ok(MappedKey::UnicodeOnly(c)) => panic!("unexpected UnicodeOnly({c})"),
            Err(_) => None,
        }
    }

    /// A move-failure sample for [`combine_drag_errors`] (test helper).
    fn failed_move() -> ComputerUseError {
        ComputerUseError::failed("move aborted")
    }

    /// A release-failure sample for [`combine_drag_errors`] (with map_input_err-style context).
    fn failed_release() -> ComputerUseError {
        ComputerUseError::failed("drag release: injected 0/1 events")
    }

    #[test]
    fn normalize_typed_newlines_maps_cr_and_crlf() {
        // Borrowed when there is no CR.
        let plain = "abc";
        let borrowed = normalize_typed_newlines(plain);
        assert!(matches!(borrowed, std::borrow::Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ref(), "abc");
        // CRLF collapses to one '\n' (not two).
        assert_eq!(normalize_typed_newlines("a\r\nb").as_ref(), "a\nb");
        // Lone CR maps too.
        assert_eq!(normalize_typed_newlines("a\rb").as_ref(), "a\nb");
        // Mixed forms all normalize.
        assert_eq!(
            normalize_typed_newlines("a\r\nb\rc\nd").as_ref(),
            "a\nb\nc\nd"
        );
    }

    #[test]
    fn key_mapping_covers_named_keys_and_functions() {
        use enigo::Key as EK;
        let cases: &[(Key, EK)] = &[
            (Key::Control, EK::Control),
            (Key::Alt, EK::Alt),
            (Key::Shift, EK::Shift),
            (Key::Meta, EK::Meta),
            (Key::Enter, EK::Return),
            (Key::Escape, EK::Escape),
            (Key::Tab, EK::Tab),
            (Key::Space, EK::Space),
            (Key::Backspace, EK::Backspace),
            (Key::Delete, EK::Delete),
            (Key::Insert, EK::Insert),
            (Key::Up, EK::UpArrow),
            (Key::Down, EK::DownArrow),
            (Key::Left, EK::LeftArrow),
            (Key::Right, EK::RightArrow),
            (Key::Home, EK::Home),
            (Key::End, EK::End),
            (Key::PageUp, EK::PageUp),
            (Key::PageDown, EK::PageDown),
            (Key::Function(1), EK::F1),
            (Key::Function(6), EK::F6),
            (Key::Function(12), EK::F12),
        ];
        for (input, expected) in cases {
            assert_eq!(
                unwrap_mapped(map_key(*input, 1)),
                Some(*expected),
                "mapping {input:?}"
            );
        }
        // Character keys: regardless of whether the layout can map them (Direct or
        // NotInLayout → enigo falls back to Unicode), they take enigo's virtual-key path;
        // only characters needing a modifier return UnicodeOnly.
        assert_eq!(
            unwrap_mapped(map_key(Key::Char('s'), 1)),
            Some(EK::Unicode('s'))
        );
        assert_eq!(
            unwrap_mapped(map_key(Key::Char('中'), 1)),
            Some(EK::Unicode('中'))
        );
        assert!(map_key(Key::Function(0), 1).is_err());
        assert!(map_key(Key::Function(13), 1).is_err());
    }

    #[test]
    fn char_injection_plan_follows_vkkeyscan_shift_bits() {
        // Layout mapping failure (returns -1): e.g. CJK on an English layout → enigo
        // automatically falls back to Unicode.
        assert_eq!(char_injection_from_scan(-1), CharInjection::NotInLayout);
        assert_eq!(
            char_injection_from_scan(i16::MIN),
            CharInjection::NotInLayout
        );
        // No modifiers: 'a' (VK 0x41, high byte 0).
        assert_eq!(char_injection_from_scan(0x0041), CharInjection::Direct);
        // VK only, OEM key with a zero high byte.
        assert_eq!(char_injection_from_scan(0x001B), CharInjection::Direct);
        // Shift bit (bit0): the US keyboard's '+' = Shift + VK_OEM_PLUS(0xBB) → 0x01BB.
        // This is the defect scenario where enigo treats the high byte as a VK; must reroute.
        assert_eq!(
            char_injection_from_scan(0x01BB),
            CharInjection::NeedsModifier
        );
        // Ctrl bit (bit1) and Alt bit (bit2, AltGr): also need rerouting.
        assert_eq!(
            char_injection_from_scan(0x0241),
            CharInjection::NeedsModifier
        );
        assert_eq!(
            char_injection_from_scan(0x0451),
            CharInjection::NeedsModifier
        );
        // Shift+Ctrl+Alt combined bits.
        assert_eq!(
            char_injection_from_scan(0x0741),
            CharInjection::NeedsModifier
        );
        // Unknown other high-bit combinations are also treated as needing a modifier
        // (fail-closed).
        assert_eq!(
            char_injection_from_scan(0x0841),
            CharInjection::NeedsModifier
        );
    }

    #[test]
    fn shift_char_maps_to_unicode_only_alone_and_errors_in_chords() {
        use enigo::Key as EK;
        // A modifier-needing character (like the US keyboard's '+' = Shift+VK_OEM_PLUS) as a
        // whole chord on its own: reroute to direct Unicode injection, bypassing enigo's
        // defective VK conversion.
        assert_eq!(
            map_char_with_plan('+', CharInjection::NeedsModifier, 1).ok(),
            Some(MappedKey::UnicodeOnly('+'))
        );
        // Combined with modifier keys: error explicitly (enigo would treat the shift-state
        // high byte as a VK and the target would not receive it).
        let err = map_char_with_plan('+', CharInjection::NeedsModifier, 2).unwrap_err();
        assert!(err.to_string().contains("modifier chord"));
        assert!(err.to_string().contains("use the type action"));
        // The model-provided character itself must never be echoed into the audit log's
        // error field.
        assert!(!err.to_string().contains('+'), "{}", err);
        // Direct / NotInLayout keep the enigo path, regardless of chord length.
        assert_eq!(
            map_char_with_plan('s', CharInjection::Direct, 2).ok(),
            Some(MappedKey::Key(EK::Unicode('s')))
        );
        assert_eq!(
            map_char_with_plan('中', CharInjection::NotInLayout, 1).ok(),
            Some(MappedKey::Key(EK::Unicode('中')))
        );
    }

    #[test]
    fn thread_pmv2_requires_both_awareness_and_context() {
        // Per-Monitor v1: awareness == 2 but the context is not the PMv2 pseudo-handle.
        assert!(!thread_is_pmv2(2, false));
        // Non-PM awareness: unaware(0) / system(1) / invalid(-1) / gdiscaled(3).
        assert!(!thread_is_pmv2(0, false));
        assert!(!thread_is_pmv2(1, false));
        assert!(!thread_is_pmv2(-1, false));
        assert!(!thread_is_pmv2(3, false));
        // Only awareness == 2 with a context that really is PMv2 passes.
        assert!(thread_is_pmv2(2, true));
        assert!(!thread_is_pmv2(1, true));
    }

    #[test]
    fn drag_error_merging_surfaces_stranded_button() {
        // Both succeed: nothing to merge.
        assert!(combine_drag_errors(Ok(()), Ok(())).is_ok());
        // Only the move failed: the move error passes through unchanged.
        assert_eq!(
            combine_drag_errors(Err(failed_move()), Ok(()))
                .unwrap_err()
                .to_string(),
            "failed: move aborted"
        );
        // Only the release failed: the stranded-button warning must surface.
        let only_release = combine_drag_errors(Ok(()), Err(failed_release()))
            .unwrap_err()
            .to_string();
        assert!(
            only_release.contains("the mouse button may still be pressed"),
            "{only_release}"
        );
        // Both fail: the move failure AND the stranded-button warning must
        // both be present (`result.and(release)` used to drop the latter).
        let both = combine_drag_errors(Err(failed_move()), Err(failed_release()))
            .unwrap_err()
            .to_string();
        assert!(
            both.contains("drag move failed (failed: move aborted)"),
            "{both}"
        );
        assert!(both.contains("its release also failed"), "{both}");
        assert!(
            both.contains("the mouse button may still be pressed"),
            "{both}"
        );
    }

    #[test]
    fn abs_axis_normalization_maps_full_virtual_desktop() {
        // Primary screen (0,0) 1920x1080: both endpoints and the exact midpoint (round half up).
        assert_eq!(normalize_abs_axis(0, 0, 1920), 0);
        assert_eq!(normalize_abs_axis(1919, 0, 1920), 65535);
        assert_eq!(normalize_abs_axis(960, 0, 1921), 32768); // 32767.5 → 32768
        // Out-of-domain clamping: beyond the right edge / below the left edge both clamp to
        // the boundary.
        assert_eq!(normalize_abs_axis(1920, 0, 1920), 65535);
        assert_eq!(normalize_abs_axis(-1, 0, 1920), 0);
        assert_eq!(normalize_abs_axis(5000, 0, 1920), 65535);
        // Negative origin (left-hand secondary screen -1920..=-1): both ends map correctly.
        assert_eq!(normalize_abs_axis(-1920, -1920, 1920), 0);
        assert_eq!(normalize_abs_axis(-1, -1920, 1920), 65535);
        // Coordinates inside the secondary screen are not folded onto the primary screen
        // (the 0..65535 domain covers only that secondary screen).
        let mid = normalize_abs_axis(-960, -1920, 1920);
        assert!((1..65534).contains(&mid), "midpoint {mid} out of range");
        assert_eq!(normalize_abs_axis(0, -1920, 1920), 65535); // a point past the right edge clamps
        // Top negative origin (secondary screen above the primary).
        assert_eq!(normalize_abs_axis(-1080, -1080, 1080), 0);
        assert_eq!(normalize_abs_axis(-1, -1080, 1080), 65535);
        // Degenerate size (single-pixel/invalid).
        assert_eq!(normalize_abs_axis(100, 0, 1), 0);
        assert_eq!(normalize_abs_axis(100, 0, 0), 0);
        assert_eq!(normalize_abs_axis(100, 0, -5), 0);
    }

    /// Round-17 pin for the in-repo GDI grab (`capture_monitor_physical`,
    /// the xcap bitmap-leak replacement): a real capture must return exactly
    /// monitor-sized RGBA with opaque alpha. Environment-lenient by
    /// design — service sessions without a desktop DC report an explicit
    /// skip instead of failing the suite.
    #[test]
    fn monitor_capture_returns_monitor_sized_opaque_rgba() {
        let Ok(monitors) = Monitor::all() else {
            eprintln!("skip: monitor enumeration unavailable on this session");
            return;
        };
        let Some(monitor) = monitors.first() else {
            eprintln!("skip: no monitors on this session");
            return;
        };
        let (Ok(x), Ok(y), Ok(width), Ok(height)) =
            (monitor.x(), monitor.y(), monitor.width(), monitor.height())
        else {
            eprintln!("skip: monitor geometry unavailable on this session");
            return;
        };
        assert!(
            width > 0 && height > 0,
            "degenerate monitor {width}x{height}"
        );
        let Ok(rgba) = capture_monitor_physical(x, y, width, height) else {
            eprintln!("skip: desktop DC capture unavailable on this session");
            return;
        };
        assert_eq!(
            rgba.len(),
            (width as usize) * (height as usize) * 4,
            "capture must be monitor-sized RGBA"
        );
        for (i, pixel) in rgba.chunks_exact(4).enumerate() {
            assert_eq!(pixel[3], 255, "alpha must be opaque at pixel {i}");
            if i > 4096 {
                break;
            }
        }
    }

    /// The physical stack's truncation footers route through the shared
    /// builder (r6 pin): the r5 consolidation moved the byte-literals into
    /// helpers.rs (golden-pinned there byte-exactly), but nothing pinned
    /// the PHYSICAL stack's routing — a one-stack revert to inline
    /// literals would fork the payload format across stacks while every
    /// gate stayed green (the exact r5 drift class; windows_virtual.rs's
    /// routing and uia_helper.rs's routing carry their own pins).
    #[test]
    fn physical_tree_footers_route_through_the_shared_builder() {
        let src = include_str!("windows.rs");
        let production = src.split("mod tests {").next().unwrap_or("");
        assert_eq!(
            production
                .matches("append_tree_truncation_footers(")
                .count(),
            1,
            "the physical ui_tree must emit its truncation footers through \
             the shared builder (cap_bounded=false) — an inline-literal \
             revert forks the payload format across stacks"
        );
    }

    /// The UIA rect extremes are hostiles-controlled (a provider answers
    /// left = i32::MIN, right = i32::MAX): the width/height subtraction in
    /// both serializers must saturate — a plain difference overflows
    /// (debug panic; release wraps negative and clamps to a bogus 0-size
    /// row/geometry). No runtime seam (Windows-only file), so the two
    /// serializer sites are source-counted (r7).
    #[test]
    fn uia_rect_width_subtraction_stays_saturated() {
        let src = include_str!("windows.rs");
        let production = src.split("mod tests {").next().unwrap_or("");
        assert_eq!(
            production
                .matches("rect.get_right().saturating_sub(rect.get_left())")
                .count(),
            2,
            "both UIA rect consumers (the tree row writer and \
             element_info_from_cache) must saturate the width subtraction — \
             reverting either to plain `-` reopens the hostile-provider \
             overflow"
        );
        assert_eq!(
            production.matches("saturating_sub").count(),
            4,
            "the height subtractions (get_bottom/get_top) saturate too — \
             four saturating sites total across the two consumers"
        );
    }
}
