//! Dispatch URLs and filesystem targets through their Windows associations.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

#[cfg(not(test))]
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[cfg(test)]
use tests::shell_execute as ShellExecuteW;
#[cfg(test)]
use windows_sys::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD;

/// `CoInitializeEx` success codes. Both mean *this* call joined the apartment
/// (S_FALSE = it was already joined and the ref-count went up), so both must be
/// paired with a `CoUninitialize` on the same thread.
const COM_S_OK: i32 = 0;
const COM_S_FALSE: i32 = 1;
/// COM is already up on this thread under a *different* apartment model. The
/// dispatch may continue, but this call owns no reference and must not release.
const COM_RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

/// What a `CoInitializeEx` result means for the `ShellExecuteW` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComApartment {
    /// S_OK / S_FALSE: this call joined the apartment; pair a release.
    Joined,
    /// RPC_E_CHANGED_MODE: another apartment owns COM here; continue, and
    /// leave the teardown to that apartment's owner.
    Foreign,
    /// A real failure (E_OUTOFMEMORY, CO_E_CLASSSTRING, E_INVALIDARG, …):
    /// never dispatch.
    Unavailable,
}

/// Classify a `CoInitializeEx` HRESULT.
///
/// Pure and platform-independent on purpose: the round-5 COM decision is the
/// part that must stay correct, so it is unit-testable without touching the
/// Win32 boundary. Anything that is neither S_OK/S_FALSE nor
/// RPC_E_CHANGED_MODE is treated as a hard failure — `CoInitializeEx` has no
/// other documented success code, and guessing would dispatch into a thread
/// whose COM state is unknown.
fn classify_com_init(hr: i32) -> ComApartment {
    match hr {
        COM_S_OK | COM_S_FALSE => ComApartment::Joined,
        COM_RPC_E_CHANGED_MODE => ComApartment::Foreign,
        _ => ComApartment::Unavailable,
    }
}

/// Open `target` through its registered Windows association.
///
/// Threading model (round-5 review):
/// * `ShellExecuteW` is a synchronous Win32 round trip that can block for as
///   long as the shell handler takes, so this function must never run on a
///   tokio worker. Every async caller wraps it in `spawn_blocking`
///   (`app/commands/{artifacts,codex,files}.rs`); the sync Tauri commands
///   that call it run on the main thread, which owns a message pump.
/// * `CoInitializeEx` and the paired `CoUninitialize` both run inside this
///   function, on the very thread that performs the dispatch, so the pair can
///   never be split across threads — including when the caller moved the whole
///   call onto a blocking-pool thread.
pub fn open_target(target: impl AsRef<OsStr>, label: &str) -> Result<(), String> {
    let mut target: Vec<u16> = target.as_ref().encode_wide().collect();
    // Do not let a NUL truncate the destination, or an empty target open an
    // unrelated location. Errors must not include credential-bearing URLs.
    if target.is_empty() || target.contains(&0) {
        return Err(format!("系统打开失败({label}): invalid target"));
    }
    target.push(0);
    // ShellExecuteW can delegate to COM-activated shell extensions, and the
    // Win32 contract requires COM initialized on the calling thread first
    // (round-5 review M-B). A real COM failure must abort before the dispatch
    // instead of silently calling ShellExecuteW on an uninitialized thread.
    let apartment = ensure_shell_com_initialized()
        .map_err(|reason| format!("系统打开失败({label}): {reason}"))?;
    // A null operation preserves the registered default verb (which need not
    // be "open"). Parameters stay null: the entire URL/path is one target,
    // never a command line interpreted by a shell.
    // SAFETY: The owned NUL-terminated string lives through the call. The
    // other pointer arguments are null. The return value is an opaque
    // success/error code, not an owned process handle.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        ) as isize
    };
    if apartment == ComApartment::Joined {
        release_shell_com();
    }
    // INVARIANT (no-panic window): between a successful `ensure_shell_com_
    // initialized` and the `release_shell_com()` above, only the extern
    // "C" ShellExecuteW call, an `as isize` cast and a Copy-enum compare may
    // appear — none can unwind, so the release cannot be skipped. Inserting
    // any fallible/panicking operation here would leak an apartment
    // reference on a reused worker thread (CoUninitialize never runs); add
    // a drop guard instead if that ever becomes necessary.
    if result <= 32 {
        return Err(format!("系统打开失败({label}): ShellExecuteW ({result})"));
    }
    Ok(())
}

/// Initialize COM for the dispatching thread and report what the caller owns.
///
/// `Ok(ComApartment::Joined)` means this call must pair a
/// [`release_shell_com`] on the same thread; `Ok(ComApartment::Foreign)`
/// means COM is up under another apartment and nothing may be released;
/// `Err` is a real failure and the caller must not dispatch.
#[cfg(not(test))]
fn ensure_shell_com_initialized() -> Result<ComApartment, String> {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    };
    // Initialize STA (the documented safe form for ShellExecute) on the
    // thread that performs the dispatch below.
    // SAFETY: pvreserved must be null per the API contract; the flags are the
    // documented COINIT values. The result is an HRESULT, not an owned value.
    let hr = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    match classify_com_init(hr) {
        ComApartment::Unavailable => Err(format!("CoInitializeEx failed ({hr:#010x})")),
        apartment => Ok(apartment),
    }
}

/// Releases the COM apartment joined by an `Ok(ComApartment::Joined)` return
/// of [`ensure_shell_com_initialized`].
#[cfg(not(test))]
fn release_shell_com() {
    use windows_sys::Win32::System::Com::CoUninitialize;
    // SAFETY: pairs the successful CoInitializeEx above on the same thread.
    unsafe { CoUninitialize() };
}

// The test harness state lives at module level (not inside `mod tests`) so
// the cfg(test) COM stubs above can record initialization alongside the
// recorded shell calls.
#[cfg(test)]
#[derive(Debug)]
struct Call {
    owner_is_null: bool,
    operation: Option<Vec<u16>>,
    target: Option<Vec<u16>>,
    parameters: Option<Vec<u16>>,
    directory: Option<Vec<u16>>,
    show: SHOW_WINDOW_CMD,
}

#[cfg(test)]
#[derive(Default)]
struct MockState {
    active: bool,
    result: isize,
    calls: Vec<Call>,
    com_initialized: bool,
    com_hr: i32,
    com_released: usize,
}

#[cfg(test)]
thread_local! {
    static MOCK: RefCell<MockState> = RefCell::new(MockState::default());
}

#[cfg(test)]
use std::cell::RefCell;

/// Test stand-in for the real `CoInitializeEx`.
///
/// It records that the dispatch asked for COM and replays a scripted HRESULT
/// through the **same** [`classify_com_init`] the production path uses, so
/// the S_OK / S_FALSE / RPC_E_CHANGED_MODE / failure decision and the release
/// pairing are genuinely exercised instead of being stubbed away.
#[cfg(test)]
fn ensure_shell_com_initialized() -> Result<ComApartment, String> {
    let hr = MOCK.with(|state| {
        let mut state = state.borrow_mut();
        state.com_initialized = true;
        state.com_hr
    });
    match classify_com_init(hr) {
        ComApartment::Unavailable => Err(format!("CoInitializeEx failed ({hr:#010x})")),
        apartment => Ok(apartment),
    }
}

#[cfg(test)]
fn release_shell_com() {
    MOCK.with(|state| state.borrow_mut().com_released += 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{HINSTANCE, HWND};
    use windows_sys::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD;
    use windows_sys::core::PCWSTR;

    const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;
    const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
    // windows-sys 0.61 Foundation: 0x800401F3 is CO_E_CLASSSTRING
    // ("Invalid class string"); the DLLNOTFOUND constant is 0x800401F8.
    // Only the label was wrong - the classification maps any non-S_OK/
    // S_FALSE/CHANGED_MODE HRESULT to the same failure arm.
    const CO_E_CLASSSTRING: i32 = 0x8004_01F3u32 as i32;

    struct MockGuard(MockState);

    impl MockGuard {
        fn with_com(result: isize, com_hr: i32) -> Self {
            Self(MOCK.with(|state| {
                state.replace(MockState {
                    active: true,
                    result,
                    calls: Vec::new(),
                    com_initialized: false,
                    com_hr,
                    com_released: 0,
                })
            }))
        }
    }

    impl Drop for MockGuard {
        fn drop(&mut self) {
            MOCK.with(|state| state.replace(std::mem::take(&mut self.0)));
        }
    }

    unsafe fn wide_value(value: PCWSTR) -> Option<Vec<u16>> {
        if value.is_null() {
            return None;
        }
        let mut units = Vec::new();
        loop {
            // SAFETY: The boundary receives the live NUL-terminated buffer
            // constructed by open_target (or a static operation literal).
            let unit = unsafe { *value.add(units.len()) };
            if unit == 0 {
                return Some(units);
            }
            units.push(unit);
        }
    }

    pub(super) unsafe fn shell_execute(
        owner: HWND,
        operation: PCWSTR,
        target: PCWSTR,
        parameters: PCWSTR,
        directory: PCWSTR,
        show: SHOW_WINDOW_CMD,
    ) -> HINSTANCE {
        let mocked = MOCK.with(|state| {
            let mut state = state.borrow_mut();
            if !state.active {
                return None;
            }
            // SAFETY: These are exactly the pointer arguments supplied by
            // open_target; their buffers remain live for this invocation.
            let call = unsafe {
                Call {
                    owner_is_null: owner.is_null(),
                    operation: wide_value(operation),
                    target: wide_value(target),
                    parameters: wide_value(parameters),
                    directory: wide_value(directory),
                    show,
                }
            };
            state.calls.push(call);
            Some(state.result as HINSTANCE)
        });
        match mocked {
            Some(result) => result,
            // A test build must never reach the real ShellExecuteW: it would
            // pop a browser/Explorer window during `cargo test`, and the COM
            // pairing the production path relies on is not initialized here.
            None => panic!("open_target must run under a MockGuard in test builds"),
        }
    }

    /// Everything one dispatch attempt did, as recorded by the guard.
    struct Dispatch {
        outcome: Result<(), String>,
        calls: Vec<Call>,
        com_initialized: bool,
        com_released: usize,
    }

    fn invoke(target: &OsStr, result: isize) -> Dispatch {
        invoke_with_com(target, result, COM_S_OK)
    }

    fn invoke_with_com(target: &OsStr, result: isize, com_hr: i32) -> Dispatch {
        let guard = MockGuard::with_com(result, com_hr);
        let outcome = open_target(target, "test-label");
        let (calls, com_initialized, com_released) = MOCK.with(|state| {
            let mut state = state.borrow_mut();
            (
                std::mem::take(&mut state.calls),
                state.com_initialized,
                state.com_released,
            )
        });
        drop(guard);
        Dispatch {
            outcome,
            calls,
            com_initialized,
            com_released,
        }
    }

    #[test]
    fn com_init_classification_covers_success_changed_mode_and_failure() {
        // Success: this call joined the apartment and owns a reference.
        assert_eq!(classify_com_init(COM_S_OK), ComApartment::Joined);
        assert_eq!(classify_com_init(COM_S_FALSE), ComApartment::Joined);
        // Already-up under another apartment: continue, release nothing.
        assert_eq!(
            classify_com_init(COM_RPC_E_CHANGED_MODE),
            ComApartment::Foreign
        );
        // Real failures: never dispatch.
        for hr in [E_OUTOFMEMORY, E_INVALIDARG, CO_E_CLASSSTRING, -1] {
            assert_eq!(
                classify_com_init(hr),
                ComApartment::Unavailable,
                "HRESULT {hr:#010x} must not be treated as COM being up"
            );
        }
        // The documented codes are the exact values the classification pins.
        assert_eq!(COM_RPC_E_CHANGED_MODE, -2147417850);
    }

    #[test]
    fn joined_apartment_pairs_exactly_one_release() {
        for hr in [COM_S_OK, COM_S_FALSE] {
            let dispatch = invoke_with_com(OsStr::new(r"C:\Some Folder\报告.pdf"), 33, hr);
            dispatch.outcome.unwrap();
            assert_eq!(dispatch.calls.len(), 1);
            assert!(dispatch.com_initialized);
            assert_eq!(
                dispatch.com_released, 1,
                "S_OK/S_FALSE must pair exactly one CoUninitialize"
            );
        }
    }

    #[test]
    fn foreign_apartment_dispatches_without_releasing_com() {
        let dispatch = invoke_with_com(
            OsStr::new("https://example.invalid/#ticket=synthetic-only"),
            33,
            COM_RPC_E_CHANGED_MODE,
        );
        dispatch.outcome.unwrap();
        assert_eq!(dispatch.calls.len(), 1);
        assert!(dispatch.com_initialized);
        assert_eq!(
            dispatch.com_released, 0,
            "RPC_E_CHANGED_MODE must not release an apartment this call never joined"
        );
    }

    #[test]
    fn real_com_failure_aborts_before_native_dispatch() {
        for hr in [E_OUTOFMEMORY, E_INVALIDARG, CO_E_CLASSSTRING] {
            let dispatch = invoke_with_com(
                OsStr::new("https://example.invalid/#ticket=synthetic-private-value"),
                33,
                hr,
            );
            let error = dispatch.outcome.unwrap_err();
            assert!(
                dispatch.calls.is_empty(),
                "a failed CoInitializeEx must not reach ShellExecuteW"
            );
            assert!(dispatch.com_initialized);
            assert_eq!(dispatch.com_released, 0);
            assert!(error.contains("test-label"));
            assert!(error.contains("CoInitializeEx"));
            assert!(!error.contains("example.invalid"));
            assert!(!error.contains("synthetic-private-value"));
        }
    }

    #[test]
    #[should_panic(expected = "MockGuard")]
    fn test_builds_never_reach_the_real_shell_api() {
        open_target(OsStr::new("https://example.invalid/"), "test-label").unwrap();
    }

    #[test]
    fn public_opener_preserves_default_association_and_entire_target() {
        for target in [
            "https://example.invalid/portal-session-handoff?locale=zh-Hans&next=a,b#ticket=synthetic-only",
            "https://example.invalid/?value=one&other=two|three^four%20five",
            r"C:\Some Folder\报告, [1].pdf",
            r"C:\Some Folder\资料",
        ] {
            let dispatch = invoke(OsStr::new(target), 33);
            dispatch.outcome.unwrap();
            assert_eq!(
                dispatch.calls.len(),
                1,
                "public entry must dispatch to the native API"
            );
            assert!(
                dispatch.com_initialized,
                "the native dispatch must be preceded by COM initialization"
            );
            let call = &dispatch.calls[0];
            assert!(call.owner_is_null);
            assert!(call.operation.is_none(), "use the system default verb");
            assert_eq!(call.target, Some(target.encode_utf16().collect()));
            assert!(call.parameters.is_none());
            assert!(call.directory.is_none());
            assert_eq!(call.show, SW_SHOWNORMAL);
        }
    }

    #[test]
    fn public_opener_reports_native_errors_without_disclosing_target() {
        let target = OsStr::new("https://example.invalid/#ticket=synthetic-private-value");
        for code in [0, 2, 5, 26, 27, 28, 29, 30, 31, 32] {
            let dispatch = invoke(target, code);
            let error = dispatch.outcome.unwrap_err();
            assert_eq!(dispatch.calls.len(), 1);
            assert!(
                dispatch.com_initialized,
                "a dispatch attempt still initializes COM first"
            );
            assert_eq!(dispatch.com_released, 1);
            assert!(error.contains("test-label"));
            assert!(error.contains(&format!("({code})")));
            assert!(!error.contains("example.invalid"));
            assert!(!error.contains("synthetic-private-value"));
        }
        assert!(invoke(target, 33).outcome.is_ok());
    }

    #[test]
    fn public_opener_rejects_empty_or_nul_targets_without_native_dispatch() {
        for target in ["", "https://example.invalid/\0another-target"] {
            let dispatch = invoke(OsStr::new(target), 33);
            let error = dispatch.outcome.unwrap_err();
            assert!(dispatch.calls.is_empty());
            assert!(
                !dispatch.com_initialized,
                "a rejected target must not touch COM at all"
            );
            assert_eq!(dispatch.com_released, 0);
            assert!(error.contains("invalid target"));
            assert!(!error.contains("example.invalid"));
        }
    }
}
