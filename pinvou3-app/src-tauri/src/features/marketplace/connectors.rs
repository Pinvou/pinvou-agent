//! Connector(连接器)的注册/注销:把工具写进 `mcp.json`(`servers` 表)或从中移除,
//! 以及装 Python 依赖等"让 connector 跑起来"的前置准备。
//!
//! `add_to_mcp_json` writes entries through two inline branches depending on whether the manifest has a remote server:
//! remote (url/headers/oauth) goes through `build_remote_server_entry`, local
//! (command/args/env) through `build_local_server_entry` — both serializations are reused by the
//! startup reconciliation, so installs and self-healing write entries of the same shape.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::platform::filesystem::read_private_data_file;
use crate::platform::paths;

use super::MarketplaceManager;
use super::bundle;
use super::file_lock;
use super::python_dependencies;
use super::secrets::{
    SecretResolveError, is_sensitive_key_name, mcp_secret_env_var, mcp_secret_missing_error,
    set_remote_secret_header,
};
use super::types::ToolManifest;

/// Runs `f` holding the mcp.json cross-process file lock (in-process mutex +
/// OS lock on `mcp.lock`, `file_lock.rs`, #521): add/remove are bare
/// read-modify-writes, and concurrent install/uninstall across the GUI and
/// headless hosts (sharing one `~/.pinvou3`) used to interleave and silently
/// drop each other's writes (四轮评审 M-8, cross-process half #515). A write
/// that cannot establish serialization returns `Err` and must be retried by
/// the caller's transaction — never run unsynchronized.
pub(crate) fn with_mcp_json_lock<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce() -> Result<R, String>,
{
    file_lock::with_file_lock(&paths::mcp_config_path(), f)
}

#[cfg(test)]
static NEXT_PIP_INSTALL_RESULT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
pub(super) fn set_next_pip_install_result_for_test(result: u8) {
    NEXT_PIP_INSTALL_RESULT.store(result, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
pub(super) fn take_pending_pip_install_result_for_test() -> u8 {
    NEXT_PIP_INSTALL_RESULT.swap(0, std::sync::atomic::Ordering::SeqCst)
}

/// Tsinghua TUNA pip mirror: used only in the fallback round after the default
/// index round has fully failed, via a per-invocation `-i` flag; never touches
/// the user's pip config.
const PIP_CN_MIRROR_INDEX: &str = "https://pypi.tuna.tsinghua.edu.cn/simple";

/// Index rounds for a pip install: the default-index round runs first
/// (respecting the user's own pip.conf/corporate index), then the Tsinghua
/// TUNA fallback round — the order is deliberate, see
/// `pip_mirror_round_runs_after_default_round`.
fn pip_index_rounds() -> [(&'static str, &'static [&'static str]); 2] {
    [
        ("default index", &[]),
        ("Tsinghua TUNA mirror", &["-i", PIP_CN_MIRROR_INDEX]),
    ]
}

/// Wall-clock budget for ONE `python3 -m pip install` invocation. pip's
/// internal socket timeouts do not cover a wedged TCP connection or a hung
/// resolver; without this bound a single wedged attempt blocked the
/// install/repair lane indefinitely. Generous enough for large wheel chains
/// on slow links. Timeout and capture-overflow kills are terminal (retrying
/// another flag or mirror cannot fix a wedged download), and each attempt is
/// clamped to the remaining whole-lane budget, so the retry ladder can no
/// longer multiply this budget across flag attempts and mirrors.
const PIP_INSTALL_ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1800);

/// Total wall-clock budget for the whole pip dependency lane: the satisfied
/// probe's elapsed time and the install ladder share the same deadline (the
/// probe's own runner timeout is the fixed [`PIP_SATISFIED_PROBE_TIMEOUT`], not
/// this deadline). Single 1800 s value: the per-attempt cap and the whole-lane
/// cap deliberately match, and both derive from
/// [`PIP_INSTALL_ATTEMPT_TIMEOUT`] so the shipped 30-minute bound cannot drift
/// between the two constants. The lane runs BEFORE `MarketplaceWriteTxn` is
/// acquired (see `install_inner` / `repair_installed_python_tools_inner`), so
/// even a wedged download never holds the global marketplace write lock.
const PIP_INSTALL_TOTAL_BUDGET: std::time::Duration = PIP_INSTALL_ATTEMPT_TIMEOUT;

/// Smallest useful attempt budget: a sub-second remainder would spawn a doomed
/// attempt that the runner kills on the sub-second clock while rounding the
/// reported timeout up to `1s`; treat it as lane-budget exhaustion instead.
const PIP_ATTEMPT_MIN_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

/// Wall-clock budget for the importlib satisfied-probe that runs before the
/// install ladder. The probe executes on every install/repair whose
/// dependencies are not pre-satisfied, so an unbounded probe would hang the
/// lane exactly like the bounded install attempts above exist to prevent —
/// a wedged python3 startup (hung home mount, planted startup hook) never
/// reaches pip at all. Same value class as the Python runtime probe
/// (`python_dependencies::PYTHON_PROBE_TIMEOUT`); an expired or failed probe
/// reads as "not satisfied" and falls through to the bounded ladder.
const PIP_SATISFIED_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Failure diagnostics keep the last ~20 lines of the stream: the root cause
/// often lives above the final line (resolver conflict tables print their
/// header long before the summary line), and keeping only the last line used
/// to lose it entirely. Omission of earlier lines is marked, never silent.
const PIP_FAILURE_TAIL_LINES: usize = 20;

const PIP_REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// Per-line cap for the retained tail: one pathological 4 MiB line must not
/// become the whole diagnostic (or memory churn) after redaction.
const PIP_FAILURE_TAIL_LINE_CHARS: usize = 4000;
const PIP_FAILURE_TAIL_LINE_MARKER: &str = "…(line truncated)";

/// Scrub `http(s)://` URL userinfo and sensitive query/fragment values with the
/// shared platform span scanner: authority passwords may contain `, ; ) '`,
/// embedded/nested schemes (acceleration prefixes, `?next=https://...`) are
/// re-scanned as their own spans, and query/fragment pairs are split on `&` and
/// on `;` only when the next segment starts a new `key=value` pair. Non-secret
/// URLs pass through unchanged.
fn redact_pip_url_secrets(text: &str) -> String {
    use crate::platform::download::{next_url_span, redact_url_query_fragment};
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(span) = next_url_span(&lower, text, cursor) {
        out.push_str(&text[cursor..span.scheme_end]);
        let after_scheme = &text[span.scheme_end..];
        let authority = &after_scheme[..span.authority_len];
        match authority.rfind('@') {
            Some(at) if at > 0 => {
                out.push_str(PIP_REDACTED_PLACEHOLDER);
                out.push('@');
                out.push_str(&authority[at + 1..]);
            }
            _ => out.push_str(authority),
        }
        let rest_start = span.authority_len;
        let rest_end = rest_start + span.rest_len;
        out.push_str(&redact_url_query_fragment(
            &after_scheme[rest_start..rest_end],
        ));
        cursor = span.scheme_end + rest_end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Scrub non-URL pip diagnostics: sensitive `key=value` pairs anywhere in a
/// token (`path;token=secret`, `api-key=...`) plus fixed-prefix/shape/Bearer
/// tokens. Deliberately does NOT apply the generic `redact_secret`
/// length+digit heuristic, which would replace ordinary package specs
/// (`opencv-python-headless==4.10.0.84`), wheel filenames, and traceback paths
/// and destroy the root cause this diagnostic exists to expose.
fn scrub_pip_free_text_secrets(text: &str) -> String {
    let mut paired = String::with_capacity(text.len());
    let mut offset = 0;
    while offset < text.len() {
        let whitespace = text[offset..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        let end = text[offset..]
            .char_indices()
            .find_map(|(index, ch)| {
                (index > 0 && ch.is_whitespace() != whitespace).then_some(offset + index)
            })
            .unwrap_or(text.len());
        let part = &text[offset..end];
        if whitespace {
            paired.push_str(part);
        } else {
            paired.push_str(&crate::platform::download::redact_query_pairs(part));
        }
        offset = end;
    }
    crate::platform::credential_store::redact_secret_known_shapes(&paired)
}

/// Redact URL userinfo, sensitive URL query/fragment values, sensitive
/// `key=value` pairs in free text, and known secret token shapes.
fn redact_pip_failure_secrets(text: &str) -> String {
    scrub_pip_free_text_secrets(&redact_pip_url_secrets(text))
}

fn cap_failure_line(line: &str) -> String {
    if line.chars().count() <= PIP_FAILURE_TAIL_LINE_CHARS {
        return line.to_string();
    }
    let prefix: String = line.chars().take(PIP_FAILURE_TAIL_LINE_CHARS).collect();
    format!("{prefix}{PIP_FAILURE_TAIL_LINE_MARKER}")
}

/// Applies [`cap_failure_line`] to every line while preserving the original
/// line endings (LF or CRLF) and trailing-newline shape. Used by the short
/// branch so a single 4 MiB line is capped just like a line inside the tail
/// window.
fn cap_failure_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(PIP_FAILURE_TAIL_LINE_CHARS * 4));
    for line in text.split_inclusive('\n') {
        let (content, ending) = match line.strip_suffix('\n') {
            Some(rest) => (
                rest.strip_suffix('\r').unwrap_or(rest),
                if rest.ends_with('\r') { "\r\n" } else { "\n" },
            ),
            None => (line, ""),
        };
        out.push_str(&cap_failure_line(content));
        out.push_str(ending);
    }
    out
}

/// Keep the last [`PIP_FAILURE_TAIL_LINES`] lines of a pip failure text,
/// prefixing an omission marker when earlier lines were dropped. Scans lines
/// from the end instead of collecting every line of the (up to 4 MiB) capture
/// and caps each retained line (including the short ≤20-line branch).
fn pip_failure_tail(text: &str) -> String {
    let redacted = redact_pip_failure_secrets(text);
    let trimmed = redacted.trim();
    let total_lines = trimmed.lines().count();
    if total_lines <= PIP_FAILURE_TAIL_LINES {
        return cap_failure_lines(trimmed);
    }
    let mut kept: Vec<&str> = trimmed.lines().rev().take(PIP_FAILURE_TAIL_LINES).collect();
    kept.reverse();
    let kept: Vec<String> = kept.into_iter().map(cap_failure_line).collect();
    format!(
        "…(earlier {} lines omitted)\n{}",
        total_lines - PIP_FAILURE_TAIL_LINES,
        kept.join("\n")
    )
}

/// Whether a bounded-runner error means the attempt was killed by its own
/// wall-clock/capture bound. Timeout and overflow are terminal for the pip
/// ladder: retrying the same command with another install flag or mirror
/// cannot fix a wedged download and only multiplies the wait. Anchors are
/// matched only against the head before the first `": "`, never against
/// captured child output in the detail.
fn pip_attempt_failure_is_terminal(error: &str) -> bool {
    let head = pip_terminal_error_head(error);
    head.contains(crate::platform::process::CAPTURE_TIMEOUT_ANCHOR)
        || head.contains(crate::platform::process::CAPTURE_OVERFLOW_ANCHOR)
}

/// The terminal decision fact at the start of a bounded-runner error
/// (`"python3 timed out after Ns"` or `"python3 output exceeded N bytes..."`):
/// bounded runner errors have the shape `"{fact}: {captured detail}"`, and this
/// helper returns the slice before the first `": "` trimmed. Hoisting that head
/// outside [`pip_failure_tail`] keeps `"timed out after Ns"` from being pushed
/// off by the `…(earlier N lines omitted)` marker when the capture is noisy.
/// The head (program + anchor + kill annotation) contains no `": "`, so the
/// first `": "` is the head/detail boundary.
fn pip_terminal_error_head(error: &str) -> String {
    let head_end = error.find(": ").unwrap_or(error.len());
    error[..head_end].trim().to_string()
}

/// Assemble the terminal-arm diagnostic with the timeout/overflow head stated
/// once: strip the `"{head}: "` prefix from `error` before computing
/// [`pip_failure_tail`] so a short capture does not repeat the head verbatim,
/// while a >20-line capture still omits and marks its earlier detail lines.
fn pip_terminal_diagnostic(
    round_label: &str,
    extra_flags: &[&str],
    lane_budget: std::time::Duration,
    context: &str,
    error: &str,
) -> String {
    let head = pip_terminal_error_head(error);
    let detail_body = error
        .strip_prefix(&format!("{head}: "))
        .unwrap_or("")
        .trim();
    let tail = if detail_body.is_empty() {
        String::new()
    } else {
        pip_failure_tail(detail_body)
    };
    let detail_part = if tail.is_empty() {
        String::new()
    } else {
        format!(": {tail}")
    };
    let context_part = if context.is_empty() {
        String::new()
    } else {
        format!("; {context}")
    };
    format!(
        "pip dependency install failed on {round_label} ({}): {head}{detail_part}; lane budget {}s{context_part}",
        extra_flags.join(" "),
        lane_budget.as_secs()
    )
}

/// Remaining budget for the next pip attempt, or `None` once the whole-lane
/// deadline has expired or only a sub-second sliver remains (skip the doomed
/// `timed out after 0s` attempt). The EXACT remaining duration is returned:
/// it feeds the runner's kill timer, so an attempt is torn down at the lane
/// deadline and can never outlive the announced budget (rounding the timer up
/// would let a sub-second overshoot past the deadline still report success).
/// The whole-second display bound needs no round-up here — the runner rounds
/// the *reported* timeout up itself (`timeout_display_secs`), so a kill at the
/// deadline still reads `timed out after 1800s`, not `1799s`. Each attempt is
/// clamped to the per-attempt cap.
fn pip_attempt_budget(
    deadline: std::time::Instant,
    now: std::time::Instant,
) -> Option<std::time::Duration> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining < PIP_ATTEMPT_MIN_BUDGET {
        return None;
    }
    Some(remaining.min(PIP_INSTALL_ATTEMPT_TIMEOUT))
}

/// Lock file for the legacy pip lane, outside `python-envs/` and unrelated to
/// the `mcp.json`/`bundles.json` lock domain (`file_lock`'s `with_file_lock`).
fn pip_install_lock_path() -> PathBuf {
    paths::pinvou3_home()
        .join("marketplace")
        .join("pip-install.lock")
}

/// Serialize legacy pip installs across threads of this process AND peer
/// processes sharing `PINVOU3_HOME`, fail-closed. Inside each acquisition the
/// order is in-process per-path mutex -> OS write lock (with the shared
/// transient retry discipline from `file_lock`). The pip lock is a LEAF: its
/// critical section spawns only `python3` and never acquires `MarketplaceWriteTxn`,
/// `INSTALL_LOCK`, `PENDING_ENVIRONMENTS`, or `mcp.lock`. Do not call this
/// helper recursively or from inside another marketplace lock's critical
/// section.
fn with_pip_install_lock<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce() -> Result<R, String>,
{
    with_pip_install_lock_at(&pip_install_lock_path(), f)
}

fn with_pip_install_lock_at<F, R>(lock_path: &Path, f: F) -> Result<R, String>
where
    F: FnOnce() -> Result<R, String>,
{
    let process_mutex = file_lock::process_mutex_for(lock_path);
    let _process_guard = process_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = file_lock::open_lock_file(lock_path)
        .map_err(|error| format!("pip install serialization lock open failed: {error}"))?;
    let mut lock = fd_lock::RwLock::new(file);
    let _os_guard = file_lock::lock_write_with_transient_retry!(&mut lock).map_err(|error| {
        format!(
            "pip install serialization lock acquire failed on {}: {error}",
            lock_path.display()
        )
    })?;
    f()
}

/// 把 JSON 值以 pretty 形式写盘(迁移与 connector 注册共用)。
/// 写前创建父目录：全新 PINVOU3_HOME 下 `bundle/` 尚不存在，直接写会 ENOENT。
/// tmp + rename 原子落盘（经 `super::write_atomic_file` →
/// `platform::filesystem::atomic_write_private`，与 store.rs 同一做法）——
/// 安装中途崩溃不得留下半写的 mcp.json（幽灵 server，四轮评审 M-8）。
pub(crate) fn write_json_pretty(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    super::write_atomic_file(path, json.as_bytes())
}

fn default_mcp_json() -> serde_json::Value {
    serde_json::json!({"servers": {}})
}

/// Load mcp.json for any read-modify-write that must never reset a file it
/// cannot read (reconcile restores, rebuilt entries, and the UI install /
/// uninstall writers all go through here). A file that exists but cannot be
/// parsed is backed up (`mcp.json.corrupt.<ts>`, mirroring the corrupt
/// `installed.json` handling) and reported as an error. Resetting would
/// destroy custom entries and preserved user fields, re-creating the exact
/// parse-failure drift the startup reconcile exists to heal. The same
/// guarantee holds across the whole boot: `run_mcp_startup_maintenance` keeps
/// every later writer (the builtin upsert included) off a file reported by
/// [`mcp_json_unparseable`], so the live file stays byte-identical until the
/// user fixes or removes it.
pub(super) fn load_mcp_json_for_reconcile() -> Result<(PathBuf, serde_json::Value), String> {
    let mcp_path = paths::mcp_config_path();
    if !mcp_path.is_file() {
        return Ok((mcp_path, default_mcp_json()));
    }
    let content = read_private_data_file(&mcp_path).map_err(|e| format!("读取 mcp.json: {e}"))?;
    match serde_json::from_str::<serde_json::Value>(&content) {
        Ok(mut mcp) => {
            // A parseable file that merely LACKS the servers map (a hand
            // trim, a partial external write) is healed in memory instead of
            // failing every tool's reconcile with "mcp.json 格式错误" on
            // every boot: inserting the empty map destroys nothing, and the
            // healed shape persists with the pass's first real write. A
            // `servers` key PRESENT but not an object keeps the refusal —
            // that shape may hold data no writer here can interpret.
            if mcp
                .get("servers")
                .is_some_and(|servers| !servers.is_object())
            {
                return Err("mcp.json format error: servers must be an object".to_string());
            }
            if mcp.get("servers").is_none() {
                let object = mcp
                    .as_object_mut()
                    .ok_or("mcp.json 格式错误：root is not a JSON object")?;
                object.insert(
                    "servers".to_string(),
                    serde_json::Value::Object(serde_json::Map::new()),
                );
            }
            Ok((mcp_path, mcp))
        }
        Err(error) => {
            super::backup_corrupt_json_file(&mcp_path, "mcp.json.corrupt", &content);
            Err(format!(
                "mcp.json is unparseable; the original file was backed up next to it \
                 (mcp.json.corrupt.<unix-time>) and left untouched — fix or remove it and \
                 retry: {error}"
            ))
        }
    }
}

/// Side-effect-free preflight twin of [`load_mcp_json_for_reconcile`]: checks
/// that the reconcile loader will succeed (JSON parse, object root, object
/// `servers`) WITHOUT writing a corrupt-file backup. Dependency preparation
/// runs outside the marketplace write transaction, and a preflight must not
/// mutate the home directory or race a peer preflight's backup write; the
/// authoritative loader still backs up under the transaction / mcp.lock.
pub(super) fn preflight_mcp_json_for_reconcile() -> Result<(), String> {
    let mcp_path = paths::mcp_config_path();
    if !mcp_path.is_file() {
        return Ok(());
    }
    let content = read_private_data_file(&mcp_path).map_err(|e| format!("读取 mcp.json: {e}"))?;
    let mcp: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| format!("mcp.json is unparseable; fix or remove it and retry: {error}"))?;
    if mcp
        .get("servers")
        .is_some_and(|servers| !servers.is_object())
    {
        return Err("mcp.json format error: servers must be an object".to_string());
    }
    if mcp.get("servers").is_none() && !mcp.is_object() {
        return Err("mcp.json 格式错误：root is not a JSON object".to_string());
    }
    Ok(())
}

/// Whether mcp.json exists on disk but cannot currently be parsed (or read).
/// The startup maintenance keeps every writer off such a file — in
/// particular the builtin repair loader reads through `unwrap_or_default`, so a
/// permission failure would reset the file to an empty skeleton. Sessions
/// degrade to an empty MCP pool instead (engine `load_config` failure → empty
/// pool), so preserving the file never blocks a session; the recovery path is
/// the backup plus the timeline note.
/// try 锁读取（#521）：锁被占用/不可用时退化为不落盘的解锁快照——探测本身
/// 永远只读，竞态下与既有解锁读同口径，bounded，绝不阻塞在 peer 临界区上。
pub(crate) fn mcp_json_unparseable() -> bool {
    let mcp_path = paths::mcp_config_path();
    file_lock::try_file_lock_for_read(&mcp_path, || {
        if !mcp_path.is_file() {
            return Ok(false);
        }
        // An unreadable file is treated like an unparseable one: the builtin
        // repair loader reads through `unwrap_or_default`, so a permission
        // failure would reset the file to an empty skeleton.
        // Hardened read — family rationale on `open_private_data_file_within`.
        Ok(read_private_data_file(&mcp_path)
            .ok()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
            .is_none())
    })
    .unwrap_or(false)
}

impl<S: crate::platform::credential_store::CredentialStore> MarketplaceManager<S> {
    /// 装 `manifest.pip_dependencies` 里的 Python 依赖（跨平台）。
    /// 用 `python -m pip install`（保证装进跑 MCP server 的同一个 python，不裸 `pip`）。
    /// ① 先预检依赖是否已可用（系统已装/此前装过）→ 命中即跳过，不跑 pip；
    /// ② 否则按序兜底：`--user` → `--user --break-system-packages`（PEP 668）→ `--break-system-packages`，任一成功即 Ok。
    /// 零依赖工具（pip_dependencies 为空）直接返回 Ok，不影响 weather/obsidian 等。
    ///
    /// Legacy pip serialization: once past the empty/Windows pre-checks the
    /// lane holds `pip-install.lock` (in-process mutex -> OS write lock) across
    /// BOTH the satisfied probe and the whole install ladder, so concurrent
    /// threads/processes cannot race `pip install --user` into shared
    /// `site-packages` or race timeout kill-trees. Lock order: this leaf lock is
    /// only acquired outside `MarketplaceWriteTxn`, `INSTALL_LOCK`,
    /// `PENDING_ENVIRONMENTS`, and `mcp.lock` (all callers enter from
    /// `install_python_deps` before `MarketplaceWriteTxn` and after
    /// `ensure_installed` returns); inside the critical section only `python3`
    /// and pure redaction helpers run, never another marketplace lock.
    ///
    /// `PIP_INSTALL_TOTAL_BUDGET` bounds the post-lock lane critical section
    /// (satisfied probe plus install ladder); waiting to acquire
    /// `pip-install.lock` itself is unbounded cross-process flock serialization.
    pub(super) fn pip_install_deps(&self, manifest: &ToolManifest) -> Result<(), String> {
        self.pip_install_deps_with_budgets(
            manifest,
            PIP_INSTALL_TOTAL_BUDGET,
            PIP_INSTALL_ATTEMPT_TIMEOUT,
            PIP_SATISFIED_PROBE_TIMEOUT,
        )
    }

    /// Acquires `pip-install.lock`, then runs the lane inside it; `lane_budget`
    /// starts after lock acquisition, so lock-queue wait is not part of the budget.
    fn pip_install_deps_with_budgets(
        &self,
        manifest: &ToolManifest,
        lane_budget: std::time::Duration,
        attempt_cap: std::time::Duration,
        probe_timeout: std::time::Duration,
    ) -> Result<(), String> {
        if manifest.pip_dependencies.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        match NEXT_PIP_INSTALL_RESULT.swap(0, std::sync::atomic::Ordering::SeqCst) {
            1 => return Err("test-injected pip dependency failure".to_string()),
            2 => return Ok(()),
            _ => {}
        }
        // The bundled Windows interpreter is not an implicit dependency source. Every non-empty
        // dependency set must have a verified platform wheel lock; silently accepting ambient or
        // preinstalled packages would make the manifest incomplete and non-reproducible.
        if crate::platform::capabilities::is_windows() {
            return Err(format!(
                "tool '{}' is missing the Windows Python dependency lock required for a safe install",
                manifest.id
            ));
        }
        with_pip_install_lock(|| {
            self.pip_install_deps_lane(manifest, lane_budget, attempt_cap, probe_timeout)
        })
    }

    /// Runs inside `with_pip_install_lock`. `lane_deadline` starts after lock
    /// acquisition so time queued behind a peer's pip does not eat this lane's
    /// budget; the probe runs under `probe_timeout` (`PIP_SATISFIED_PROBE_TIMEOUT`
    /// in production) and its elapsed time reduces the ladder's remaining budget
    /// through `lane_deadline`.
    fn pip_install_deps_lane(
        &self,
        manifest: &ToolManifest,
        lane_budget: std::time::Duration,
        attempt_cap: std::time::Duration,
        probe_timeout: std::time::Duration,
    ) -> Result<(), String> {
        let python_cmd = "python3";
        let deps = &manifest.pip_dependencies;
        let lane_deadline = std::time::Instant::now() + lane_budget;

        // ① 预检:依赖已可用就直接 Ok,不跑 pip。用 importlib.metadata 按 PyPI 包名查
        //    (python-pptx 等),全部命中即满足。修「明明已装(系统包/此前装过)却仍判失败」。
        //    预检与下面的安装尝试同受墙钟约束:它在每条未满足依赖的
        //    install/repair 路径上先于安装梯子执行,卡死的 python3 启动若
        //    不设界,挂起方式与安装梯子要防的一模一样。超时/失败按「未满足」
        //    处理,落入有界安装梯子。
        let mut probe = std::process::Command::new(python_cmd);
        // Env isolation (same doctrine as GIT_OVERRIDE_KEYS for git children):
        // strip the ambient PYTHON*/PIP_* redirection variables so a GUI
        // launched from a development shell cannot false-satisfy the probe
        // from a redirected PYTHONPATH/PYTHONUSERBASE import path. No
        // `--isolated`/`-I` flag — the probe only reads importlib.metadata
        // for the ambient interpreter, but the isolation stays env-stripping
        // only for symmetry with the install ladder below (see the wheel
        // lane's stronger `-I -S -B` children in python_dependencies).
        crate::platform::process::strip_python_override_env(&mut probe);
        probe
            .arg("-c")
            .arg("import importlib.metadata as m, sys; [m.version(p) for p in sys.argv[1:]]")
            .args(deps);
        let satisfied = crate::platform::process::output_with_timeout_and_kill_tree_sanitized(
            probe,
            probe_timeout,
            &redact_pip_failure_secrets,
        )
        .map(|o| o.status.success())
        .unwrap_or(false);
        if satisfied {
            return Ok(());
        }

        // ② pip 安装,按序兜底,任一成功即 Ok:
        //    --user(常规)→ --user --break-system-packages(PEP 668:现代 Debian/Ubuntu 拦 --user,
        //    装进 ~/.local 用户目录、不动系统/发行版包)→ --break-system-packages(某些环境 --user 不可用)。
        //    After the whole default-index round fails, rerun the same ladder
        //    via the Tsinghua TUNA mirror (only appending the -i flag, never
        //    touching the user's pip config): CN networks often cannot reach
        //    the official source at pypi.org. The default index going first is
        //    deliberate — it respects the user's own pip.conf/corporate index;
        //    the mirror is only the last fallback.
        let run = |extra: &[&str],
                   index_args: &[&str],
                   attempt_timeout: std::time::Duration|
         -> Result<std::process::Output, String> {
            let mut cmd = std::process::Command::new(python_cmd);
            // Same env isolation as the satisfied probe above: the install
            // children must not inherit PYTHONPATH/PYTHONUSERBASE/
            // PIP_INDEX_URL/PIP_CONFIG_FILE/PIP_TARGET redirection exported
            // by the host shell, or installs could be redirected to another
            // index/target. Deliberately no `--isolated`/`-I` flag: the
            // `--user` ladder legitimately needs the user's site-packages,
            // so the isolation is env-stripping only (the wheel lane's
            // interpreter children in python_dependencies go further with
            // `-I -S -B` plus a pinned site-packages path; this lane at
            // least strips the redirect env).
            crate::platform::process::strip_python_override_env(&mut cmd);
            cmd.args([
                "-m",
                "pip",
                "install",
                "--disable-pip-version-check",
                "--no-input",
            ]);
            cmd.args(extra);
            cmd.args(index_args);
            cmd.args(deps);
            // Bounded attempt: capture spills to temp files (stdin nulled, no
            // pipe deadlock) and a wedged pip — stalled TCP, hung resolver —
            // is kill-tree'd at the wall clock instead of blocking the
            // install/repair lane forever.
            crate::platform::process::output_with_timeout_and_kill_tree_sanitized(
                cmd,
                attempt_timeout,
                &redact_pip_failure_secrets,
            )
        };
        let attempts: [&[&str]; 3] = [
            &["--user"],
            &["--user", "--break-system-packages"],
            &["--break-system-packages"],
        ];
        // The default-index round runs first (no -i, so the user's pip.conf /
        // corporate index keeps priority); only after the whole round fails do
        // we rerun once via Tsinghua TUNA (rounds defined in pip_index_rounds).
        // Each attempt is clamped to the remaining whole-lane budget
        // (`lane_budget` deadline) and to `attempt_cap` (the bounded kill/reap
        // grace of a timed-out child is the only overshoot); the satisfied
        // probe ahead of the ladder shares that deadline via its elapsed time. Timeout/overflow kills are terminal: retrying another
        // flag or mirror cannot fix a wedged download and would only multiply
        // the wait. Each round's own last error goes into the final error:
        // keeping only the last round would hide the default-index root cause
        // that triggered the mirror retry (same convention as the
        // first-error causal chain in tmeet/npm).
        let mut round_errors: Vec<String> = Vec::new();
        for (round_label, index_args) in pip_index_rounds() {
            let mut last_err = String::new();
            for extra in attempts {
                let remaining_budget = pip_attempt_budget(lane_deadline, std::time::Instant::now());
                let Some(attempt_timeout) = remaining_budget.map(|budget| budget.min(attempt_cap))
                else {
                    if !last_err.is_empty() {
                        round_errors.push(format!("{round_label}: {last_err}"));
                    }
                    let detail = if round_errors.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", round_errors.join("; "))
                    };
                    return Err(format!(
                        "pip dependency install failed: total install budget of {}s exhausted{detail}",
                        lane_budget.as_secs()
                    ));
                };
                match run(extra, index_args, attempt_timeout) {
                    Ok(o) if o.status.success() => return Ok(()),
                    Ok(o) => {
                        last_err = pip_failure_tail(&String::from_utf8_lossy(&o.stderr));
                    }
                    // Only a spawn failure means "python3 missing": every
                    // other error shape (timeout/overflow kill, wait or
                    // capture-readback failure) is a failed attempt whose
                    // cause belongs in the error, not a missing PATH.
                    // The prefix is the bounded runner's shared
                    // SPAWN_FAILURE_PREFIX constant — a reworded or
                    // unanchored message format must fail this pin, not
                    // silently reroute timeout kills into this arm.
                    Err(e) if e.starts_with(crate::platform::process::SPAWN_FAILURE_PREFIX) => {
                        return Err(format!(
                            "cannot run {python_cmd} (make sure Python is installed and on PATH): {e}"
                        ));
                    }
                    Err(e) if pip_attempt_failure_is_terminal(&e) => {
                        let mut context = Vec::new();
                        if !last_err.is_empty() {
                            context.push(format!("previous attempt in {round_label}: {last_err}"));
                        }
                        if !round_errors.is_empty() {
                            context.push(format!("earlier failures: {}", round_errors.join("; ")));
                        }
                        return Err(pip_terminal_diagnostic(
                            round_label,
                            extra,
                            lane_budget,
                            &context.join("; "),
                            &e,
                        ));
                    }
                    Err(e) => {
                        last_err = pip_failure_tail(&e);
                    }
                }
            }
            round_errors.push(format!("{round_label}: {last_err}"));
        }
        Err(format!(
            "pip dependency install failed: {} (tried --user and \
             --break-system-packages, then retried via the Tsinghua TUNA mirror; \
             check network reachability and that python3 ships pip)",
            round_errors.join("; ")
        ))
    }

    /// 把 manifest 注册进 `mcp.json`(`servers` 表)。
    ///
    /// Depending on whether the manifest has a remote server, entries go through two inline branches:
    /// - Remote tool path: iterate `manifest.servers[]`, writing url/headers/oauth/
    ///   env_headers/bearer. Secrets are never written in plaintext, only as `${ENV}` placeholders + process env vars
    ///   (the base does not expand header literals), via `build_remote_server_entry`.
    /// - Local tool path: command/args/env. Python tools use the bundled python (Windows) or
    ///   system python3; sensitive fields go through `${ENV}` placeholders, non-sensitive fields are written verbatim, via
    ///   `build_local_server_entry`。
    pub(super) fn add_to_mcp_json(
        &self,
        manifest: &ToolManifest,
        user_config: &HashMap<String, String>,
        server_dir: &std::path::Path,
        python_environment: Option<&python_dependencies::InstalledPythonEnvironment>,
    ) -> Result<(), String> {
        with_mcp_json_lock(|| {
            // An unparseable mcp.json is backed up and refused, never reset: an
            // install that silently reset the file would destroy the custom
            // entries and preserved user fields the startup reconcile exists to
            // heal. The transaction in `install_inner` rolls the install back, so
            // the user fixes or removes the file and retries.
            let (mcp_path, mut mcp) = load_mcp_json_for_reconcile()?;

            let servers = mcp
                .get_mut("servers")
                .and_then(|s| s.as_object_mut())
                .ok_or("mcp.json 格式错误")?;

            if !manifest.servers.is_empty() {
                for server in &manifest.servers {
                    let entry =
                        self.build_remote_server_entry(manifest, server, user_config, false)?;
                    servers.insert(server.name.clone(), entry);
                }
            } else {
                let entry = self.build_local_server_entry(
                    manifest,
                    user_config,
                    server_dir,
                    python_environment,
                    false,
                )?;
                servers.insert(manifest.id.clone(), entry);
            }

            write_json_pretty(&mcp_path, &mcp)
        })
    }

    /// Shared arm of the mcp.json entry builders for one secret placeholder.
    /// `Ok(Some(placeholder))` — wire it; `Ok(None)` — the credential is
    /// absent and `degrade_unresolved_secrets` allows skipping the wiring
    /// (startup reconcile) or the channel is optional (`required == false` —
    /// the same doctrine the config-field arms apply: an optional key's
    /// absence is a legitimate outcome the config dialog explicitly invites);
    /// `Err` — a required secret is missing (install mode) or the credential
    /// store itself failed (both modes) — the caller refuses the build so a
    /// transiently locked keyring is never baked into a permanently unwired
    /// entry. The one tolerated store error is
    /// [`SecretResolveError::UndeterminableMiss`] for an optional channel
    /// (absence cannot be proven on a keyring-less host, so an install must
    /// not block on it). Collapses the per-site 4-arm match over
    /// `try_resolve_secret_placeholder`, which carries the
    /// error-classification doctrine.
    fn resolve_entry_secret(
        &self,
        tool_id: &str,
        target: &str,
        key: &str,
        user_config: &HashMap<String, String>,
        legacy_env: &HashMap<String, String>,
        required: bool,
        degrade_unresolved_secrets: bool,
    ) -> Result<Option<String>, String> {
        match self.try_resolve_secret_placeholder(tool_id, target, key, user_config, legacy_env) {
            Ok(Some(placeholder)) => Ok(Some(placeholder)),
            Ok(None) if degrade_unresolved_secrets || !required => Ok(None),
            Ok(None) => Err(mcp_secret_missing_error(tool_id, key)),
            Err(SecretResolveError::UndeterminableMiss(_)) if !required => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Build the fresh-install mcp.json entry for one remote server (url/headers/oauth).
    /// Shared by the install writer (`add_to_mcp_json` remote branch) and the
    /// startup reconciliation
    /// (`reconcile_remote_mcp_entries`), which reuses the exact same serialization as a UI
    /// install instead of maintaining a second writer. One deliberate addition over
    /// the pre-extraction install writer: the `field.secret` bearer fallback below
    /// also re-derives wiring from the credential store when `user_config` omits
    /// the field — startup restores have no user input at all, and a re-install
    /// over a previously configured tool keeps its credential instead of coming
    /// back unwired (behavior disclosed in the PR description).
    ///
    /// `degrade_unresolved_secrets` marks the startup-reconciliation caller: startup
    /// has no user input this run, so a secret whose credential-store entry no longer
    /// resolves (never entered, or the keyring entry was removed) leaves its wiring
    /// unwritten instead of failing the whole entry — the auth failure then surfaces
    /// through the engine's boot receipt instead of blocking the restore. Installs
    /// keep the fail-loud contract so the user is asked for the key; in both modes
    /// a credential-store read failure propagates instead of degrading, so a
    /// transiently locked keyring never gets baked into a permanently unwired
    /// entry (at install it fails the install; at startup it skips the tool and
    /// the next startup retries).
    fn build_remote_server_entry(
        &self,
        manifest: &ToolManifest,
        server: &super::types::RemoteServer,
        user_config: &HashMap<String, String>,
        degrade_unresolved_secrets: bool,
    ) -> Result<serde_json::Value, String> {
        let mut headers = serde_json::Map::new();
        let mut env_headers = serde_json::Map::new();
        let mut bearer_token_env_var = None;

        // 1. config_fields 中 target="bearer" 的字段（用户填入）。
        //    同一 source_key 已由 secret_headers 声明 Authorization 时跳过:两个通道
        //    都写 Authorization,scheme 分歧时(bearer 前缀 vs 原始值)会同时落
        //    bearer_token_env_var 与 env_headers,产生自相矛盾的条目。secret_headers
        //    是权威声明;此处仍先 resolve_secret_placeholder,保证用户当次输入落库。
        let secret_header_auth_keys: std::collections::HashSet<&str> = manifest
            .secret_headers
            .iter()
            .filter(|s| s.header.eq_ignore_ascii_case("authorization"))
            .map(|s| s.source_key.as_str())
            .collect();
        for field in &manifest.config_fields {
            if field.target == "bearer" {
                // 空串/纯空白输入 = "未提供"，与 try_resolve_secret_placeholder
                // 的过滤同一语义：弹窗里输入后清空的字段必须走下面的 omitted
                // 分支（从 store 重推导 / 容忍缺席），而不是被当成"用户给了一个
                // 凭据"在解析失败时 fail-loud 卡死整个安装。
                if let Some(val) = user_config.get(&field.key).filter(|v| !v.trim().is_empty()) {
                    if field.secret {
                        self.resolve_secret_placeholder(
                            &manifest.id,
                            bundle::keyring_target(bundle::CredentialTarget::Bearer),
                            &field.key,
                            user_config,
                            &manifest.env,
                        )?;
                        if secret_header_auth_keys.contains(field.key.as_str()) {
                            continue;
                        }
                        set_remote_secret_header(
                            &mut env_headers,
                            &mut bearer_token_env_var,
                            "Authorization",
                            "Bearer",
                            &field.key,
                        )?;
                    } else {
                        headers.insert(
                            "Authorization".to_string(),
                            serde_json::Value::String(format!("Bearer {}", val)),
                        );
                    }
                } else if field.secret {
                    // `user_config` omitted this secret bearer field: re-derive the
                    // wiring from the credential store. This serves the startup
                    // restore (which has no user input at all) and also a re-install
                    // over a previously configured tool, whose credential would
                    // otherwise be dropped. A genuinely absent credential leaves the
                    // field unwritten on the startup reconcile, which degrades by
                    // design (the gap scan then disables the entry and the restore
                    // note discloses it) — while a REQUIRED key refuses the install
                    // loud, mirroring `resolve_entry_secret`: the import/upload
                    // path installs with an empty config and no dialog, and silence
                    // here would land the entry enabled-unwired — the state the
                    // credential rule exists to prevent. An OPTIONAL key stays
                    // silent in both modes: its absence is a legitimate outcome the
                    // config dialog explicitly invites. For a REQUIRED field a
                    // credential-store
                    // read failure must not degrade into a permanently unwired entry,
                    // so it fails the build in every mode and the next startup
                    // retries the restore. An OPTIONAL field tolerates exactly one
                    // outcome: [`SecretResolveError::UndeterminableMiss`] — the read
                    // succeeded but returned nothing while the OS keyring is
                    // unreachable, so absence cannot be proven (the credential may
                    // sit in the unreachable keyring) and an install must not block
                    // on a keyring-less host; nothing is baked into the wiring, the
                    // same treatment a genuinely absent credential gets. Every other
                    // error is a real store fault (a failed read or a failed write —
                    // including under the file fallback): like the required arm it
                    // fails the build so the next startup retries, instead of baking
                    // a fault into a permanently unwired entry that later startups
                    // never repair. The classification comes from
                    // `try_resolve_secret_placeholder` itself — matching on
                    // `os_keyring_unreachable` here would tolerate fallback-era
                    // read/write faults too, not just the miss.
                    match self.try_resolve_secret_placeholder(
                        &manifest.id,
                        bundle::keyring_target(bundle::CredentialTarget::Bearer),
                        &field.key,
                        user_config,
                        &manifest.env,
                    ) {
                        Ok(Some(_)) => {
                            if !secret_header_auth_keys.contains(field.key.as_str()) {
                                set_remote_secret_header(
                                    &mut env_headers,
                                    &mut bearer_token_env_var,
                                    "Authorization",
                                    "Bearer",
                                    &field.key,
                                )?;
                            }
                        }
                        Ok(None) => {
                            if !degrade_unresolved_secrets && field.required {
                                return Err(mcp_secret_missing_error(&manifest.id, &field.key));
                            }
                        }
                        Err(error) if field.required => return Err(error.to_string()),
                        Err(SecretResolveError::UndeterminableMiss(_)) => {
                            // Fallback-active miss: the read cannot prove
                            // absence, not a store fault. Leave the field
                            // unwired — the one tolerated outcome.
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                }
            }
        }

        // 2. manifest.secret_headers 声明的敏感 header（不落明文）
        for secret in &manifest.secret_headers {
            match self.resolve_entry_secret(
                &manifest.id,
                bundle::keyring_target(bundle::CredentialTarget::Bearer),
                &secret.source_key,
                user_config,
                &manifest.env,
                secret.required,
                degrade_unresolved_secrets,
            ) {
                // The user's current input must still be persisted to the
                // store; the resolved placeholder value itself is unused here.
                Ok(Some(_)) => {}
                Ok(None) => continue,
                Err(error) => return Err(error),
            }
            set_remote_secret_header(
                &mut env_headers,
                &mut bearer_token_env_var,
                &secret.header,
                &secret.scheme,
                &secret.source_key,
            )?;
        }

        // 3. 兼容旧 manifest.env 中以 _API_KEY 结尾的字段。与明文迁移的落盘同形：
        //    走 `bearer_token_env_var`（env 变量名，请求时经宿主 resolver 解析），
        //    而不是把 `${...}` 占位符写进 `headers` —— 引擎按原样发送 headers 的
        //    字面值、不展开占位符（底座 mcp.rs `headers` 字段文档），字面占位符
        //    是一条永远鉴权失败的接线。
        if headers.is_empty() && env_headers.is_empty() && bearer_token_env_var.is_none() {
            // The legacy channel is EXISTENTIAL, matching the oracle that
            // judges it (entry_secret_keys_without_wiring): the builder wires
            // the first resolving key and the entry authenticates through it
            // — so resolution must not depend on `manifest.env`'s HashMap
            // iteration order. Keys are tried in sorted order; a key that
            // cannot resolve is skipped (both modes — at startup the gap scan
            // handles the none-resolved case), a store FAILURE still fails
            // the build in every mode, and only when NO key resolves does a
            // direct install refuse loud, naming every missing key sorted.
            let mut missing: Vec<String> = Vec::new();
            let mut legacy_keys: Vec<&String> = manifest
                .env
                .keys()
                .filter(|k| is_sensitive_key_name(k))
                .collect();
            legacy_keys.sort();
            for k in legacy_keys {
                match self.try_resolve_secret_placeholder(
                    &manifest.id,
                    bundle::keyring_target(bundle::CredentialTarget::Bearer),
                    k,
                    user_config,
                    &manifest.env,
                ) {
                    // The resolved value is persisted to the store/registry
                    // inside `try_resolve_secret_placeholder`; the entry
                    // only ever carries the env-var NAME.
                    Ok(Some(_)) => {
                        set_remote_secret_header(
                            &mut env_headers,
                            &mut bearer_token_env_var,
                            "Authorization",
                            "Bearer",
                            k,
                        )?;
                        missing.clear();
                        break;
                    }
                    Ok(None) => missing.push(k.clone()),
                    Err(error) => return Err(error.to_string()),
                }
            }
            // The message lists every missing key through the same sentence
            // mcp_secret_missing_error uses for one key. Startup (degrade)
            // falls through instead: the unwired declarative entry is what the
            // restore must land, and the caller's gap scan turns it into the
            // promised disabled entry with the note — refusing here aborted
            // the whole restore before any write, on every startup.
            if !missing.is_empty() && !degrade_unresolved_secrets {
                return Err(mcp_secret_missing_error(&manifest.id, &missing.join(", ")));
            }
        }

        let mut entry = serde_json::json!({ "url": server.url });
        if !server.scopes.is_empty() {
            entry["scopes"] = serde_json::to_value(&server.scopes).unwrap_or_default();
        }
        if let Some(oauth) = &server.oauth {
            entry["oauth"] = serde_json::to_value(oauth).unwrap_or_default();
        }
        if let Some(resource) = &server.oauth_resource {
            if !resource.trim().is_empty() {
                // Same trimmed form `align_remote_entry_fields` writes and
                // `remote_entry_matches_manifest` compares, so a padded manifest
                // converges at install time instead of costing a realign write.
                entry["oauth_resource"] = serde_json::Value::String(resource.trim().to_string());
            }
        }
        if !headers.is_empty() {
            entry["headers"] = serde_json::Value::Object(headers);
        }
        if !env_headers.is_empty() {
            entry["env_headers"] = serde_json::Value::Object(env_headers);
        }
        if let Some(env_var) = bearer_token_env_var {
            entry["bearer_token_env_var"] = serde_json::Value::String(env_var);
        }
        Ok(entry)
    }

    fn managed_python_runtime_fields(
        manifest: &ToolManifest,
        server_dir: &Path,
        environment: &python_dependencies::InstalledPythonEnvironment,
    ) -> Result<(String, Vec<String>), String> {
        if manifest.command != "python" && manifest.command != "python3" {
            return Err(format!(
                "tool '{}' declares Python dependencies but does not use a Python command",
                manifest.id
            ));
        }
        let args = super::mcp_catalog::local_server_args(manifest, server_dir);
        let Some(server_script) = args.first().cloned() else {
            return Err(format!(
                "tool '{}' has no Python server argument",
                manifest.id
            ));
        };
        if !Path::new(&server_script).is_file() {
            return Err(format!(
                "tool '{}' Python server does not exist: {}",
                manifest.id, server_script
            ));
        }
        let runner = paths::bundle_mcp_python_runner();
        if !runner.is_file() {
            return Err("Python MCP dependency runner is missing; restart and retry".to_string());
        }
        let mut wrapped_args = vec![
            "-I".to_string(),
            "-S".to_string(),
            "-B".to_string(),
            runner.to_string_lossy().into_owned(),
            environment.site_packages.to_string_lossy().into_owned(),
            server_script,
        ];
        wrapped_args.extend(args.into_iter().skip(1));
        Ok((environment.python_command.clone(), wrapped_args))
    }

    /// Repair only the managed launcher fields. Existing configuration, secret placeholders,
    /// enabled state, timeouts, and forward-compatible fields retain their JSON values.
    pub(super) fn patch_managed_python_runtime(
        &self,
        manifest: &ToolManifest,
        server_dir: &Path,
        environment: &python_dependencies::InstalledPythonEnvironment,
    ) -> Result<(), String> {
        let (command, args) =
            Self::managed_python_runtime_fields(manifest, server_dir, environment)?;
        with_mcp_json_lock(|| {
            let mcp_path = paths::mcp_config_path();
            // Hardened read — family rationale on `open_private_data_file_within`.
            let content = read_private_data_file(&mcp_path)
                .map_err(|error| format!("read mcp.json: {error}"))?;
            let mut mcp: serde_json::Value = serde_json::from_str(&content)
                .map_err(|error| format!("parse mcp.json: {error}"))?;
            let entry = mcp
                .get_mut("servers")
                .and_then(serde_json::Value::as_object_mut)
                .and_then(|servers| servers.get_mut(&manifest.id))
                .and_then(serde_json::Value::as_object_mut)
                .ok_or_else(|| {
                    format!("mcp.json has no local server entry for '{}'", manifest.id)
                })?;
            let command = serde_json::Value::String(command);
            let args = serde_json::to_value(args).map_err(|error| error.to_string())?;
            if entry.get("command") == Some(&command) && entry.get("args") == Some(&args) {
                return Ok(());
            }
            entry.insert("command".to_string(), command);
            entry.insert("args".to_string(), args);
            write_json_pretty(&mcp_path, &mcp)
        })
    }

    /// Build the fresh-install mcp.json entry for one local tool (command/args/env).
    /// The install writer (`add_to_mcp_json` local branch) and the startup rebuild
    /// (`write_rebuilt_local_entry`) share this serialization. Extracted so the
    /// startup rebuild can merge the
    /// preserved user fields in memory and land them in the same single atomic write
    /// as a fresh install (`write_rebuilt_local_entry`) instead of a
    /// rebuild-then-reapply write pair.
    ///
    /// `degrade_unresolved_secrets` marks the startup-reconciliation caller: startup
    /// has no user input, so a secret whose credential-store entry no longer resolves
    /// is left out of `env` instead of failing the whole entry (the spawn failure
    /// then surfaces through the engine's boot receipt). Installs keep the fail-loud
    /// contract so the user is asked for the key.
    fn build_local_server_entry(
        &self,
        manifest: &ToolManifest,
        user_config: &HashMap<String, String>,
        server_dir: &std::path::Path,
        python_environment: Option<&python_dependencies::InstalledPythonEnvironment>,
        degrade_unresolved_secrets: bool,
    ) -> Result<serde_json::Value, String> {
        let (command, args) = if let Some(environment) = python_environment {
            Self::managed_python_runtime_fields(manifest, server_dir, environment)?
        } else {
            (
                super::mcp_catalog::local_server_command(manifest),
                super::mcp_catalog::local_server_args(manifest, server_dir),
            )
        };

        let mut env = manifest
            .env
            .iter()
            .filter(|(k, _)| !is_sensitive_key_name(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<HashMap<_, _>>();
        for field in &manifest.config_fields {
            if field.target == "env" {
                // 空串/纯空白输入 = "未提供"（弹窗里输入后清空的字段），与
                // try_resolve_secret_placeholder 的过滤同一语义：必须走下面的
                // omitted 分支（从 store 重推导 / 容忍缺席），而不是被当成
                // "用户给了一个凭据"在解析失败时 fail-loud 卡死整个安装——
                // 远端 bearer 臂的同款防护见 build_remote_server_entry。
                if let Some(val) = user_config.get(&field.key).filter(|v| !v.trim().is_empty()) {
                    if field.secret || is_sensitive_key_name(&field.key) {
                        let placeholder = self.resolve_secret_placeholder(
                            &manifest.id,
                            "env",
                            &field.key,
                            user_config,
                            &manifest.env,
                        )?;
                        env.insert(field.key.clone(), placeholder);
                    } else {
                        env.insert(field.key.clone(), val.clone());
                    }
                } else if field.secret || is_sensitive_key_name(&field.key) {
                    // No user input for a secret config field: re-derive the
                    // wiring from the credential store in EVERY mode — the
                    // store fallback also serves a re-install over a
                    // previously configured tool. Same resolution the
                    // secret_env and legacy sensitive channels run, with the
                    // same outcomes: a REQUIRED key absent at install fails
                    // loud (the import/upload path installs with an empty
                    // config, and silence here would land the entry
                    // enabled-unwired — the state the credential rule exists
                    // to prevent), the startup rebuild degrades so the gap
                    // scan can disable, and a store FAILURE fails the build
                    // in every mode so the next startup retries instead of
                    // silently dropping the wiring. An OPTIONAL key's absence
                    // is a legitimate outcome in every mode — the config
                    // dialog explicitly invites leaving it empty — and it
                    // tolerates exactly one store error
                    // ([`SecretResolveError::UndeterminableMiss`], the same
                    // treatment the remote bearer arm gives it); every other
                    // fault fails the build.
                    match self.try_resolve_secret_placeholder(
                        &manifest.id,
                        "env",
                        &field.key,
                        user_config,
                        &manifest.env,
                    ) {
                        Ok(Some(placeholder)) => {
                            env.insert(field.key.clone(), placeholder);
                        }
                        Ok(None) if !field.required => {}
                        Ok(None) if degrade_unresolved_secrets => {}
                        Ok(None) => return Err(mcp_secret_missing_error(&manifest.id, &field.key)),
                        Err(SecretResolveError::UndeterminableMiss(_)) if !field.required => {}
                        Err(error) => return Err(error.to_string()),
                    }
                }
            }
        }
        for secret in &manifest.secret_env {
            match self.resolve_entry_secret(
                &manifest.id,
                "env",
                &secret.key,
                user_config,
                &manifest.env,
                secret.required,
                degrade_unresolved_secrets,
            ) {
                Ok(Some(placeholder)) => {
                    env.insert(secret.key.clone(), placeholder);
                }
                Ok(None) => continue,
                Err(error) => return Err(error),
            }
        }
        for key in manifest.env.keys().filter(|k| is_sensitive_key_name(k)) {
            if !env.contains_key(key) {
                match self.resolve_entry_secret(
                    &manifest.id,
                    "env",
                    key,
                    user_config,
                    &manifest.env,
                    true,
                    degrade_unresolved_secrets,
                ) {
                    Ok(Some(placeholder)) => {
                        env.insert(key.clone(), placeholder);
                    }
                    Ok(None) => continue,
                    Err(error) => return Err(error),
                }
            }
        }

        let mut entry = serde_json::json!({
            "command": command,
            "args": args,
        });
        if !env.is_empty() {
            entry["env"] = serde_json::to_value(&env).unwrap_or_default();
        }
        Ok(entry)
    }

    /// Single-write startup rebuild of a local tool's mcp.json entry: build the
    /// fresh-install form (empty user config — startup has no user input, so secret
    /// placeholders resolve from the credential store, degrading per
    /// `build_local_server_entry` when they no longer resolve), merge the
    /// caller-supplied preserved user fields (everything except command/args/env)
    /// in memory, and write once. One atomic write instead of a
    /// rebuild-then-reapply pair: a crash can never leave the fresh form without
    /// the preserved fields.
    ///
    /// Returns the required-credential keys whose wiring could not be restored
    /// (empty = fully wired). Under the credential rule the written entry then
    /// carries `disabled: true` — an entry that cannot authenticate must not be
    /// enabled (the caller's note names the keys and the reinstall fix). The
    /// rule wins over a preserved `disabled: false`: a hand re-enable of an
    /// entry whose credential is gone would recreate the enabled-but-unwired
    /// state this rule exists to prevent; the note discloses the flip. A
    /// preserved `disabled: true` is kept: bare `disabled: true` is also the
    /// engine's valid hand-edit stop (`is_enabled` is `enabled && !disabled`,
    /// with an omitted `enabled` defaulting to true), the file carries no mark
    /// separating that user stop from this rule's own earlier auto-disable, and
    /// a repair is not a user request to re-enable — the caller's note
    /// discloses the kept flag instead.
    pub(super) fn write_rebuilt_local_entry(
        &self,
        manifest: &ToolManifest,
        server_dir: &std::path::Path,
        preserved: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Vec<String>, String> {
        let mut entry =
            self.build_local_server_entry(manifest, &HashMap::new(), server_dir, None, true)?;
        if let Some(object) = entry.as_object_mut() {
            for (key, value) in preserved {
                object.insert(key, value);
            }
        }
        // Judge the FINAL entry form (fresh wiring + preserved user fields):
        // a preserved hand edit can change the judged shape (a hand-added
        // `url` makes a hybrid the engine launches remotely), so judging the
        // pre-merge form could disable an entry on channels the final form
        // does not even use.
        let missing_secrets = entry_secret_keys_without_wiring(
            manifest,
            entry.as_object().unwrap_or(&serde_json::Map::new()),
        );
        if !missing_secrets.is_empty() {
            if let Some(object) = entry.as_object_mut() {
                object.insert("disabled".to_string(), serde_json::Value::Bool(true));
            }
        }
        with_mcp_json_lock(|| {
            let (mcp_path, mut mcp) = load_mcp_json_for_reconcile()?;
            let servers = mcp
                .get_mut("servers")
                .and_then(|s| s.as_object_mut())
                .ok_or("mcp.json 格式错误")?;
            servers.insert(manifest.id.clone(), entry);
            write_json_pretty(&mcp_path, &mcp)
        })?;
        Ok(missing_secrets)
    }

    pub(super) fn remove_from_mcp_json(&self, tool_id: &str) -> Result<(), String> {
        with_mcp_json_lock(|| {
            let mcp_path = paths::mcp_config_path();
            if !mcp_path.is_file() {
                return Ok(());
            }
            // An unparseable mcp.json is backed up and refused, never reset. This
            // writer is reachable at boot from the retired-tool cleanup and the
            // Python-repair downgrade, and from the UI uninstall: a reset there
            // would destroy the file before (cleanup) or despite (downgrade,
            // uninstall) the reconcile's backup — the callers' transactions roll
            // back instead, and the cleanup simply retries on a later boot.
            let (mcp_path, mut mcp) = load_mcp_json_for_reconcile()?;

            if let Some(servers) = mcp.get_mut("servers").and_then(|s| s.as_object_mut()) {
                // 先尝试加载 manifest 看是否有 servers 字段（远程工具有多条目）
                if let Some(manifest) = self.load_manifest(tool_id) {
                    if !manifest.servers.is_empty() {
                        for server in &manifest.servers {
                            servers.remove(&server.name);
                        }
                    } else {
                        servers.remove(tool_id);
                    }
                } else {
                    servers.remove(tool_id);
                }
            }

            write_json_pretty(&mcp_path, &mcp)
        })
    }

    /// Startup reconciliation for the given remote servers of one tool (callers pass
    /// `&manifest.servers` or a subset with contested keys removed):
    /// - A missing per-server entry is added with the exact fresh-install serialization
    ///   (startup has no user input, so secret placeholders resolve from the credential
    ///   store; a credential that is absent from the store leaves its wiring unwritten
    ///   rather than failing the restore, while a credential-store read failure fails
    ///   the restore so the next startup retries — installs keep the fail-loud
    ///   contract for both cases). Under the credential rule, a restored entry whose
    ///   required credential did not resolve carries `disabled: true` — an entry that
    ///   cannot authenticate must not boot enabled, where the only guaranteed outcome
    ///   is a 401 on first use; the reinstall flow writes a fresh entry (clearing the
    ///   flag) once the key is re-entered.
    /// - An existing entry whose manifest-derived shape (url/scopes/oauth_resource)
    ///   drifted from the current manifest is realigned; credential fields
    ///   (headers/env_headers/bearer_token_env_var) and forward-compatible fields are
    ///   preserved because they cannot be re-derived without user input. The `oauth`
    ///   block is the documented user-set client override, so an existing block is
    ///   never judged or rewritten — only a missing one is healed from the manifest.
    ///   The same credential rule migrates a legacy ENABLED entry without its required
    ///   auth wiring to `disabled: true`; already-disabled entries, OAuth-declared
    ///   servers, user-set `oauth` blocks, and hand-authored auth wiring the manifest
    ///   cannot judge (any non-`Authorization` header, or wiring pointing outside the
    ///   manifest's secret namespace) are exempt.
    /// - Entries not owned by this manifest are never touched.
    /// Idempotent: returns Ok(None) without writing when everything already matches.
    pub(super) fn reconcile_remote_mcp_entries(
        &self,
        manifest: &ToolManifest,
        servers: &[&super::types::RemoteServer],
    ) -> Result<Option<String>, String> {
        with_mcp_json_lock(|| {
            let (mcp_path, mut mcp) = load_mcp_json_for_reconcile()?;
            let servers_map = mcp
                .get_mut("servers")
                .and_then(|s| s.as_object_mut())
                .ok_or("mcp.json 格式错误")?;

            let mut changed: Vec<String> = Vec::new();
            for server in servers {
                if super::ENGINE_OWNED_MCP_SERVER_KEYS.contains(&server.name.as_str()) {
                    // Unreachable via reconcile_installed_mcp_entries (the caller
                    // filters these with a timeline note); kept as defense in depth
                    // so a direct caller can never fight the boot-time builtin upsert.
                    continue;
                }
                let had_entry = servers_map.get(&server.name).is_some();
                match servers_map
                    .get_mut(&server.name)
                    .and_then(|entry| entry.as_object_mut())
                {
                    // Present as an object: realign in place when the manifest-derived
                    // shape drifted. A non-object value takes the restore branch below.
                    Some(object) => {
                        if !remote_entry_matches_manifest(object, server) {
                            align_remote_entry_fields(object, server);
                            changed.push(format!("realigned remote entry '{}'", server.name));
                        }
                        // Credential rule, legacy migration: an enabled entry left
                        // enabled by an earlier restore or a hand edit without its
                        // required auth wiring cannot authenticate — it 401s on
                        // every use. Flip it to `disabled: true` instead of leaving
                        // a permanently broken enabled entry; the note names the
                        // missing keys and the fix (reinstall). Already-disabled
                        // entries are exempt, so a converged file is never rewritten.
                        if let Some(gaps) = entry_requires_disable(manifest, server, object) {
                            object.insert("disabled".to_string(), serde_json::Value::Bool(true));
                            changed.push(format!(
                                "disabled remote entry '{}' — required credential {} has no \
                                 auth wiring; reinstall the tool to re-enter it and enable",
                                server.name,
                                gaps.join(", ")
                            ));
                        }
                    }
                    _ => {
                        let mut entry = self.build_remote_server_entry(
                            manifest,
                            server,
                            &HashMap::new(),
                            true,
                        )?;
                        // Credential rule: an entry whose required credential is
                        // absent cannot authenticate — restoring it enabled only
                        // guarantees a 401 on first use. Such an entry is restored
                        // `disabled: true` instead; the reinstall flow writes a
                        // fresh entry (clearing the flag) once the user re-enters
                        // the key. OAuth-declared servers and hand-authored auth
                        // wiring are exempt: their login covers the entry without
                        // any key this rule could judge.
                        let missing_secrets = entry_secret_keys_without_wiring(
                            manifest,
                            entry.as_object().unwrap_or(&serde_json::Map::new()),
                        );
                        let disabled = !missing_secrets.is_empty()
                            && !credential_rule_exempt(
                                manifest,
                                server,
                                entry.as_object().unwrap_or(&serde_json::Map::new()),
                            );
                        if disabled {
                            if let Some(object) = entry.as_object_mut() {
                                object
                                    .insert("disabled".to_string(), serde_json::Value::Bool(true));
                            }
                        }
                        servers_map.insert(server.name.clone(), entry);
                        // Say what the restore could not do instead of reporting an
                        // unqualified success that 401s on first use. A key that
                        // held a non-object value was PRESENT, not missing — the
                        // write replaced a malformed shape, and the note must not
                        // claim otherwise.
                        let mut note = if had_entry {
                            format!("replaced malformed remote entry '{}'", server.name)
                        } else {
                            format!("restored missing remote entry '{}'", server.name)
                        };
                        if !disabled
                            && manifest
                                .config_fields
                                .iter()
                                .any(|field| field.target == "bearer" && !field.secret)
                        {
                            note.push_str(
                                "; its non-secret bearer key is not stored and could not be \
                                 re-derived — reinstall the tool to re-enter it",
                            );
                        }
                        if !missing_secrets.is_empty() {
                            if disabled {
                                note.push_str(&format!(
                                    "; no stored credential for {} — an entry without its \
                                     credential cannot authenticate, so it was restored \
                                     disabled; reinstall the tool to re-enter it and enable",
                                    missing_secrets.join(", ")
                                ));
                            } else {
                                note.push_str(&format!(
                                    "; no stored credential for {} — restored without that auth \
                                     wiring; reinstall the tool to re-enter it",
                                    missing_secrets.join(", ")
                                ));
                            }
                        }
                        changed.push(note);
                    }
                }
            }

            if changed.is_empty() {
                return Ok(None);
            }
            write_json_pretty(&mcp_path, &mcp)?;
            Ok(Some(changed.join("; ")))
        })
    }

    // Preserved user fields are folded into the rebuild itself
    // (`write_rebuilt_local_entry`): the fresh form and the preserved fields
    // land in one atomic write, so a crash between phases can never leave the
    // fresh form without them.
}

/// Read-only snapshot of the current mcp.json `servers` map for reconciliation
/// decisions, taken without `with_mcp_json_lock`. It gates *whether* a repair is
/// attempted and sources the user fields preserved across a rebuilt local
/// entry; the writes themselves re-read the file under the lock, and every
/// concurrent marketplace writer is excluded by
/// MARKETPLACE_TRANSACTION_LOCK (the boot-path writers run sequentially on the
/// same thread), so the merge cannot clobber a concurrent change to *other*
/// entries — the rebuilt entry's preserved user fields still come from this
/// snapshot, so a peer's concurrent edit of that same entry can be overwritten
/// (same-entry last-writer-wins).
pub(super) fn read_mcp_servers_snapshot() -> serde_json::Map<String, serde_json::Value> {
    let mcp_path = paths::mcp_config_path();
    let parsed: serde_json::Value = if mcp_path.is_file() {
        read_private_data_file(&mcp_path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_else(default_mcp_json)
    } else {
        default_mcp_json()
    };
    parsed
        .get("servers")
        .and_then(|s| s.as_object())
        .cloned()
        .unwrap_or_default()
}

/// First dead target of a local mcp.json entry: an absolute path (command or arg)
/// that no longer exists on disk. Bare interpreter names and relative args are
/// never judged (PATH/cwd resolution is out of scope), and neither are existing
/// directories, so managed-environment lifecycle stays with the Python repair path.
pub(super) fn dead_local_entry_target(entry: &serde_json::Value) -> Option<String> {
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(command) = entry.get("command").and_then(|v| v.as_str()) {
        candidates.push(command);
    }
    if let Some(args) = entry.get("args").and_then(|v| v.as_array()) {
        candidates.extend(args.iter().filter_map(|v| v.as_str()));
    }
    candidates
        .into_iter()
        .find(|s| Path::new(s).is_absolute() && !Path::new(s).exists())
        .map(str::to_string)
}

/// Required-credential source keys of `manifest` whose env-var NAME appears
/// in none of an mcp.json entry's auth wiring for the key's own declared
/// slot: the entry carries none of the manifest's required
/// store-resolvable wiring (a restore degraded because no stored credential
/// resolved, or the wiring was never written). This is the oracle for the
/// credential rule — a non-exempt entry with a gap here carries no wiring
/// the app can vouch for, so it must not boot enabled — and for the restore
/// notes that name the missing keys. Only names are reported — never
/// values. The oracle is static: it sees wiring, not credentials, so an
/// entry whose wiring remains while the keyring entry behind it was deleted
/// stays invisible (existing entries are never probed against the store — a
/// transiently locked keyring must never flip entries), and a required
/// non-secret bearer field (plaintext, never in the keyring) is out of
/// scope: the restore note discloses it instead — unless the entry is
/// itself restored disabled, where the disabled note already carries the
/// reinstall remedy that re-collects every field (pinned).
///
/// Channels are guarded by the entry shape so one function serves both
/// entry forms: a remote entry (`url`) wires secret_headers / secret bearer
/// config fields via `bearer_token_env_var` and `env_headers` (the engine's
/// `env_http_headers` alias included); a local entry (`command`) wires
/// secret_env / secret-or-sensitive env config fields via `env` values'
/// exact `${...}` placeholder tokens — the only form the engine's env
/// expansion resolves, so any other occurrence of the name in a plain value
/// is inert text.
///
/// The REMOTE channel is judged slot-bound: every builder pairs a key's
/// env-var name with the manifest's DECLARED slot — `bearer_token_env_var`
/// for an Authorization/Bearer channel ([`set_remote_secret_header`]), the
/// declared header's own entry in `env_headers` for a custom header — and
/// the engine resolves each map entry's value under THAT entry's name
/// (http transport), so a value parked under any other header never
/// reaches the server as auth. A manifest-namespace name under a foreign
/// slot (`"X-Sentinel": "PINVOU3_MCP_SECRET_K"` for a Bearer manifest)
/// therefore does not wire the key — it masks nothing. The scan also mirrors
/// the builder's same-key precedence: a source_key declared on an
/// Authorization `secret_headers` entry never receives the bearer slot (dual
/// Authorization writes with diverging schemes — Bearer prefix vs raw value —
/// would land a contradictory entry; the `secret_headers` declaration is the
/// authoritative one), so such a key is judged by that Authorization header
/// channel instead, and regardless of the header's own `required` flag — the
/// writer skips the bearer slot for the key in every mode, so the header
/// channel is the only live wiring it can ever have. Slot values are
/// compared exactly: the remote resolver looks an env var up by the value
/// string with no expansion, so a composed `${...}` value names a
/// different, unresolvable variable. Manifest-authored strings that also
/// land in the entry (`url`, `scopes`, `oauth` blocks,
/// `secret_headers[].header` names) are data no writer puts a secret name
/// into, so a name embedded there cannot mask a credential gap. OPTIONAL
/// (`required: false`) fields are excluded per channel: their absence is a
/// legitimate outcome (the qcc shape is OAuth-first), so "no stored
/// credential" would send an OAuth-only user hunting for a key they never
/// needed — and under the fallback it would be a claim we cannot verify
/// either way. An entry carrying BOTH markers (a hand-edited hybrid) is
/// judged by the remote channel alone: the engine launches the URL
/// whenever it is set, so the local channel cannot affect that entry's
/// authentication. An entry carrying neither marker (dead defense — every
/// production call site materializes its marker before judging) counts
/// every channel: the conservative direction for a shape this rule cannot
/// classify.
///
/// The LOCAL channel stays value-based on purpose: the builder writes the
/// manifest key's own `env` slot, but composed manifests legitimately
/// embed the placeholder token in a plain value the engine expands
/// (pinned), and a local entry's `env` is never carried across a rebuild,
/// so no writer-produced shape can park the token under another key.
fn entry_secret_keys_without_wiring(
    manifest: &ToolManifest,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    // Null-safe: the engine's typed round-trip materializes `"command": null`
    // on remote entries and `"url": null` on local entries, so a bare
    // `is_some` would count both channels for every engine-touched entry.
    let is_remote = entry
        .get("url")
        .and_then(serde_json::Value::as_str)
        .is_some();
    let is_local = entry
        .get("command")
        .and_then(serde_json::Value::as_str)
        .is_some();
    // Both markers (hand-edited hybrid): the engine launches the URL
    // whenever it is set, so only the remote channel can affect that
    // entry's authentication. Neither marker (dead defense): count every
    // channel.
    let counts_remote = is_remote || !(is_remote || is_local);
    let counts_local = (!is_remote && is_local) || !(is_remote || is_local);
    let env_header_slots = ["env_headers", "env_http_headers"]
        .iter()
        .filter_map(|key| entry.get(*key).and_then(serde_json::Value::as_object))
        .collect::<Vec<_>>();
    let bearer_slot = entry
        .get("bearer_token_env_var")
        .and_then(serde_json::Value::as_str);
    let remote_wired_in_bearer = |name: &str| bearer_slot == Some(name);
    let remote_wired_in_header = |slot_header: &str, name: &str| {
        env_header_slots.iter().any(|map| {
            map.iter().any(|(header, value)| {
                header.eq_ignore_ascii_case(slot_header) && value.as_str() == Some(name)
            })
        })
    };
    let secret_header_wired = |secret: &super::types::SecretHeader| {
        let name = mcp_secret_env_var(&secret.source_key);
        if secret.header.eq_ignore_ascii_case("authorization")
            && secret.scheme.eq_ignore_ascii_case("bearer")
        {
            remote_wired_in_bearer(&name)
        } else if secret.scheme.trim().is_empty() {
            remote_wired_in_header(&secret.header, &name)
        } else {
            // A scheme the builder refuses can never have produced wiring.
            false
        }
    };
    let env_slot = entry.get("env").and_then(serde_json::Value::as_object);
    let local_wired = |slot_key: &str| {
        let name = mcp_secret_env_var(slot_key);
        env_slot.is_some_and(|map| {
            map.values()
                .filter_map(|value| value.as_str())
                .any(|value| placeholder_value_contains_secret_name(value, &name))
        })
    };
    let mut keys: Vec<String> = Vec::new();
    let mut push = |key: &str| {
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
        }
    };
    if counts_remote {
        for secret in &manifest.secret_headers {
            if secret.required && !secret_header_wired(secret) {
                push(&secret.source_key);
            }
        }
        // The writer preempts the bearer slot when the same source_key is
        // also declared on an Authorization secret_headers entry (the
        // historical Tencent Docs shape: raw-token auth must not gain a
        // Bearer prefix) — for such a key the header channel is the only
        // live wiring, so judge the key by it, required or not. Demanding
        // the preempted slot here would report a correctly wired entry as
        // missing its credential and disable it on every startup, while the
        // install writer keeps emitting the same valid raw header — a
        // reconfigure could never converge.
        let secret_header_auth_keys: std::collections::HashSet<&str> = manifest
            .secret_headers
            .iter()
            .filter(|s| s.header.eq_ignore_ascii_case("authorization"))
            .map(|s| s.source_key.as_str())
            .collect();
        for field in &manifest.config_fields {
            if field.target == "bearer" && field.secret && field.required {
                let wired = if secret_header_auth_keys.contains(field.key.as_str()) {
                    manifest.secret_headers.iter().any(|s| {
                        s.source_key == field.key
                            && s.header.eq_ignore_ascii_case("authorization")
                            && secret_header_wired(s)
                    })
                } else {
                    remote_wired_in_bearer(&mcp_secret_env_var(&field.key))
                };
                if !wired {
                    push(&field.key);
                }
            }
        }
    }
    if counts_local {
        for secret in &manifest.secret_env {
            if secret.required && !local_wired(&secret.key) {
                push(&secret.key);
            }
        }
        for field in &manifest.config_fields {
            if field.target == "env"
                && field.required
                && (field.secret || is_sensitive_key_name(&field.key))
                && !local_wired(&field.key)
            {
                push(&field.key);
            }
        }
    }
    // Legacy `manifest.env` sensitive keys, modeled per writer: the local
    // builder wires every sensitive key into `env`, so each counts on its
    // own. The remote builder wires them only as an exclusive fallback —
    // never when any other auth wiring exists — and only the first resolving
    // key (`break`), as an Authorization/Bearer channel. So a remote entry
    // is judged as a whole: the channel is skipped entirely when other
    // wiring exists (the fallback never ran), and served when the
    // fallback's slot carries any legacy key's name (one wired key
    // authenticates the entry; the rest were never attempted).
    let legacy_keys: Vec<&String> = manifest
        .env
        .keys()
        .filter(|k| is_sensitive_key_name(k))
        .collect();
    if !legacy_keys.is_empty() {
        if counts_remote {
            // Remote: the legacy channel is judged as a whole — the builder's
            // fallback never ran when other wiring exists, and one wired key
            // served the entry (the rest were never attempted).
            if !remote_entry_has_auth_wiring(entry)
                && !legacy_keys
                    .iter()
                    .any(|k| remote_wired_in_bearer(&mcp_secret_env_var(k)))
            {
                for key in &legacy_keys {
                    push(key.as_str());
                }
            }
        } else {
            // Local: the builder wires every sensitive key, so each counts
            // on its own.
            for key in &legacy_keys {
                if !local_wired(key) {
                    push(key.as_str());
                }
            }
        }
    }
    keys
}

/// Whether a local `env` value wires the secret `name`: only the exact
/// `${name}` placeholder token does — that is the sole form the engine's env
/// expansion resolves (composition included, since `x${name}y` expands the
/// same token), and it is exactly what [`mcp_secret_placeholder`] writes.
/// Every other occurrence of the name in a plain value — a bare name, a
/// malformed placeholder — is inert text the engine sends verbatim, so it
/// must not mask a credential gap.
fn placeholder_value_contains_secret_name(value: &str, name: &str) -> bool {
    value.contains(&format!("${{{name}}}"))
}

/// Whether a remote entry carries any auth wiring the remote builder treats
/// as superseding its legacy `manifest.env` fallback — the entry-level
/// mirror of the builder's `headers.is_empty() && env_headers.is_empty() &&
/// bearer_token_env_var.is_none()` gate (the engine's `env_http_headers`
/// alias included). A value that is empty or whitespace-only wires nothing —
/// the host resolver skips empty/whitespace `env_headers` and bearer
/// env-var names, and a literal `headers` value that is empty or
/// whitespace authenticates nothing even though the engine sends it — so it
/// does not count: a hand-mangled dead header must not mask the credential
/// gap.
fn remote_entry_has_auth_wiring(entry: &serde_json::Map<String, serde_json::Value>) -> bool {
    let has_wired_value = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_object)
            .is_some_and(|object| {
                object
                    .values()
                    .any(|v| v.as_str().is_some_and(|name| !name.trim().is_empty()))
            })
    };
    has_wired_value(entry.get("headers"))
        || has_wired_value(entry.get("env_headers"))
        || has_wired_value(entry.get("env_http_headers"))
        || entry
            .get("bearer_token_env_var")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| !name.trim().is_empty())
}

/// Whether the credential rule's exemptions spare this entry. OAuth-declared
/// servers are exempt — their login is interactive (the engine drives the
/// flow on use), so there is no API key whose absence could be proven here;
/// the same exemption covers a user-set `oauth` block on an entry whose
/// manifest does not declare it, and it is blanket: an OAuth server that
/// additionally declares a required secret channel is spared too, at the
/// cost of leaving that channel's gap to the restore note. Converged
/// entries are spared — `disabled: true` (the stamp the engine's own toggle
/// and runtime API also write) and `enabled: false` (doctor-fix's stamp):
/// the engine's `is_enabled()` refuses both flags, so either way the entry
/// boots for nobody and flipping it would only overwrite another writer's
/// state. Hand-authored auth wiring the manifest cannot judge is exempt
/// (see [`entry_has_hand_auth_wiring`]).
fn credential_rule_exempt(
    manifest: &ToolManifest,
    server: &super::types::RemoteServer,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    if server.requires_oauth() {
        return true;
    }
    // Already disabled: the entry is converged, and existing entries are
    // never probed against the store — so a key that later re-enters the
    // store out of band (a keychain restore) cannot re-enable the entry
    // here; only the reinstall writer does. The engine's own disable
    // stamps earn the same respect: its toggle and runtime API write
    // `disabled: true` alongside `enabled: false`, and doctor-fix writes
    // `enabled: false` alone — `is_enabled()` refuses both flags, so
    // either way the entry boots for nobody and flipping it would only
    // overwrite another writer's state.
    if entry.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    if entry.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
        return true;
    }
    if entry.get("oauth").is_some_and(|value| !value.is_null()) {
        return true;
    }
    entry_has_hand_auth_wiring(manifest, entry)
}

/// Whether an entry carries auth wiring this rule cannot judge — wiring a
/// hand edit added that the manifest does not explain. HTTP header names are
/// case-insensitive (the writers compare with `eq_ignore_ascii_case`), and
/// the host resolver serves whatever env-var name a wiring value names
/// (through `env_headers` or the engine's `env_http_headers` alias — a
/// config copied from another tool keeps working), so:
/// - any `headers` member other than `Authorization` is hand auth, and a
///   non-blank `Authorization` value is exempt too: whether it came from
///   install-time user input or a hand edit, it is literal auth this rule
///   cannot judge — the app itself only ever writes `Authorization` there;
/// - an `env_headers` / `bearer_token_env_var` value naming an env var
///   outside the manifest's own secret namespace is hand wiring — the
///   builders only ever write `PINVOU3_MCP_SECRET_*` names derived from the
///   manifest.
/// Empty or whitespace-only values wire nothing on every channel, so they
/// are neither hand auth nor wiring. Such an entry may authenticate through
/// wiring this static rule cannot see, so it is left enabled instead of
/// disabled on a gap.
fn entry_has_hand_auth_wiring(
    manifest: &ToolManifest,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    if let Some(headers) = entry.get("headers").and_then(|v| v.as_object()) {
        // A blank value wires nothing on every channel (the same doctrine
        // `remote_entry_has_auth_wiring` applies), so a hand-mangled dead
        // header neither authenticates the entry nor spares it from the
        // credential rule.
        let wired =
            |value: &serde_json::Value| value.as_str().is_some_and(|v| !v.trim().is_empty());
        if headers
            .iter()
            .any(|(name, value)| !name.eq_ignore_ascii_case("authorization") && wired(value))
        {
            return true;
        }
        if headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("authorization") && wired(value))
        {
            return true;
        }
    }
    let manifest_secret_names: std::collections::HashSet<String> = manifest
        .secret_headers
        .iter()
        .map(|s| mcp_secret_env_var(&s.source_key))
        .chain(
            manifest
                .config_fields
                .iter()
                .filter(|f| f.target == "bearer" && f.secret)
                .map(|f| mcp_secret_env_var(&f.key)),
        )
        .chain(
            manifest
                .env
                .keys()
                .filter(|k| is_sensitive_key_name(k))
                .map(|k| mcp_secret_env_var(k)),
        )
        .collect();
    let foreign = |name: &str| !name.trim().is_empty() && !manifest_secret_names.contains(name);
    if ["env_headers", "env_http_headers"].into_iter().any(|key| {
        entry
            .get(key)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|map| map.values().any(|v| v.as_str().is_some_and(foreign)))
    }) {
        return true;
    }
    entry
        .get("bearer_token_env_var")
        .and_then(serde_json::Value::as_str)
        .is_some_and(foreign)
}

/// Whether a startup-written/reconciled entry must carry `disabled: true`
/// under the credential rule: an entry with none of the manifest's required
/// store-resolvable auth wiring cannot authenticate, so it must not boot
/// enabled. Returns the gap keys when the disable applies.
fn entry_requires_disable(
    manifest: &ToolManifest,
    server: &super::types::RemoteServer,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> Option<Vec<String>> {
    if credential_rule_exempt(manifest, server, entry) {
        return None;
    }
    let gaps = entry_secret_keys_without_wiring(manifest, entry);
    if gaps.is_empty() { None } else { Some(gaps) }
}

/// Whether an existing remote entry carries the exact manifest-derived fields a fresh
/// install would write. Credential fields are deliberately not compared: they come from
/// user input/keyring and may legitimately differ from what an empty startup config
/// would produce.
fn remote_entry_matches_manifest(
    object: &serde_json::Map<String, serde_json::Value>,
    server: &super::types::RemoteServer,
) -> bool {
    if object.get("url").and_then(|v| v.as_str()) != Some(server.url.as_str()) {
        return false;
    }
    let expected_scopes = if server.scopes.is_empty() {
        None
    } else {
        Some(serde_json::to_value(&server.scopes).unwrap_or_default())
    };
    match (expected_scopes.as_ref(), object.get("scopes")) {
        (None, None) => {}
        // An empty array is the absent form's alias; a fresh install never writes it.
        (None, Some(value)) if value.as_array().is_some_and(Vec::is_empty) => {}
        (None, Some(_)) => return false,
        (Some(expected), actual) => {
            if actual != Some(expected) {
                return false;
            }
        }
    }
    let expected_oauth: Option<serde_json::Value> = match &server.oauth {
        Some(oauth) => serde_json::to_value(oauth).ok(),
        None => None,
    };
    // The engine documents `oauth` as the user-set client override for
    // servers that require a pre-registered public client (instead of
    // dynamic registration). An existing block therefore belongs to the
    // user, not the manifest: it is never judged drifted and never
    // rewritten — only a missing (or null) block is healed from the
    // manifest (`align_remote_entry_fields`).
    let user_oauth_override = object.get("oauth").is_some_and(|value| !value.is_null());
    if !user_oauth_override && expected_oauth.is_some() {
        return false;
    }
    let resource = server
        .oauth_resource
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    match (
        resource,
        object.get("oauth_resource").and_then(|v| v.as_str()),
    ) {
        (None, None | Some("")) => {}
        (None, Some(_)) => return false,
        (Some(expected), actual) => {
            if actual != Some(expected) {
                return false;
            }
        }
    }
    true
}

/// Rewrite only the manifest-derived fields of an existing remote entry; everything
/// else (headers/env_headers/bearer_token_env_var/timeout/…) is kept as-is. The
/// one exception to "manifest-derived" is `oauth`: the engine documents it as the
/// user-set client override for servers requiring a pre-registered public client,
/// so an existing block is preserved verbatim and only a missing one is healed
/// from the manifest (matching `remote_entry_matches_manifest`).
fn align_remote_entry_fields(
    object: &mut serde_json::Map<String, serde_json::Value>,
    server: &super::types::RemoteServer,
) {
    object.insert(
        "url".to_string(),
        serde_json::Value::String(server.url.clone()),
    );
    if server.scopes.is_empty() {
        object.remove("scopes");
    } else if let Ok(scopes) = serde_json::to_value(&server.scopes) {
        object.insert("scopes".to_string(), scopes);
    }
    if object.get("oauth").is_some_and(|value| !value.is_null()) {
        // User-set client override: preserved verbatim (see
        // `remote_entry_matches_manifest`).
    } else {
        // Absent or an explicit null: write the manifest default, or clear a
        // null placeholder so the entry converges on the canonical absent form.
        match &server.oauth {
            Some(oauth) => {
                if let Ok(value) = serde_json::to_value(oauth) {
                    object.insert("oauth".to_string(), value);
                }
            }
            None => {
                object.remove("oauth");
            }
        }
    }
    match server
        .oauth_resource
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        Some(resource) => {
            object.insert(
                "oauth_resource".to_string(),
                serde_json::Value::String(resource.to_string()),
            );
        }
        None => {
            object.remove("oauth_resource");
        }
    }
}

#[cfg(test)]
mod pip_rounds_tests {
    use super::*;

    /// The satisfied-probe bound must hold at its shipped value: it executes
    /// before the install ladder on every install/repair with unsatisfied
    /// deps, so a silent loosening back to an unbounded (or effectively
    /// unbounded) probe re-opens the hang this bound closes — the probe is
    /// the one site the bounded-ladder comment cannot cover.
    /// The install ladder's other bounds shipped with no test references
    /// (r9 review): the attempt timeout and the stderr-tail width were
    /// covered only by comments. Hold their shipped values.
    #[test]
    fn pip_lane_bounds_hold_shipped_values() {
        assert_eq!(
            PIP_INSTALL_ATTEMPT_TIMEOUT,
            std::time::Duration::from_secs(1800)
        );
        assert_eq!(PIP_INSTALL_TOTAL_BUDGET, PIP_INSTALL_ATTEMPT_TIMEOUT);
        assert_eq!(PIP_ATTEMPT_MIN_BUDGET, std::time::Duration::from_secs(1));
        assert_eq!(PIP_FAILURE_TAIL_LINES, 20);
    }

    /// The probe pin above holds only the value: reverting the call site to
    /// an unbounded `output()` compiled and stayed green (r9 mutation). Pin
    /// the wiring — the construction must reach the bounded kill-tree
    /// helper carrying the probe timeout parameter, and the production entry
    /// must pass the shipped `PIP_SATISFIED_PROBE_TIMEOUT` constant.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn pip_satisfied_probe_wiring_is_bounded() {
        let source = include_str!("connectors.rs").replace("\r\n", "\n");
        let start = source
            .find("let mut probe = std::process::Command::new(python_cmd);")
            .expect("probe construction site present");
        let end = source[start..]
            .find("if satisfied")
            .map(|offset| start + offset)
            .expect("satisfied branch must follow the probe runner call");
        assert!(start < end);
        let compact =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };
        let window = compact(&source[start..end]);
        assert!(
            window.contains(
                "output_with_timeout_and_kill_tree_sanitized(probe,probe_timeout,&redact_pip_failure_secrets,)"
            ),
            "the satisfied probe must run under the bounded sanitized kill-tree helper"
        );
        assert!(
            window.contains("crate::platform::process::strip_python_override_env(&mutprobe)"),
            "the satisfied probe must strip the ambient PYTHON*/PIP_* override env before spawning"
        );
        let wrapper_start = source
            .find("pub(super) fn pip_install_deps(")
            .expect("pip_install_deps entry present");
        let wrapper_end = source[wrapper_start..]
            .find("fn pip_install_deps_with_budgets(")
            .map(|offset| wrapper_start + offset)
            .expect("budget seam follows entry");
        let wrapper = &source[wrapper_start..wrapper_end];
        assert!(
            wrapper.contains("PIP_INSTALL_TOTAL_BUDGET")
                && wrapper.contains("PIP_INSTALL_ATTEMPT_TIMEOUT")
                && wrapper.contains("PIP_SATISFIED_PROBE_TIMEOUT"),
            "pip_install_deps must delegate with the production budget and probe constants"
        );
    }

    #[test]
    fn pip_satisfied_probe_stays_at_30s() {
        assert_eq!(
            PIP_SATISFIED_PROBE_TIMEOUT,
            std::time::Duration::from_secs(30)
        );
    }

    /// r10 review: the pip lane's "python3 missing" classification keyed on
    /// the bare string literal `"spawn "` — a reworded runner message would
    /// have silently rerouted timeout kills into the missing-Python arm.
    /// The classification now consumes the runner's shared
    /// SPAWN_FAILURE_PREFIX constant; this pin holds the wiring (and, via
    /// the producer-side behavioral test in platform/process.rs, the
    /// message shape itself).
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn pip_spawn_classification_uses_the_shared_prefix() {
        let source = include_str!("connectors.rs").replace("\r\n", "\n");
        let production = &source[..source
            .find("#[cfg(test)]\nmod pip_rounds_tests {")
            .expect("test module boundary must exist")];
        let lane_start = production
            .find("fn pip_install_deps_lane(")
            .expect("pip_install_deps_lane must exist");
        let lane_end = production[lane_start..]
            .find("pub(super) fn add_to_mcp_json")
            .map(|offset| lane_start + offset)
            .expect("pip_install_deps_lane must precede add_to_mcp_json");
        assert!(lane_start < lane_end);
        let lane = {
            let raw = &production[lane_start..lane_end];
            raw.chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
        };
        let spawn_arm = "Err(e)ife.starts_with(crate::platform::process::SPAWN_FAILURE_PREFIX)=>{";
        let spawn_at = lane
            .find(spawn_arm)
            .expect("spawn-failure arm must use SPAWN_FAILURE_PREFIX");
        let terminal_at = lane
            .find("Err(e)ifpip_attempt_failure_is_terminal(&e)=>{")
            .expect("terminal classification arm must exist");
        assert!(spawn_at < terminal_at);
        assert_eq!(
            lane[spawn_at..terminal_at].matches("=>{").count(),
            1,
            "spawn-failure arm must immediately precede the terminal classification arm"
        );
        assert!(
            !lane.contains("starts_with(\"spawn"),
            "the spawn-failure arm must not key on a bare string literal"
        );
    }

    #[test]
    fn pip_total_budget_and_terminal_failures_are_pinned() {
        assert_eq!(
            PIP_INSTALL_TOTAL_BUDGET,
            std::time::Duration::from_secs(1800)
        );
        assert_eq!(PIP_INSTALL_TOTAL_BUDGET, PIP_INSTALL_ATTEMPT_TIMEOUT);
        let now = std::time::Instant::now();
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_secs(300), now),
            Some(std::time::Duration::from_secs(300))
        );
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_secs(3600), now),
            Some(PIP_INSTALL_ATTEMPT_TIMEOUT)
        );
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_secs(1), now),
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_millis(300_500), now),
            Some(std::time::Duration::from_millis(300_500)),
            "the exact remaining duration feeds the kill timer (an attempt can never \
             outlive the lane deadline); the runner rounds the reported timeout up itself"
        );
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_millis(999), now),
            None,
            "a sub-second remainder must not spawn a doomed timed out after 0s attempt"
        );
        assert_eq!(
            pip_attempt_budget(now, now + std::time::Duration::from_secs(1)),
            None
        );
        assert!(pip_attempt_failure_is_terminal(
            "python3 timed out after 1800s: fixture"
        ));
        assert!(pip_attempt_failure_is_terminal(
            "python3 timed out after 30s: fixture"
        ));
        assert!(pip_attempt_failure_is_terminal(
            "python3 output exceeded 4194304 bytes: fixture"
        ));
        assert!(pip_attempt_failure_is_terminal(
            "python3 output exceeded 4194304 bytes; subprocess tree termination requested: fixture"
        ));
        assert!(!pip_attempt_failure_is_terminal(
            "python3 wait error: fixture"
        ));
        assert!(!pip_attempt_failure_is_terminal(
            "spawn python3 failed: No such file or directory"
        ));
        assert!(
            !pip_attempt_failure_is_terminal(
                "python3 wait error: child stderr echoed python3 timed out after 30s and output exceeded"
            ),
            "timeout/overflow anchors in child detail must not spoof terminal classification"
        );
    }

    /// Review finding (2026-12-28): rounding the remaining duration up before
    /// handing it to the runner's kill timer let an attempt outlive the lane
    /// deadline by up to one second from rounding alone and still report
    /// success. Pin that the budget never exceeds the remaining time — the
    /// whole-second display round-up belongs to the runner
    /// (`timeout_display_secs`), not to the timer value.
    #[test]
    fn pip_attempt_budget_never_exceeds_the_lane_deadline() {
        let now = std::time::Instant::now();
        // The reviewer's scenario: a fractional remainder just under the
        // 1800s lane budget must reach the timer exactly, not rounded up past
        // the deadline (the old code returned 1800s here).
        let remaining = std::time::Duration::from_millis(1_799_500);
        assert_eq!(
            pip_attempt_budget(now + remaining, now),
            Some(remaining),
            "the kill timer must fire at the lane deadline, not up to 1s past it"
        );
        // Every fractional remainder stays within the deadline while still
        // spawning an attempt.
        for millis in [1_001u64, 1_500, 2_999, 61_421, 1_799_001, 1_799_999] {
            let remaining = std::time::Duration::from_millis(millis);
            let budget = pip_attempt_budget(now + remaining, now)
                .expect("a >= 1s remainder must still spawn an attempt");
            assert!(
                budget <= remaining,
                "budget {budget:?} must not exceed the remaining {remaining:?}"
            );
        }
        // The per-attempt cap still clamps when remaining exceeds it.
        assert_eq!(
            pip_attempt_budget(now + std::time::Duration::from_millis(2_400_500), now),
            Some(PIP_INSTALL_ATTEMPT_TIMEOUT)
        );
    }

    #[test]
    fn pip_failure_tail_redacts_apostrophe_and_fragment_or_semicolon_query_secrets() {
        for (case_index, secret) in [
            "https://user:pa'ssword@mirror.example/simple",
            "https://host/path#token=fragsecret",
            "https://host/path#access_token=fragsecret",
            "https://host/?a=b;token=semisecret",
            "https://h/a#f,https://k/b?token=secrettwo",
        ]
        .into_iter()
        .enumerate()
        {
            let tail = pip_failure_tail(&format!("pip failed fetching {secret}"));
            for leaked in ["ssword", "fragsecret", "semisecret", "secrettwo"] {
                assert!(
                    !tail.contains(leaked),
                    "redaction leaked fixture secret in case {case_index}"
                );
            }
        }
        let benign = pip_failure_tail("pip fetching https://mirror.example/simple?from=index");
        assert!(
            benign.contains("mirror.example/simple"),
            "benign URL must survive redaction"
        );
    }

    #[test]
    fn pip_failure_tail_redacts_credentials_before_tailing() {
        let text = "download https://user:secret@mirror.example/simple failed\n\
                    Authorization: Bearer ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let tail = pip_failure_tail(text);
        assert!(
            !tail.contains("user:secret"),
            "userinfo secret must be redacted"
        );
        assert!(
            tail.contains("mirror.example"),
            "host must survive redaction"
        );
        assert!(
            !tail.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "bearer token must be redacted"
        );
        assert!(
            tail.contains("[REDACTED]"),
            "redaction marker must be present"
        );
    }

    #[test]
    fn pip_failure_tail_redacts_url_userinfo_and_query_leaks() {
        for (case_index, text) in [
            "https://user:pa,ssword@mirror.example/simple",
            "https://user:pa;ssword@mirror.example/simple",
            "https://user:pa)ssword@mirror.example/simple",
        ]
        .into_iter()
        .enumerate()
        {
            let redacted = redact_pip_url_secrets(text);
            assert_eq!(
                redacted, "https://[REDACTED]@mirror.example/simple",
                "pure pass must strip whole userinfo in case {case_index}"
            );
            let tail = pip_failure_tail(text);
            assert!(
                !tail.contains("ssword"),
                "password must be redacted in case {case_index}"
            );
            assert!(
                !tail.contains("<invalid URL>"),
                "redaction must not emit an invalid URL in case {case_index}"
            );
            assert!(
                tail.contains("mirror.example/simple"),
                "host must survive redaction in case {case_index}"
            );
        }

        for (case_index, (url, expected_query)) in [
            (
                "https://mirror.example/simple?token=secretvalue",
                "token=[REDACTED]",
            ),
            (
                "https://mirror.example/simple?api_key=abcdefgh",
                "api_key=[REDACTED]",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let pure = redact_pip_url_secrets(url);
            assert_eq!(
                pure,
                format!("https://mirror.example/simple?{expected_query}"),
                "query redaction mismatch in case {case_index}"
            );
            let tail = pip_failure_tail(url);
            assert!(
                !tail.contains("secretvalue"),
                "query token must be redacted in case {case_index}"
            );
            assert!(
                !tail.contains("abcdefgh"),
                "query api key must be redacted in case {case_index}"
            );
            assert!(
                tail.contains("mirror.example/simple"),
                "host must survive query redaction in case {case_index}"
            );
        }

        let mixed =
            "HTTPS://alice:top,secret@mirror.example/simple?Token=t1&view=1&API_KEY=k2#frag";
        let pure = redact_pip_url_secrets(mixed);
        assert_eq!(
            pure,
            "HTTPS://[REDACTED]@mirror.example/simple?Token=[REDACTED]&view=1&API_KEY=[REDACTED]#frag"
        );

        let bare_token = "pip failed for sk-abcdefghijklmnopqrstuvwxyz012345";
        assert!(
            !pip_failure_tail(bare_token).contains("sk-abcdef"),
            "bare secret-like tokens must still be caught by redact_secret"
        );

        let plain_wheel = "https://files.pythonhosted.org/packages/ab/cd/demo-1.0-py3-none-any.whl";
        assert_eq!(redact_pip_url_secrets(plain_wheel), plain_wheel);
        assert_eq!(pip_failure_tail(plain_wheel), plain_wheel);
    }

    /// Pip diagnostics embed nested-scheme URLs whose continuation glues a
    /// sensitive query pair onto the authority
    /// (`...?next=https://h2&token=secret`): the pip lane shares the platform
    /// span walker, so the authority walk must terminate at the glued
    /// `key=` separator and the pairs tail must be redacted without a `?`
    /// anchor. Pinned on the pip side because pip error bodies are the lane
    /// that actually carries `?next=`-shaped redirect URLs.
    #[test]
    fn pip_url_redaction_redacts_pairs_glued_after_nested_scheme_authority() {
        let nested = redact_pip_url_secrets("https://h/x?next=https://h2&token=secret");
        assert_eq!(
            nested, "https://h/x?next=https://h2&token=[REDACTED]",
            "the glued pair after a nested scheme's authority must be pair-redacted"
        );
        let semicolon = redact_pip_url_secrets("https://h/x?next=https://h2;token=secret");
        assert_eq!(
            semicolon, "https://h/x?next=https://h2;token=[REDACTED]",
            "a glued `;token=` pair must be redacted like the `&` variant"
        );
        // Pinned no-regression: path semicolons stay legible, the query
        // anchor still redacts.
        assert_eq!(
            redact_pip_url_secrets("https://h/a;b?token=x"),
            "https://h/a;b?token=[REDACTED]"
        );
    }

    #[test]
    fn pip_failure_tail_keeps_ordinary_diagnostics_legible() {
        for (case_index, line) in [
            "ERROR: No matching distribution found for opencv-python-headless==4.10.0.84",
            "Could not find a version that satisfies the requirement sentence-transformers==3.0.1",
            "Using cached torch-2.5.1-cp312-cp312-manylinux_2_17_aarch64.whl",
            "File \"/home/alice/.venv/lib/python3.12/site-packages/pip/_internal/resolution/resolvelib/resolver.py\", line 123, in resolve",
            "Collecting python-docx>=1.1.0",
            "Looking in indexes: https://pypi.org/simple",
            "Requirement already satisfied: numpy>=1.26.0 in /home/alice/.venv/lib/python3.12/site-packages (1.26.4)",
            "Collecting pypi-attestations==1.0.0",
            "npm_config_registry=https://registry.npmjs.org",
            "hf_hub_offline=1",
            "eyJexample-1.0.0-py3-none-any.whl",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                pip_failure_tail(line),
                line,
                "ordinary diagnostic content must survive redaction in case {case_index}"
            );
        }
    }

    #[test]
    fn pip_redaction_redacts_embedded_and_nested_multiple_urls() {
        for (case_index, input) in [
            "https://a,https://user:pass@b",
            "https://a;https://user:pass@b",
            "https://user:pass@proxy.example/https://user2:pass2@github.com/x",
            "https://host.example/path?next=https://user:pass@b",
            "https://u1:p1@a,https://u2:p2@b",
        ]
        .into_iter()
        .enumerate()
        {
            let redacted = redact_pip_failure_secrets(input);
            for forbidden in ["user:pass", "user2:pass2", "u1:p1", "u2:p2"] {
                assert!(
                    !redacted.contains(forbidden),
                    "redaction leaked a nested/adjacent URL credential in case {case_index}"
                );
            }
            assert!(
                redacted.contains("[REDACTED]"),
                "case {case_index} must emit the redaction marker"
            );
            assert_eq!(
                redact_pip_failure_secrets(&redacted),
                redacted,
                "failure redaction must be idempotent in case {case_index}"
            );
            let tail = pip_failure_tail(input);
            for forbidden in ["user:pass", "user2:pass2", "u1:p1", "u2:p2"] {
                assert!(
                    !tail.contains(forbidden),
                    "pip_failure_tail leaked a nested/adjacent URL credential in case {case_index}"
                );
            }
        }
        assert_eq!(
            redact_pip_url_secrets("https://a,https://user:pass@b"),
            "https://a,https://[REDACTED]@b"
        );
        assert_eq!(
            redact_pip_url_secrets("https://a;https://user:pass@b"),
            "https://a;https://[REDACTED]@b"
        );
        assert_eq!(
            redact_pip_url_secrets(
                "https://user:pass@proxy.example/https://user2:pass2@github.com/x"
            ),
            "https://[REDACTED]@proxy.example/https://[REDACTED]@github.com/x"
        );
    }

    #[test]
    fn pip_redaction_covers_sensitive_query_and_free_text_gaps() {
        let benign_queries = [
            "https://h/x?x-api-key=secret1",
            "https://h/x?access_key=secret2",
            "https://h/x?secret_key=secret3",
            "https://h/x?private_key=secret4",
            "https://h/x?authorization=secret5",
            "https://h/x?aws_access_key_id=secret6",
            "https://h/x?foo='bar'&token=secret7",
            "https://h/x?api_key='secret8'",
            "https://h/x#?token=secret9",
            "https://h/x?token=abc;secret10",
            "https://h/x?token=abc'secret11",
            "path;token=secret12",
            "authorization=secret13",
            "https://host/simple,ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        ];
        for (case_index, input) in benign_queries.into_iter().enumerate() {
            let tail = pip_failure_tail(input);
            for forbidden in [
                "secret1",
                "secret2",
                "secret3",
                "secret4",
                "secret5",
                "secret6",
                "secret7",
                "secret8",
                "secret9",
                "secret10",
                "secret11",
                "secret12",
                "secret13",
                "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            ] {
                assert!(
                    !tail.contains(forbidden),
                    "redaction leaked fixture secret in case {case_index}"
                );
            }
        }
        assert_eq!(
            redact_pip_url_secrets("https://h/x#?token=secret9"),
            "https://h/x#?token=[REDACTED]"
        );
        assert_eq!(
            redact_pip_url_secrets("https://h/x?token=abc;secret10"),
            "https://h/x?token=[REDACTED]"
        );
        assert!(
            redact_pip_url_secrets("https://h/x?x-api-key=secret1")
                .contains("x-api-key=[REDACTED]")
        );
        assert!(
            redact_pip_failure_secrets("path;token=secret12").contains("path;token=[REDACTED]")
        );
        assert!(
            redact_pip_failure_secrets(
                "https://host/simple,ghp_abcdefghijklmnopqrstuvwxyz0123456789"
            )
            .contains("https://host/simple,[REDACTED]")
        );
    }

    #[test]
    fn pip_failure_tail_redacts_glued_token_prefixes_and_separator_boundaries() {
        let ghp = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let hf = "hf_abcdefghijklmnopqrstuvwxyz0123456789";
        let google = "AIzaSyA1234567890abcdefghijklmnopqrstuv";
        let pypi = "pypi-AgEIcHlwaS5vcmc1234567890abcdef";
        let npm = "npm_abcdefghijklmnopqrstuvwxyz0123456789";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        for (case_index, (input, forbidden)) in [
            (format!("foo={ghp}"), ghp),
            (format!("path:{ghp}"), ghp),
            (
                "Authorization:Bearer tokenvalue123".to_string(),
                "tokenvalue123",
            ),
            (format!("a/{ghp}"), ghp),
            (format!("x?{ghp}"), ghp),
            (format!("a&{ghp}"), ghp),
            (format!("a|{ghp}"), ghp),
            (format!("a.{ghp}"), ghp),
            (format!("foo={hf}"), hf),
            (format!("foo={google}"), google),
            (format!("foo={pypi}"), pypi),
            (format!("foo={npm}"), npm),
            (format!("foo={jwt}"), jwt),
        ]
        .into_iter()
        .enumerate()
        {
            let tail = pip_failure_tail(&input);
            assert!(
                !tail.contains(forbidden),
                "pip redaction leaked a glued token in case {case_index}"
            );
            assert!(
                tail.contains("[REDACTED]"),
                "case {case_index} must emit the redaction marker"
            );
            assert_eq!(
                pip_failure_tail(&tail),
                tail,
                "pip tail redaction must be idempotent in case {case_index}"
            );
        }
    }

    #[test]
    fn pip_failure_tail_caps_a_single_long_line_in_the_short_branch() {
        let text = format!("{}FINAL", "z".repeat(10_000));
        assert_eq!(text.lines().count(), 1);
        let tail = pip_failure_tail(&text);
        assert_eq!(
            tail.chars().count(),
            PIP_FAILURE_TAIL_LINE_CHARS + PIP_FAILURE_TAIL_LINE_MARKER.chars().count()
        );
        assert!(tail.ends_with(PIP_FAILURE_TAIL_LINE_MARKER));
        assert!(!tail.contains("FINAL"));
    }

    #[test]
    fn pip_failure_tail_caps_long_lines_and_keeps_tail_window() {
        let mut text = String::new();
        for index in 0..25 {
            if index == 24 {
                text.push_str(&"z".repeat(10_000));
                text.push_str("FINAL");
            } else {
                text.push_str(&format!("line {index}\n"));
            }
        }
        let tail = pip_failure_tail(&text);
        assert!(tail.starts_with("…(earlier 5 lines omitted)\n"), "{tail}");
        assert!(tail.contains("line 23"));
        let last_line = tail.lines().last().expect("tail line");
        assert_eq!(
            last_line.chars().count(),
            PIP_FAILURE_TAIL_LINE_CHARS + PIP_FAILURE_TAIL_LINE_MARKER.chars().count()
        );
        assert!(last_line.ends_with(PIP_FAILURE_TAIL_LINE_MARKER));
        assert!(last_line.starts_with("zzz"));
    }

    /// Wiring pins for the ladder body: reverting any of these left the helper
    /// tests green while the shipped lane lost the guard. Keep the source shape
    /// pinned with whitespace collapsed so rustfmt wrapping cannot mask a drop,
    /// and slice only `pip_install_deps_lane` so a later `Err(e) =>` arm in
    /// `add_to_mcp_json` (or elsewhere) can never be mistaken for the ladder's.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn pip_ladder_wiring_pins_budget_precheck_terminal_arm_and_attempt_timeout() {
        let source = include_str!("connectors.rs").replace("\r\n", "\n");
        let production = &source[..source
            .find("#[cfg(test)]\nmod pip_rounds_tests {")
            .expect("test module boundary must exist")];
        let compact =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };

        let lane_fn_start = production
            .find("fn pip_install_deps_lane(")
            .expect("pip_install_deps_lane body must exist");
        let lane_fn_end = production[lane_fn_start..]
            .find("pub(super) fn add_to_mcp_json")
            .map(|offset| lane_fn_start + offset)
            .expect("lane function must precede add_to_mcp_json");
        let lane_body = &production[lane_fn_start..lane_fn_end];

        let lane_deadline_at = lane_body
            .find("let lane_deadline = std::time::Instant::now() + lane_budget;")
            .expect("lane deadline declaration must exist");
        let probe_at = lane_body
            .find("let mut probe = std::process::Command::new(python_cmd);")
            .expect("satisfied probe must exist");
        let ladder_start = lane_body
            .find("let mut round_errors: Vec<String> = Vec::new();")
            .expect("ladder start must exist");
        assert!(
            lane_deadline_at < probe_at && probe_at < ladder_start,
            "the lane deadline must be set before the probe and the probe before the ladder"
        );

        let ladder = compact(&lane_body[ladder_start..]);
        let budget_at = ladder
            .find("pip_attempt_budget(lane_deadline,std::time::Instant::now())")
            .expect("budget precheck must call pip_attempt_budget with the lane deadline");
        let precheck_branch = ladder[budget_at..]
            .find("else{")
            .map(|offset| budget_at + offset)
            .expect("budget precheck must have an exhaustion branch");
        let run_at = ladder
            .find("matchrun(extra,index_args,attempt_timeout)")
            .expect("ladder must call run with the computed attempt_timeout");
        assert!(
            budget_at < precheck_branch && precheck_branch < run_at,
            "the budget precheck must guard every run attempt"
        );
        assert!(precheck_branch < run_at);
        assert!(
            ladder[precheck_branch..run_at].contains("totalinstallbudgetof{}sexhausted"),
            "the budget precheck else branch must return the lane-budget diagnostic"
        );
        assert!(
            ladder.contains(".min(attempt_cap)"),
            "each attempt timeout must also be clamped to attempt_cap"
        );
        assert!(
            !ladder.contains("run(extra,index_args,PIP_INSTALL_ATTEMPT_TIMEOUT)"),
            "run must receive the remaining-budget attempt_timeout, never the constant"
        );

        let run_start = lane_body
            .find("let run = |extra: &[&str],")
            .expect("run closure must exist");
        assert!(run_start < ladder_start);
        let run_window = compact(&lane_body[run_start..ladder_start]);
        assert!(
            run_window.contains("attempt_timeout:std::time::Duration"),
            "run must take the attempt timeout as a parameter"
        );
        assert!(
            run_window.contains(
                "output_with_timeout_and_kill_tree_sanitized(cmd,attempt_timeout,&redact_pip_failure_secrets,)"
            ),
            "run must pass attempt_timeout into the sanitized bounded runner"
        );
        assert!(
            run_window.contains("crate::platform::process::strip_python_override_env(&mutcmd)"),
            "the install children must strip the ambient PYTHON*/PIP_* override env before spawning"
        );
        assert!(
            !run_window
                .contains("output_with_timeout_and_kill_tree(cmd,PIP_INSTALL_ATTEMPT_TIMEOUT)"),
            "run must not bypass the lane-budget clamp with the constant timeout"
        );

        let terminal_at = ladder
            .find("Err(e)ifpip_attempt_failure_is_terminal(&e)=>{")
            .expect("terminal timeout/overflow match arm must exist");
        let generic_rel = ladder[terminal_at..]
            .find("Err(e)=>{")
            .expect("generic failed-attempt arm must follow the terminal arm");
        let generic_err_at = terminal_at + generic_rel;
        assert!(terminal_at < generic_err_at);
        let generic_branch = &ladder[generic_err_at..];
        assert!(
            generic_branch.contains("last_err=pip_failure_tail(&e);"),
            "the first Err(e)=>{{ arm after terminal must be the generic failed-attempt arm"
        );
        let terminal_branch = &ladder[terminal_at..generic_err_at];
        assert!(
            terminal_branch.contains("returnErr(pip_terminal_diagnostic("),
            "the terminal arm must fail fast via pip_terminal_diagnostic"
        );
        assert!(
            terminal_branch.contains("previousattemptin"),
            "the terminal diagnostic must retain same-round last_err context"
        );
        assert!(
            !terminal_branch.contains("last_err=pip_failure_tail")
                && !terminal_branch.contains(":{e}"),
            "the terminal arm must return immediately and never return the raw runner error"
        );
    }

    #[test]
    fn pip_failure_tail_keeps_last_lines_and_marks_omissions() {
        let short = (1..=20)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(pip_failure_tail(&short), short);
        let long = (1..=25)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = pip_failure_tail(&long);
        assert!(tail.starts_with("…(earlier 5 lines omitted)\n"), "{tail}");
        assert!(tail.contains("line 6\n"), "{tail}");
        assert!(tail.ends_with("line 25"), "{tail}");
        assert!(!tail.contains("line 5\n"), "{tail}");
    }

    /// Round-2 review regression: if the killed pip produced noisy output
    /// (>20 lines), passing the whole runner error to `pip_failure_tail` pushes
    /// the first-line decision fact ("timed out after Ns") out under the
    /// omission marker. `pip_terminal_diagnostic` hoists
    /// `pip_terminal_error_head` outside the tail and strips that head prefix
    /// from the tail body so the fact appears exactly once.
    #[test]
    fn pip_terminal_head_keeps_timeout_fact_outside_a_truncated_tail() {
        let chatter = (1..=30)
            .map(|n| format!("resolve backtrace line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let timed_out = format!("python3 timed out after 300s: {chatter}");

        let head = pip_terminal_error_head(&timed_out);
        assert_eq!(head, "python3 timed out after 300s", "{head}");

        let diagnostic = pip_terminal_diagnostic(
            "default index",
            &["--user"],
            std::time::Duration::from_secs(1800),
            "",
            &timed_out,
        );
        assert_eq!(
            diagnostic.matches("timed out after 300s").count(),
            1,
            "the timeout head must appear exactly once, never duplicated: {diagnostic}"
        );
        assert!(
            diagnostic.contains("…(earlier 10 lines omitted)"),
            "the tail must still carry its omission marker: {diagnostic}"
        );
        assert!(diagnostic.contains("lane budget 1800s"), "{diagnostic}");

        // Short (<=20-line) capture: head stated once and detail preserved once.
        let short_error = "python3 timed out after 30s: short resolver detail";
        let short_diagnostic = pip_terminal_diagnostic(
            "default index",
            &["--user"],
            std::time::Duration::from_secs(1800),
            "",
            short_error,
        );
        assert_eq!(
            short_diagnostic,
            "pip dependency install failed on default index (--user): python3 timed out after 30s: short resolver detail; lane budget 1800s"
        );
        assert_eq!(
            short_diagnostic.matches("timed out after 30s").count(),
            1,
            "{short_diagnostic}"
        );

        // The overflow terminal head also holds (including the kill annotation,
        // which contains no ": ").
        let overflow =
            "python3 output exceeded 4194304 bytes; subprocess tree termination requested: detail";
        assert_eq!(
            pip_terminal_error_head(overflow),
            "python3 output exceeded 4194304 bytes; subprocess tree termination requested"
        );
        // An error containing ": " cuts the head at the first ": ".
        assert_eq!(
            pip_terminal_error_head("python3 wait error: connection died"),
            "python3 wait error"
        );
        // An error genuinely without ": " is returned whole, losing nothing.
        assert_eq!(
            pip_terminal_error_head("python3 wait failed without detail"),
            "python3 wait failed without detail"
        );
        let context_diag = pip_terminal_diagnostic(
            "Tsinghua TUNA mirror",
            &["--user", "--break-system-packages"],
            std::time::Duration::from_secs(1800),
            "previous attempt in default index: earlier failure",
            "python3 timed out after 1800s",
        );
        assert_eq!(
            context_diag,
            "pip dependency install failed on Tsinghua TUNA mirror (--user --break-system-packages): python3 timed out after 1800s; lane budget 1800s; previous attempt in default index: earlier failure"
        );
    }

    /// The default-index round must run first as a whole round (respecting the
    /// user's pip.conf/corporate index; TUNA is only the last fallback): this
    /// test fails if the round order is swapped.
    #[test]
    fn pip_mirror_round_runs_after_default_round() {
        let rounds = pip_index_rounds();
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[0].0, "default index");
        assert!(
            rounds[0].1.is_empty(),
            "default-index round must not carry -i: {:?}",
            rounds[0].1
        );
        assert_eq!(rounds[1].0, "Tsinghua TUNA mirror");
        assert!(
            rounds[1].1.contains(&PIP_CN_MIRROR_INDEX),
            "fallback round must carry the TUNA index: {:?}",
            rounds[1].1
        );
    }

    #[test]
    fn pip_install_lock_path_is_standalone_outside_python_envs() {
        let path = pip_install_lock_path();
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("pip-install.lock")
        );
        assert_eq!(
            path.parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str()),
            Some("marketplace")
        );
    }

    #[test]
    fn pip_install_lock_serializes_threads_and_excludes_other_os_handles() {
        let dir = tempfile::tempdir().expect("temp dir");
        let lock_path = dir.path().join("marketplace").join("pip-install.lock");
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let completed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

        std::thread::scope(|scope| {
            for _ in 0..4 {
                let lock_path = &lock_path;
                let active = std::sync::Arc::clone(&active);
                let completed = std::sync::Arc::clone(&completed);
                scope.spawn(move || {
                    for _ in 0..5 {
                        with_pip_install_lock_at(lock_path, || {
                            let inside = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            assert_eq!(inside, 0, "two threads entered the pip critical section");
                            std::thread::sleep(std::time::Duration::from_millis(2));
                            active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                            Ok(())
                        })
                        .expect("lock helper must succeed on temp dir");
                        completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(completed.load(std::sync::atomic::Ordering::SeqCst), 20);
        assert!(lock_path.is_file(), "lock file must exist");

        // While the helper holds its OS lock, a second independently opened
        // OS handle (no shared process mutex) must not be able to write-lock
        // the file — the cross-process exclusion primitive.
        with_pip_install_lock_at(&lock_path, || {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let file = file_lock::open_lock_file(&lock_path)
                        .expect("open second lock file handle");
                    let mut other = fd_lock::RwLock::new(file);
                    let err = other
                        .try_write()
                        .expect_err("peer OS write lock must be excluded");
                    assert!(
                        err.kind() == std::io::ErrorKind::WouldBlock
                            || err.kind() == std::io::ErrorKind::AlreadyExists
                            || err.raw_os_error() == Some(33),
                        "unexpected contention error kind: {err:?}"
                    );
                });
            });
            Ok(())
        })
        .expect("outer lock section must succeed");
    }

    struct FakePythonLaneGuard {
        _env_restore: crate::platform::test_support::EnvRestore,
        _dir: tempfile::TempDir,
        counter: PathBuf,
        _env_lock: std::sync::MutexGuard<'static, ()>,
    }

    fn setup_fake_python_lane(script_template: &str) -> FakePythonLaneGuard {
        let env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let env_restore =
            crate::platform::test_support::EnvRestore::capture(&["PINVOU3_HOME", "PATH"]);
        NEXT_PIP_INSTALL_RESULT.store(0, std::sync::atomic::Ordering::SeqCst);
        let dir = tempfile::tempdir().expect("temp dir");
        let bin_dir = dir.path().join("bin");
        let home_dir = dir.path().join("home");
        std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");
        std::fs::create_dir_all(&home_dir).expect("create fake home dir");
        let counter = home_dir.join("pip-count");
        let script = script_template.replace("@COUNTER@", &counter.display().to_string());
        let python_path = bin_dir.join("python3");
        std::fs::write(&python_path, format!("#!/bin/sh\n{script}\n"))
            .expect("write fake python3 script");
        let chmod_status = std::process::Command::new("chmod")
            .arg("755")
            .arg(&python_path)
            .status()
            .expect("run chmod on fake python3");
        assert!(chmod_status.success(), "chmod fake python3 must succeed");

        let old_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: ENV_LOCK is held for the entire guard lifetime, serializing
        // every PATH / PINVOU3_HOME write in this process.
        unsafe { std::env::set_var("PINVOU3_HOME", &home_dir) };
        // SAFETY: same as above.
        unsafe { std::env::set_var("PATH", format!("{}:{old_path}", bin_dir.display())) };

        FakePythonLaneGuard {
            _env_restore: env_restore,
            _dir: dir,
            counter,
            _env_lock: env_lock,
        }
    }

    fn run_pip_seam_with_watchdog(
        lane_budget: std::time::Duration,
        attempt_cap: std::time::Duration,
        probe_timeout: std::time::Duration,
    ) -> (Result<(), String>, std::time::Duration) {
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let manager = super::MarketplaceManager::with_store(
                crate::platform::credential_store::MemoryCredentialStore::default(),
            );
            let manifest: ToolManifest = serde_json::from_value(serde_json::json!({
                "id": "pip-fake-lane-test",
                "name": "Pip Fake Lane Test",
                "description": "test fixture",
                "version": "1.0.0",
                "icon": "",
                "category": "test",
                "mcp_tools": [],
                "command": "python3",
                "args": [],
                "visibility": "public",
                "pip_dependencies": ["pinvou-test-nonexistent-package-fixture"]
            }))
            .expect("valid test manifest");
            let result = manager.pip_install_deps_with_budgets(
                &manifest,
                lane_budget,
                attempt_cap,
                probe_timeout,
            );
            let _ = tx.send((result, started.elapsed()));
        });
        let received = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("pip lane seam must finish within the 10s watchdog");
        handle.join().expect("pip lane worker must not panic");
        received
    }

    #[test]
    fn pip_timeout_kills_tree_fails_fast_with_head_once_and_single_invocation() {
        if crate::platform::capabilities::is_windows() {
            return;
        }
        let script = r#"if [ "$1" = "-c" ]; then
    exit 1
fi
count=0
if [ -f '@COUNTER@' ]; then
    read -r count < '@COUNTER@'
fi
echo $((count + 1)) > '@COUNTER@'
i=1
while [ "$i" -le 40 ]; do
    echo "pip resolver noise line $i" >&2
    i=$((i + 1))
done
/bin/sleep 5
exit 1"#;
        let guard = setup_fake_python_lane(script);
        let (result, elapsed) = run_pip_seam_with_watchdog(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(2),
        );
        let err = result.expect_err("a pip attempt that sleeps past attempt cap must fail");
        assert!(
            elapsed < std::time::Duration::from_secs(8),
            "fail-fast timeout ladder took too long: {elapsed:?} ({err})"
        );
        let invocations = std::fs::read_to_string(&guard.counter)
            .expect("fake pip must have run once")
            .trim()
            .to_string();
        assert_eq!(
            invocations, "1",
            "terminal timeout must not retry remaining flag/mirror attempts: {err}"
        );
        assert!(err.contains("timed out after 1s"), "{err}");
        assert_eq!(
            err.matches("timed out after 1s").count(),
            1,
            "timeout head must appear exactly once in the diagnostic: {err}"
        );
        assert!(err.contains("lane budget 5s"), "{err}");
        assert!(
            err.contains("…(earlier") && err.contains("lines omitted)"),
            "noisy 40-line stderr must keep a marked tail: {err}"
        );
        assert!(!err.contains("test-injected"), "{err}");
    }

    #[test]
    fn pip_probe_elapsed_time_exhausting_lane_budget_skips_pip() {
        if crate::platform::capabilities::is_windows() {
            return;
        }
        let script = r#"if [ "$1" = "-c" ]; then
    /bin/sleep 2
    exit 1
fi
count=0
if [ -f '@COUNTER@' ]; then
    read -r count < '@COUNTER@'
fi
echo $((count + 1)) > '@COUNTER@'
exit 1"#;
        let guard = setup_fake_python_lane(script);
        let (result, elapsed) = run_pip_seam_with_watchdog(
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(5),
        );
        let err = result.expect_err("lane budget consumed by probe must exhaust budget");
        assert!(elapsed < std::time::Duration::from_secs(8), "{elapsed:?}");
        assert!(
            err.contains("total install budget of 1s exhausted"),
            "expected budget-exhaustion diagnostic, got: {err}"
        );
        assert!(!err.contains("timed out after"), "{err}");
        assert!(
            !guard.counter.exists(),
            "exhausted lane budget must never spawn a pip install process"
        );
    }

    #[test]
    fn pip_ordinary_failure_falls_back_to_tuna_mirror_round() {
        if crate::platform::capabilities::is_windows() {
            return;
        }
        let script = r#"if [ "$1" = "-c" ]; then
    exit 1
fi
count=0
if [ -f '@COUNTER@' ]; then
    read -r count < '@COUNTER@'
fi
echo $((count + 1)) > '@COUNTER@'
echo "$*" >> "$(dirname '@COUNTER@')/pip-args"
case " $* " in
    *" https://pypi.tuna.tsinghua.edu.cn/simple "*) exit 0 ;;
esac
echo "ERROR: No matching distribution found for pinvou-test-nonexistent-package-fixture" >&2
exit 1"#;
        let guard = setup_fake_python_lane(script);
        let (result, elapsed) = run_pip_seam_with_watchdog(
            std::time::Duration::from_secs(15),
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(2),
        );
        result.expect("the TUNA fallback round must succeed after the default round fails");
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "ordinary fallback ladder took too long: {elapsed:?}"
        );
        let invocations = std::fs::read_to_string(&guard.counter)
            .expect("fake pip invocation counter")
            .trim()
            .to_string();
        assert_eq!(
            invocations, "4",
            "three default-index flag attempts must precede the TUNA round"
        );
        let args_log = std::fs::read_to_string(
            guard
                .counter
                .parent()
                .expect("counter parent")
                .join("pip-args"),
        )
        .expect("fake pip args log");
        let lines: Vec<&str> = args_log.lines().collect();
        assert_eq!(lines.len(), 4, "one args line per invocation");
        for line in &lines[..3] {
            assert!(
                !line.contains("pypi.tuna.tsinghua.edu.cn"),
                "default round must not use the mirror: {line}"
            );
        }
        assert!(lines[0].contains("--user"), "{}", lines[0]);
        assert!(
            lines[1].contains("--break-system-packages"),
            "second default attempt must add break-system-packages: {}",
            lines[1]
        );
        assert!(
            lines[3].contains("-i https://pypi.tuna.tsinghua.edu.cn/simple"),
            "fallback round must pass the TUNA index flag: {}",
            lines[3]
        );
    }

    #[test]
    fn pip_redaction_keeps_bare_commas_inside_url_span_and_splits_next_url() {
        for (case_index, (input, forbidden)) in [
            (
                "pip failed fetching https://mirror.example/simple?tags=foo,bar&token=supersecrettoken",
                "supersecrettoken",
            ),
            (
                "https://example.com/a,b?token=secretvalue",
                "secretvalue",
            ),
            (
                "https://mirror.example/simple?token=abc,defsecretpart",
                "defsecretpart",
            ),
            (
                "https://h/a#f,https://k/b?token=secrettwo",
                "secrettwo",
            ),
            (
                "https://h/a#f,HTTPS://k/b?token=secrettwo",
                "secrettwo",
            ),
            (
                "https://üser:pässword@mirror.example/a,b?X-Amz-Signature=abc,def",
                "pässword",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let redacted = redact_pip_failure_secrets(input);
            assert!(
                !redacted.contains(forbidden),
                "redaction leaked a fixture value in case {case_index}"
            );
            assert!(
                redacted.contains("[REDACTED]"),
                "case {case_index} must emit the redaction marker"
            );
            assert_eq!(
                redact_pip_failure_secrets(&redacted),
                redacted,
                "failure redaction must be idempotent in case {case_index}"
            );
            let tailed = pip_failure_tail(input);
            assert!(
                !tailed.contains(forbidden),
                "pip_failure_tail leaked a fixture value in case {case_index}"
            );
        }

        let query_comma = redact_pip_url_secrets(
            "https://mirror.example/simple?tags=foo,bar&token=supersecrettoken",
        );
        assert_eq!(
            query_comma,
            "https://mirror.example/simple?tags=foo,bar&token=[REDACTED]"
        );
        let token_comma = redact_pip_url_secrets("https://mirror.example/simple?token=abc,def");
        assert_eq!(
            token_comma,
            "https://mirror.example/simple?token=[REDACTED]"
        );
        let two_urls = redact_pip_url_secrets("https://h/a#f,https://k/b?token=secrettwo");
        assert_eq!(two_urls, "https://h/a#f,https://k/b?token=[REDACTED]");
    }

    #[test]
    fn pip_query_key_matching_covers_cloud_oauth_and_percent_encoded_names() {
        for (case_index, (url, expected_key)) in [
            (
                "https://h/x?X-Amz-Signature=awssecretsig",
                "X-Amz-Signature",
            ),
            (
                "https://h/x?X-Amz-Security-Token=awssectoken",
                "X-Amz-Security-Token",
            ),
            ("https://h/x?X-Amz-Credential=awscred", "X-Amz-Credential"),
            (
                "https://h/x?client_secret=oauthclientsecret",
                "client_secret",
            ),
            ("https://h/x?refresh_token=oauthrefreshtok", "refresh_token"),
            ("https://h/x?auth_token=authsecretvalue", "auth_token"),
            ("https://h/x?api-key=apikeysecretval", "api-key"),
            ("https://h/x?id_token=idtokensecretval", "id_token"),
            ("https://h/x?api_secret=apisecretvalue", "api_secret"),
            ("https://h/x?access%5Ftoken=pctokenvalue", "access%5Ftoken"),
            (
                "https://h/x?client%2Dsecret=pctsecretvalue",
                "client%2Dsecret",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let redacted = redact_pip_url_secrets(url);
            assert_eq!(
                redacted,
                format!("https://h/x?{expected_key}=[REDACTED]"),
                "sensitive query key was not redacted in case {case_index}"
            );
        }

        for benign in [
            "design=monkey1",
            "monkey=design2",
            "from=index",
            "tag=foo,bar",
        ] {
            let url = format!("https://h/x?{benign}");
            assert_eq!(
                redact_pip_url_secrets(&url),
                url,
                "benign query key must survive"
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn load_mcp_json_for_reconcile_rejects_non_object_servers() {
        crate::platform::test_support::with_temp_home("pinvou-connectors-mcp-shape", || {
            for body in [r#"{"servers":[]}"#, r#"{"servers":"x"}"#, r#"[]"#] {
                let path = paths::mcp_config_path();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, body).unwrap();
                assert!(
                    load_mcp_json_for_reconcile().is_err(),
                    "malformed mcp.json shape must be refused"
                );
            }

            for body in [r#"{}"#, r#"{"other":1}"#] {
                let path = paths::mcp_config_path();
                std::fs::write(&path, body).unwrap();
                let (_, value) = load_mcp_json_for_reconcile().expect("missing servers heals");
                assert!(value["servers"].is_object());
            }

            let path = paths::mcp_config_path();
            std::fs::write(&path, r#"{"servers":{"a":{"command":"x"}}}"#).unwrap();
            let (_, value) = load_mcp_json_for_reconcile().expect("valid servers accepted");
            assert!(value["servers"]["a"].is_object());
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn preflight_mcp_json_for_reconcile_is_read_only_for_corrupt_files() {
        crate::platform::test_support::with_temp_home("pinvou-connectors-mcp-preflight", || {
            let path = paths::mcp_config_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let corrupt = b"{not-json";
            std::fs::write(&path, corrupt).unwrap();
            assert!(
                preflight_mcp_json_for_reconcile().is_err(),
                "corrupt mcp.json must fail the preflight"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                corrupt,
                "preflight must leave the original bytes untouched"
            );
            let count_backups = || {
                std::fs::read_dir(path.parent().unwrap())
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter(|entry| {
                                entry
                                    .file_name()
                                    .to_string_lossy()
                                    .starts_with("mcp.json.corrupt.")
                            })
                            .count()
                    })
                    .unwrap_or(0)
            };
            assert_eq!(
                count_backups(),
                0,
                "read-only preflight must not write a corrupt-file backup"
            );
            assert!(
                load_mcp_json_for_reconcile().is_err(),
                "authoritative loader must still reject the corrupt file"
            );
            assert_eq!(
                count_backups(),
                1,
                "authoritative loader still owns the backup write"
            );
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn sanitized_runner_prevents_cut_url_secret_leaks_in_terminal_diagnostic() {
        use std::time::Duration;
        let _env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let password_url = "https://alice:supersecretpassword@mirror.example/simple";
        let password_payload = {
            let mut text = "x".repeat(2996);
            text.push_str(password_url);
            text.push_str(&"y".repeat(5400 - text.len()));
            text
        };

        let token_prefix = "https://mirror.example/simple?token=";
        let token_payload = format!(
            "{}{}supersecrettokenvalue\n{}",
            "x".repeat(3000 - token_prefix.len()),
            token_prefix,
            "y".repeat(2390)
        );

        for (case_index, (payload, forbidden)) in [
            (password_payload, "secretpassword"),
            (token_payload, "tokenvalue"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut command = std::process::Command::new(crate::platform::os::python_command());
            command
                .args([
                    "-c",
                    "import sys,time; sys.stderr.write(sys.argv[1]); sys.stderr.flush(); time.sleep(30)",
                ])
                .arg(&payload);
            let error = crate::platform::process::output_with_timeout_and_kill_tree_sanitized(
                command,
                Duration::from_secs(3),
                &redact_pip_failure_secrets,
            )
            .expect_err("sleeper must time out");
            let diagnostic = pip_terminal_diagnostic(
                "default index",
                &["--user"],
                Duration::from_secs(1800),
                "",
                &error,
            );
            assert!(
                !diagnostic.contains(forbidden),
                "terminal diagnostic leaked cut secret fragment in case {case_index}"
            );
            assert_eq!(
                diagnostic.matches("timed out after").count(),
                1,
                "timeout head must appear exactly once in case {case_index}"
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn pip_terminal_diagnostic_keeps_stderr_root_cause_after_large_stdout() {
        use std::time::Duration;
        let _env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut command = std::process::Command::new(crate::platform::os::python_command());
        command.args([
            "-c",
            "import sys,time; sys.stdout.write('collecting noisy dependency candidate metadata line filler filler filler\\n' * 300); sys.stdout.flush(); sys.stderr.write('ERROR: No matching distribution found for pinvou3-test-only\\n'); sys.stderr.flush(); time.sleep(30)",
        ]);
        let error = crate::platform::process::output_with_timeout_and_kill_tree_sanitized(
            command,
            Duration::from_secs(3),
            &redact_pip_failure_secrets,
        )
        .expect_err("sleeper must time out");
        let diagnostic = pip_terminal_diagnostic(
            "default index",
            &["--user"],
            Duration::from_secs(1800),
            "",
            &error,
        );
        assert!(
            diagnostic.contains("ERROR: No matching distribution found for pinvou3-test-only"),
            "stderr root-cause line must survive in the terminal diagnostic tail"
        );
    }
}
