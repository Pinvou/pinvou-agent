//! The hidden-desktop UIA helper's wire protocol — the platform-independent
//! half of [`super::uia_helper`].
//!
//! The helper is this same executable re-spawned with [`HELPER_ARG`] on the
//! hidden desktop (inside the session's kill-on-close job), talking NDJSON
//! over inherited stdin/stdout. Parent and child share these types so the
//! framing cannot drift: requests are [`Request`] lines, responses are
//! [`Response`] lines, and the helper signals readiness with [`READY_LINE`]
//! (or a structured `{"ready":false,...}` line when COM initialization
//! fails, which the parent's ready wait treats as a spawn failure).
//!
//! The `ElementInfo`-shaped payload ([`WireElement`]) deliberately carries
//! the two fields the real `ElementInfo` serializes with `#[serde(skip)]`
//! (`name_screening_hit` / raw binding): the T3 forced-confirmation chain on
//! the parent side reads them, and they are computed in the helper where the
//! raw (attacker-controlled) name still exists — exactly the same boundary
//! the physical backend draws. The raw name itself never crosses the pipe;
//! the wire carries the same display-truncated `name` the in-process path
//! would produce.

use serde::{Deserialize, Serialize};

/// The argv marker that turns this executable into a UIA helper for one
/// hidden-desktop session (see `run_helper_loop`). Deliberately long and
/// namespaced: an accidental collision with any other argv contract would
/// silently turn an app launch into a pipe server.
pub const HELPER_ARG: &str = "--pinvou-computer-use-uia-helper";

/// The first line the helper writes after COM init. The parent waits for it
/// (bounded) instead of racing the first request against UIA initialization.
pub const READY_LINE: &str = "{\"ready\":true}";

/// Decode one NDJSON line the way std's `BufRead::read_line` delivered it:
/// the buffer INCLUDES the delimiter, so a well-framed line ends with `\n`
/// and a chunk without one is mid-line framing corruption (a per-line cap
/// hit or a helper dying mid-line). The delimiter and a preceding `\r` are
/// stripped exactly once, so callers compare against bare constants
/// ([`READY_LINE`]) and parse JSON without trailing-whitespace caveats —
/// the r6 ready-handshake failure was exactly this: the reader forwarded
/// the newline and an exact `==` against the bare constant failed forever.
/// Returns `None` for anything not ending in `\n`. Pure; pinned.
pub fn decode_line(raw: &str) -> Option<String> {
    raw.strip_suffix('\n')
        .map(|stripped| stripped.strip_suffix('\r').unwrap_or(stripped).to_string())
}

/// Framing containment on the NDJSON pipe, BOTH directions: one line is
/// bounded by this many bytes. Lives here (the platform-independent half)
/// so the worst-case-vs-cap arithmetic is pinned by a Linux-runnable test
/// (`the_worst_case_honest_tree_fits_one_framing_line`) instead of prose:
/// the honest full-budget tree sits at ~0.9–0.96 MiB under this 1 MiB cap
/// (single-digit-percent headroom — see that test for the re-derivation),
/// so raising `MAX_NAME_CHARS`, the depth cap, or the node cap REQUIRES
/// re-deriving the bound (a silent bump starts classifying healthy
/// helpers as framing corruption — kill + cooldown + degrade).
pub(crate) const MAX_LINE_BYTES: u64 = 1 << 20;

/// One query from the backend. `id` is echoed verbatim; the protocol is
/// strictly serial (one outstanding request), so the id is a sanity check,
/// not a demux key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub op: Op,
}

/// The query kinds. Field names are short (`d`/`n`/`x`/`y`) — these cross the
/// pipe on every keyboard action (`focus` rides the confirm preview path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Serialize the hidden desktop's UIA tree with the physical stack's
    /// exact line format and budgets.
    Tree {
        #[serde(rename = "d")]
        max_depth: u32,
        #[serde(rename = "n")]
        max_nodes: u32,
    },
    /// The element at a virtual-screen-global screen point.
    AtPoint { x: i32, y: i32 },
    /// The focused control of the hidden desktop's foreground window.
    Focus,
}

/// One response line. `ok: false` is a SOFT verdict (the helper ran, and
/// `error` answers why — e.g. "nothing holds focus", the default state of a
/// fresh hidden desktop): the parent surfaces it as that query's honest
/// error and KEEPS the helper, because the helper is answering normally.
/// Only TRANSPORT failures (timeout, broken pipe, bad framing) mean the
/// helper is presumed dead — those drop the client, arm the respawn
/// cooldown, and degrade to the window-class walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<WireElement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn tree(id: u64, tree: String) -> Self {
        Response {
            id,
            ok: true,
            tree: Some(tree),
            element: None,
            error: None,
        }
    }

    pub fn element(id: u64, element: Option<WireElement>) -> Self {
        Response {
            id,
            ok: true,
            tree: None,
            element,
            error: None,
        }
    }

    pub fn error(id: u64, error: String) -> Self {
        Response {
            id,
            ok: false,
            tree: None,
            element: None,
            error: Some(error),
        }
    }
}

/// The `ElementInfo` wire shape — see the module doc for why the skipped
/// fields travel explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireElement {
    pub role: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub secure: bool,
    /// The T3 screening verdict on the RAW name (computed in the helper).
    pub screening_hit: bool,
    /// The keyed (name, role) binding hash (computed in the helper).
    pub binding: u64,
}

/// Whether this process was started AS a helper (checked before any app
/// initialization in `run`).
pub fn is_helper_invocation() -> bool {
    // `args_os`: invalid-Unicode argv must not panic the pre-init check —
    // this runs as the very first action of every app start on every
    // platform (r4).
    invocation_contains_helper_arg(std::env::args_os())
}

/// The pure half of [`is_helper_invocation`]: the marker may sit at ANY
/// argv position (the spawner sends exactly two arguments, but the
/// detection must not depend on the position — anchoring on the first
/// argument only would silently dead the helper dispatch). Separated
/// from the env read so the detection itself is unit-testable on every
/// platform (r5).
pub(crate) fn invocation_contains_helper_arg<I>(args: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<std::ffi::OsStr>,
{
    args.into_iter()
        .any(|arg| arg.as_ref() == std::ffi::OsStr::new(HELPER_ARG))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The framing contract the ready handshake rides on (r6): std's
    /// `read_line` delivers the line WITH its delimiter, so a comparison
    /// against the bare [`READY_LINE`] constant fails forever unless the
    /// decode strips it. This test IS the handshake regression's pin —
    /// uia_helper.rs is Windows-cfg'd (its only gate is source counting),
    /// so without this Linux-runnable test nothing executed the framing
    /// the first structured query depends on.
    #[test]
    fn line_decoding_strips_the_delimiter_and_rejects_unframed_chunks() {
        // The exact r6 BLOCKER shape: helper writes READY_LINE + "\n",
        // `read_line` hands us the same bytes, the decoded line must equal
        // the bare constant the wait compares against.
        assert_eq!(
            decode_line(&(READY_LINE.to_owned() + "\n")).as_deref(),
            Some(READY_LINE),
            "a well-framed ready line must decode to the bare constant the \
             parent's wait compares against (the delimiter std delivers is \
             stripped)"
        );
        // CRLF framing (a future writer change) decodes clean too.
        assert_eq!(
            decode_line(&(READY_LINE.to_owned() + "\r\n")).as_deref(),
            Some(READY_LINE)
        );
        // A chunk without its newline is mid-line corruption (cap hit or a
        // helper dying mid-line): never handed to a caller as a "line".
        assert_eq!(decode_line(READY_LINE), None, "no delimiter = corrupt");
        assert_eq!(decode_line(""), None);
        // The bare constant is NOT itself well-framed input — only the
        // wire shape (+ "\n") decodes to it, so a caller comparing a
        // decoded line against the constant can never be fooled by an
        // unframed chunk that happens to equal the constant.
        assert_eq!(decode_line("{\"ready\":true}"), None);
    }

    /// The r7 framing bound, mechanically re-derived (r10 — it was guarded
    /// by prose only, so a silent bump of the name/depth/node caps would
    /// have surfaced only as healthy helpers being classified as framing
    /// corruption on full-budget trees). Conservative component bound for
    /// one worst-case tree row, mirroring the physical stack's
    /// `[i] role "name" (x,y,w,h) flags` line: depth indent, bracketed
    /// index, Debug control type, a quoted name at `sanitize_name`'s
    /// 4-byte-per-char worst (the all-astral name — backslashes, the other
    /// escape-inflating survivor of `sanitize_name`, cost 1 byte each and
    /// only double, never reaching 4×/char), an i32-extreme rect, and the
    /// flag run — plus JSON escape of the row's own template quotes and
    /// the inter-row newline. Over-estimates on purpose; the row cap and
    /// the line cap below are the two asserts a cap bump must re-derive.
    #[test]
    fn the_worst_case_honest_tree_fits_one_framing_line() {
        use super::super::helpers::{MAX_NAME_CHARS, MAX_TREE_DEPTH, MAX_TREE_NODES};
        let indent = MAX_TREE_DEPTH as usize * 2;
        let index = 8; // "[1999] "
        let role = 20; // longest Debug control type, with margin
        let separators = 4;
        let quoted_name = 2 + MAX_NAME_CHARS * 4;
        let rect = 52; // four i32 extremes with signs and separators
        let flags = 44; // disabled focused hidden …, with margin
        let worst_row = indent + index + role + separators + quoted_name + rect + flags;
        assert!(
            worst_row <= 500,
            "the worst-case row grew past its documented ~480-byte bound \
             ({worst_row}): a cap was raised — re-derive the framing bound \
             in MAX_LINE_BYTES' doc before trusting this test's silence"
        );
        // Escaping: the row template's own quotes double (+2) and the
        // inter-row newline doubles (+1); the astral-worst name does not
        // escape (serde_json passes non-control non-ASCII through).
        let worst_row_escaped = worst_row + 3;
        let total = worst_row_escaped * MAX_TREE_NODES as usize;
        assert!(
            (total as u64) < MAX_LINE_BYTES,
            "a full-budget honest tree ({total} bytes) no longer fits one \
             {MAX_LINE_BYTES}-byte framing line: raising a budget without \
             re-deriving this bound kills healthy helpers as framing \
             corruption"
        );
    }

    #[test]
    fn tree_request_round_trips_with_short_field_names() {
        let req = Request {
            id: 7,
            op: Op::Tree {
                max_depth: 8,
                max_nodes: 400,
            },
        };
        let line = serde_json::to_string(&req).expect("serialize");
        assert!(line.contains("\"op\":\"tree\""), "{line}");
        assert!(
            line.contains("\"d\":8") && line.contains("\"n\":400"),
            "{line}"
        );
        let back: Request = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, req);
    }

    #[test]
    fn at_point_and_focus_ops_round_trip() {
        let at = Request {
            id: 1,
            op: Op::AtPoint { x: -1920, y: 1079 },
        };
        let line = serde_json::to_string(&at).expect("serialize");
        let back: Request = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, at);
        assert!(line.contains("\"x\":-1920"), "{line}");

        let focus = Request {
            id: 2,
            op: Op::Focus,
        };
        let line = serde_json::to_string(&focus).expect("serialize");
        let back: Request = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, focus);
    }

    #[test]
    fn response_variants_round_trip_and_skip_empty_fields() {
        let tree = Response::tree(3, "[0] Window \"x\" (0,0,1,1)".to_string());
        let line = serde_json::to_string(&tree).expect("serialize");
        assert!(line.contains("\"tree\":\""), "{line}");
        assert!(!line.contains("element"), "{line}");
        let back: Response = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, tree);

        let err = Response::error(4, "no focus".to_string());
        let line = serde_json::to_string(&err).expect("serialize");
        assert!(
            line.contains("\"ok\":false") && line.contains("no focus"),
            "{line}"
        );
        let back: Response = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, err);

        let el = Response::element(
            5,
            Some(WireElement {
                role: "Edit".to_string(),
                name: "Password".to_string(),
                x: 0,
                y: 0,
                width: 80,
                height: 20,
                secure: true,
                screening_hit: false,
                binding: 42,
            }),
        );
        let line = serde_json::to_string(&el).expect("serialize");
        // The screening fields MUST travel (serde(skip) in ElementInfo must
        // not silently drop them on this wire).
        assert!(line.contains("\"screening_hit\":false"), "{line}");
        assert!(line.contains("\"binding\":42"), "{line}");
        assert!(line.contains("\"secure\":true"), "{line}");
        let back: Response = serde_json::from_str(&line).expect("deserialize");
        assert_eq!(back, el);
    }

    #[test]
    fn ready_line_is_exact_json_true() {
        let parsed: serde_json::Value =
            serde_json::from_str(READY_LINE).expect("ready line must be valid JSON");
        assert_eq!(parsed, serde_json::json!({"ready": true}));
    }

    #[test]
    fn helper_arg_marker_shape_is_namespaced_and_not_an_executable_path() {
        // The positional scanning itself is the next test's subject; this
        // pins the constant's shape the detection and the spawner must
        // agree on: a namespaced flag-like marker, never confusable with
        // an argv[0] executable path.
        assert!(HELPER_ARG.starts_with("--pinvou-"));
        assert!(HELPER_ARG.len() > 24, "long namespaced marker");
        assert_ne!(HELPER_ARG, std::env::args().next().unwrap_or_default());
    }

    /// The marker may sit at ANY argv position (r5: first-only detection is
    /// the silent-dispatch-death mutant). Pure; Linux-runnable.
    #[test]
    fn invocation_detection_finds_the_marker_at_any_position() {
        let marker = std::ffi::OsString::from(HELPER_ARG);
        let plain = std::ffi::OsString::from("C:\\app\\pinvou3.exe");
        let arg = |s: &std::ffi::OsStr| s.to_os_string();
        assert!(invocation_contains_helper_arg(
            [plain.clone(), marker.clone(), plain.clone()].map(|s| arg(&s))
        ));
        assert!(invocation_contains_helper_arg(
            [marker.clone()].map(|s| arg(&s))
        ));
        assert!(invocation_contains_helper_arg(
            [plain.clone(), plain.clone(), marker].map(|s| arg(&s))
        ));
        assert!(
            !invocation_contains_helper_arg([plain.clone()].map(|s| arg(&s))),
            "an ordinary app launch is not a helper"
        );
        // A similarly-prefixed but different flag must not trip it.
        let lookalike = std::ffi::OsString::from("--pinvou-computer-use-uia-helperx");
        assert!(!invocation_contains_helper_arg(
            [plain, lookalike].map(|s| arg(&s))
        ));
    }

    /// Golden full-line wire pins (r5): a coordinated parent+helper field
    /// rename round-trips green but silently changes the wire — the exact
    /// serialized forms are pinned here instead. Pure; Linux-runnable.
    #[test]
    fn wire_lines_have_golden_forms() {
        let tree = serde_json::to_string(&Request {
            id: 7,
            op: Op::Tree {
                max_depth: 8,
                max_nodes: 400,
            },
        })
        .expect("serialize");
        assert_eq!(tree, r#"{"id":7,"op":"tree","d":8,"n":400}"#);

        let at = serde_json::to_string(&Request {
            id: 1,
            op: Op::AtPoint { x: -1920, y: 5 },
        })
        .expect("serialize");
        assert_eq!(at, r#"{"id":1,"op":"at_point","x":-1920,"y":5}"#);

        let focus = serde_json::to_string(&Request {
            id: 2,
            op: Op::Focus,
        })
        .expect("serialize");
        assert_eq!(focus, r#"{"id":2,"op":"focus"}"#);

        let tree_ok =
            serde_json::to_string(&Response::tree(3, "rows".to_string())).expect("serialize");
        assert_eq!(tree_ok, r#"{"id":3,"ok":true,"tree":"rows"}"#);

        let soft =
            serde_json::to_string(&Response::error(4, "no focus".to_string())).expect("serialize");
        assert_eq!(soft, r#"{"id":4,"ok":false,"error":"no focus"}"#);

        let element = serde_json::to_string(
            &Response::element(
                5,
                Some(WireElement {
                    role: "Edit".to_string(),
                    name: "pw".to_string(),
                    x: 1,
                    y: 2,
                    width: 80,
                    height: 20,
                    secure: true,
                    screening_hit: false,
                    binding: 42,
                }),
            )
            .element
            .expect("wire element"),
        )
        .expect("serialize");
        assert_eq!(
            element,
            r#"{"role":"Edit","name":"pw","x":1,"y":2,"width":80,"height":20,"secure":true,"screening_hit":false,"binding":42}"#
        );
    }

    /// (P2, review) The helper launch must restrict handle inheritance to
    /// its OWN std handles: both Windows files are Windows-cfg'd, so this
    /// cross-target source count is the only gate a non-Windows host (and
    /// the unconditional CI legs) can execute. Without the handle list,
    /// `bInheritHandles = TRUE` duplicates EVERY inheritable handle in the
    /// parent's table — two overlapping per-session startups copy each
    /// other's in-flight pipe child ends, and closing one session leaves
    /// its reader thread waiting on an EOF the unrelated helper keeps
    /// deferred until it exits.
    #[test]
    fn helper_launch_inherits_only_its_own_std_handles() {
        let src = include_str!("virtual_display/windows_virtual.rs");
        let production = src.split("mod tests {").next().unwrap_or("");
        // Exactly one attribute list: the size probe plus the real
        // initialization (a wider attribute set would re-open
        // cross-launch inheritance).
        assert_eq!(
            production
                .matches("InitializeProcThreadAttributeList(")
                .count(),
            2,
            "the std-handle launch must build exactly one attribute list"
        );
        assert_eq!(
            production.matches("UpdateProcThreadAttribute(").count(),
            1,
            "exactly ONE attribute update: the handle list itself"
        );
        assert_eq!(
            production
                .matches("PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize")
                .count(),
            1,
            "the flag must be passed to exactly one attribute update (RED \
             against a revert to the plain STARTUPINFOW shape; the import \
             and the comment carry the bare identifier, the OS call alone \
             carries the cast)"
        );
        assert!(
            production
                .matches("PROC_THREAD_ATTRIBUTE_HANDLE_LIST")
                .count()
                >= 2,
            "the restriction must stay named in the launcher at least in \
             its import and its comment"
        );
        assert_eq!(
            production.matches("DeleteProcThreadAttributeList(").count(),
            1,
            "the guard drop must delete the list on EVERY launch path"
        );
        assert!(
            production.contains("EXTENDED_STARTUPINFO_PRESENT"),
            "the EXW layout declaration is what makes the list reach the OS"
        );
        assert_eq!(
            production
                .matches("startup_ex.lpAttributeList = list;")
                .count(),
            1,
            "the populated list must be BOUND into the STARTUPINFOEXW the OS \
             reads — adopt alone only parks it in the RAII guard, and an EXW \
             launch with a null lpAttributeList restricts nothing (RED \
             against the unbound shape)"
        );
        assert!(
            production.contains("attributes.handle_values = [stdin_read, stdout_write];"),
            "the list must carry exactly THIS launch's two child ends — a \
             wider list (or omitting an end) re-opens the P2 leak or breaks \
             the helper's std wiring"
        );
        assert!(
            production.contains("handle_values: [HANDLE; 2],"),
            "the attribute VALUE must live in the guard that owns the list: \
             Win32 reads it until DeleteProcThreadAttributeList, and a \
             setup-block local is dropped before CreateProcessW runs"
        );
        let adopt_at = production
            .find("attributes.adopt(list, storage);")
            .expect("the guard must adopt the initialized list");
        let update_at = production
            .find("UpdateProcThreadAttribute(")
            .expect("the handle-list update must be present");
        assert!(
            adopt_at < update_at,
            "ownership must be taken BEFORE the fallible update so a failed \
             UpdateProcThreadAttribute still runs DeleteProcThreadAttributeList \
             in the guard's Drop (no initialized-list leak)"
        );
        assert_eq!(
            production
                .matches("let inherit_handles = std_handles.is_some();")
                .count(),
            1,
            "bInheritHandles stays TRUE exactly when the std triple is              present (a handle list only bites when inheritance itself is on)"
        );
        // uia 侧接线不变：spawn 的 std 三元组（null stderr）原样传入。
        let helper = include_str!("uia_helper.rs");
        let helper_production = helper.split("mod tests {").next().unwrap_or("");
        assert!(
            helper_production
                .contains("Some([child_stdin_read, child_stdout_write, HANDLE::default()])"),
            "the spawn's std-handle triple (null stderr) is unchanged by the fix"
        );
    }
}
