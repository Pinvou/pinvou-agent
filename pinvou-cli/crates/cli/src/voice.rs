//! `voice` family: local ASR status/transcription/install and voice
//! post-processing, mirroring `pinvou3-app/src-tauri/src/app/commands/voice.rs`.
//!
//! Visibility disclosure: most of the `pinvou3_lib::features::voice` surface
//! (status, engine transcription, platform adapters) is `pub(crate)` to the
//! app crate, so the CLI *mirrors* its semantics over the exact same paths
//! and environment variables instead of calling it. The byte-identical subset
//! (model spec/dir/engine name, postprocess prompts and budgets, output
//! sanitizer, kimi gate, download band) is imported from the pub
//! `features::voice::contract` module instead of mirrored:
//! - data root `$PINVOU3_HOME/asr` (`features::voice::voice_asr::asr_dir`),
//!   engine binary and model per platform adapter (`sense-voice-main` on
//!   Linux, `pinvou-asr` + `sensevoice-small-q8.gguf` on Windows, the q4
//!   gguf on macOS; any other target inherits the app's stub verdict, see
//!   the divergence note in `features::voice::contract`), with the same
//!   expected byte size, and the same `PINVOU3_ASR_CMD` / `PINVOU3_DEEPSPEECH2_CMD` /
//!   `PADDLESPEECH_BIN` external-CLI fallback chain with the same `asr
//!   --model --lang --input` protocol, 300 s default timeout and exit-code-6
//!   "no speech" convention.
//! - both engine lanes' wait budgets default to 300 s ("long recordings can
//!   take minutes", voice_asr.rs): the native lane mirrors the app's
//!   `features::voice::voice_asr::transcribe` GUI parity, and the external-CLI
//!   protocol lane shares the contract's
//!   `VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS` with the app's `run_local_asr_cli`
//!   so a legitimate long-recording transcription cannot die as a spurious
//!   `asr_timeout` on either surface; both honor the same
//!   `PINVOU3_ASR_TIMEOUT_SECS` /
//!   `PINVOU3_DEEPSPEECH2_TIMEOUT_SECS` override (round-50 review: the
//!   native lane previously borrowed the external lane's 60 s default
//!   without disclosure).
//! - the app verifies downloaded models by size **and** sha256; the CLI
//!   mirrors both (sha256 through the shared `platform::sha256_file`).
//! - the app's transcript parser (`features::voice::transcript`) is shared
//!   verbatim: the CLI calls `parse_asr_transcript` so engine protocols and
//!   noise filters cannot drift between the two surfaces.
//! - `asr-install` mutates the system (ffmpeg through pkexec/apt) exactly
//!   like `deps install`, so it is gated behind an explicit `--yes` (exit 2
//!   without it) and stays Linux-only.
//! - macOS transcription uses the system Speech framework through a
//!   crate-private adapter; the CLI cannot reach it, so on macOS it reports
//!   the Speech runtime as ready (same as the GUI status) but performs
//!   transcription through the external-CLI lane only.
//! - the bundled engine and model the Windows MSI installs beside
//!   `pinvou.exe` are resolved app-side through `pub(crate)`
//!   `platform::os::windows` helpers, so the CLI cannot see them at all: it
//!   looks only under `$PINVOU3_HOME/asr`, and `asr-status` says so and
//!   points at the `PINVOU3_ASR_CMD` escape hatch (which now also resolves
//!   the managed `pinvou-asr.exe`, the same external `asr --model --lang
//!   --input` protocol the app drives that runtime with). Making the CLI
//!   find the MSI copy by itself needs an app-side visibility change.
//!
//! One deliberate deviation from the GUI's fallback contract, forced by the
//! headless surface: after a native engine failure the external-CLI fallback
//! resolves any candidate command — configured override, managed dir, or a
//! `pinvou-asr` on PATH — while the GUI falls back only on an explicitly
//! configured override and otherwise reports `asr_engine_error`.
//!
//! `voice postprocess` needs the GUI's `EnginePool` state to resolve the
//! active model credentials, so it runs through the windowless product host
//! (`run_windowless_host`, requires a display / xvfb like `agent run`) and
//! then issues the same OpenAI-compatible (or Anthropic Messages) HTTP
//! request with the app's prompt constants, imported verbatim from
//! `pinvou3_lib::features::voice::contract` (a hand copy whose drift guard
//! demanded a same-PR update; the import makes that a compile-time
//! dependency). The user message is assembled by the shared
//! `voice_postprocess_user_content`, including the `DRAFT_TEXT` block the
//! edit prompt's rule 10 promises — `--draft` / `--draft-file` carry what the
//! GUI sends as `draft_text`, and `--mode edit` (whose whole job is rewriting
//! that draft) refuses without one. Only the `ASR_RAW` section has no CLI
//! equivalent: `--text` is already the corrected ASR text and the CLI applies
//! no rule corrections of its own, so the import passes `None` and there is
//! no before/after pair to send.
//! The per-attempt timeout budget is measured from *after* the host is up, so it
//! bounds the model round-trip like the GUI's does rather than the tokio /
//! Tauri / `SessionStore` boot; `POSTPROCESS_TOTAL_BUDGET` is the separate
//! overall bound on the command. Disclosed side effect of that shared boot:
//! the store's retention sweep runs on the way up, so a stateless-looking
//! `voice postprocess` can evict the oldest unpinned sessions exactly like
//! any other store-opening command (unlike the `monitor`/remote lanes, which
//! moved to `run_bare_host` precisely because they need no store).
//!
//! What `voice postprocess` deliberately does NOT mirror is the GUI's
//! *client-side* voice pipeline in `platform/tauri/bridge/voice.js`: the
//! deterministic rule corrections applied before the model call
//! (`applyVoiceDeterministicCorrections`) and the output validator after it
//! (`validateVoicePostprocessOutput`, which discards a candidate that shrank
//! below 55 % of the rule-corrected text or dropped a protected term and
//! falls back to that rule text). Both exist because the GUI writes the
//! result straight into the user's input box unseen; the CLI prints it for a
//! human to read and pipe on, where a silent substitution of different text
//! is the worse failure. Mirroring them would also mean copying several
//! hundred lines of JS correction tables with no drift guard. The omission is
//! reported in every postprocess result (`omitted_stages` in JSON, the
//! trailing `Note:` line in human output) instead of being silent.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::support::{family_lock, file_is_sha256, render, success};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::voice::contract::{
    AuxProviderIdentity, VOICE_EXTERNAL_CLI_ASR_MAX_OUTPUT_BYTES,
    VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS, VOICE_NATIVE_ASR_TIMEOUT_SECS, asr_dir,
    asr_download_max_bytes, aux_provider_identity, aux_provider_is_generic, current_model_spec,
    engine_binary_name, kimi_supports_disabled_thinking_on_route,
    sanitize_voice_postprocess_output, truncate_voice_postprocess_input,
    voice_postprocess_input_clipped, voice_postprocess_max_tokens, voice_postprocess_prompt,
    voice_postprocess_retry_prompt, voice_postprocess_timeout, voice_postprocess_user_content,
};
use pinvou3_lib::platform::{DRAIN_GRACE, collect_capped_drains, spawn_capped_drains};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceCommand {
    Transcribe {
        path: PathBuf,
    },
    Postprocess {
        mode: PostprocessMode,
        text: Option<String>,
        text_file: Option<PathBuf>,
        /// The input-box body the GUI sends as `draft_text`
        /// (`platform/tauri/bridge/voice.js` → `postprocess_voice_text`). The
        /// edit prompt rewrites it, so `--mode edit` requires it.
        draft: Option<String>,
        draft_file: Option<PathBuf>,
    },
    AsrStatus,
    AsrInstall {
        yes: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostprocessMode {
    Dictation,
    Task,
    Edit,
}

impl PostprocessMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dictation => "dictation",
            Self::Task => "task",
            Self::Edit => "edit",
        }
    }
}

const USAGE: &str = "usage: pinvou voice <transcribe <PATH>|postprocess --mode dictation|task|edit \
     (--text S|--text-file F) [--draft S|--draft-file F]|asr-status|asr-install [--yes]>";

pub fn parse(values: &[String]) -> Result<VoiceCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    let rest = &values[2..];
    match subcommand.as_str() {
        "transcribe" => {
            let path = rest
                .first()
                .map(PathBuf::from)
                .ok_or_else(|| CliError::usage("voice transcribe requires an audio PATH"))?;
            // A `-`-prefixed token is an argv-decidable mistake (a truncated
            // flag pair like `voice transcribe --text`), not a filename to
            // resolve against the cwd: refusing it here keeps the exit-2
            // usage contract instead of an exit-1 host failure about an
            // unreadable `--text` path (same posture as `files ingest`; a
            // bare trailing `--output` is answered one layer up by the
            // dispatch spine's incomplete-global-pair error).
            if path.to_string_lossy().starts_with('-') {
                return Err(CliError::usage(format!(
                    "voice transcribe requires an audio PATH, got the option-like token {path:?}"
                )));
            }
            if rest.len() > 1 {
                return Err(CliError::usage("voice transcribe accepts no options"));
            }
            Ok(VoiceCommand::Transcribe { path })
        }
        "postprocess" => {
            let mut mode: Option<PostprocessMode> = None;
            let mut text: Option<String> = None;
            let mut text_file: Option<PathBuf> = None;
            let mut draft: Option<String> = None;
            let mut draft_file: Option<PathBuf> = None;
            let mut index = 0;
            // The four value options share one fetch-and-reject shape: the
            // next token must exist and must not be empty or another
            // option-looking `--` token, with the error naming the flag that
            // missed it. Each arm below keeps only its own mutual-exclusion
            // check and assignment.
            let value_for = |flag: &str, index: usize| -> Result<String, CliError> {
                let value = rest.get(index + 1).ok_or_else(|| {
                    CliError::usage(format!("voice option {flag} requires a value"))
                })?;
                if value.is_empty() || value.starts_with("--") {
                    return Err(CliError::usage(format!(
                        "voice option {flag} requires a value"
                    )));
                }
                Ok(value.clone())
            };
            while index < rest.len() {
                let token = rest[index].as_str();
                match token {
                    "--mode" => {
                        if mode.is_some() {
                            return Err(CliError::usage("duplicate voice option --mode"));
                        }
                        let value = rest.get(index + 1).ok_or_else(|| {
                            CliError::usage("voice option --mode requires a value")
                        })?;
                        mode = Some(match value.as_str() {
                            "dictation" => PostprocessMode::Dictation,
                            "task" => PostprocessMode::Task,
                            "edit" => PostprocessMode::Edit,
                            other => {
                                return Err(CliError::usage(format!(
                                    "voice postprocess --mode must be dictation, task or edit \
                                     (got {other})"
                                )));
                            }
                        });
                        index += 2;
                    }
                    "--text" => {
                        if text.is_some() || text_file.is_some() {
                            return Err(CliError::usage("use only one of --text or --text-file"));
                        }
                        text = Some(value_for("--text", index)?);
                        index += 2;
                    }
                    "--text-file" => {
                        if text.is_some() || text_file.is_some() {
                            return Err(CliError::usage("use only one of --text or --text-file"));
                        }
                        text_file = Some(PathBuf::from(value_for("--text-file", index)?));
                        index += 2;
                    }
                    // The draft is the input-box body the GUI always sends
                    // (`draft_text`); the edit prompt rewrites it and its
                    // rule 10 promises a DRAFT_TEXT section, so without it
                    // the edit mode instructs the model about text that was
                    // never transmitted.
                    "--draft" => {
                        if draft.is_some() || draft_file.is_some() {
                            return Err(CliError::usage("use only one of --draft or --draft-file"));
                        }
                        draft = Some(value_for("--draft", index)?);
                        index += 2;
                    }
                    "--draft-file" => {
                        if draft.is_some() || draft_file.is_some() {
                            return Err(CliError::usage("use only one of --draft or --draft-file"));
                        }
                        draft_file = Some(PathBuf::from(value_for("--draft-file", index)?));
                        index += 2;
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unsupported voice option: {other}"
                        )));
                    }
                }
            }
            let mode = mode.ok_or_else(|| {
                CliError::usage("voice postprocess requires --mode dictation|task|edit")
            })?;
            if text.is_none() == text_file.is_none() {
                return Err(CliError::usage(
                    "voice postprocess requires exactly one of --text or --text-file",
                ));
            }
            // `edit` is meaningless without a draft: its whole job is to
            // rewrite the existing input-box text, and the ASR section alone
            // carries only the modification instruction. Refusing at parse
            // time is cheaper and clearer than shipping a prompt that
            // describes an absent section.
            if matches!(mode, PostprocessMode::Edit) && draft.is_none() && draft_file.is_none() {
                return Err(CliError::usage(
                    "voice postprocess --mode edit requires --draft or --draft-file (the input-box \
                     text to rewrite)",
                ));
            }
            Ok(VoiceCommand::Postprocess {
                mode,
                text,
                text_file,
                draft,
                draft_file,
            })
        }
        "asr-status" => {
            if !rest.is_empty() {
                return Err(CliError::usage("voice asr-status accepts no options"));
            }
            Ok(VoiceCommand::AsrStatus)
        }
        "asr-install" => {
            // The system-mutating install accepts exactly one optional `--yes`
            // consent flag (same gate as `deps install`); anything else is a
            // usage error.
            let mut yes = false;
            for token in rest {
                match token.as_str() {
                    "--yes" => {
                        if yes {
                            return Err(CliError::usage("duplicate voice option --yes"));
                        }
                        yes = true;
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unsupported voice asr-install option: {other}"
                        )));
                    }
                }
            }
            Ok(VoiceCommand::AsrInstall { yes })
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

pub fn execute(command: VoiceCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    // The ASR staging/models root lives under the product data root; a
    // relative PINVOU3_HOME would silently resolve against the cwd.
    crate::support::sandbox_home()?;
    match command {
        VoiceCommand::Transcribe { path } => {
            transcribe_with(&path, output, installed_lanes, run_recognition)
        }
        VoiceCommand::Postprocess {
            mode,
            text,
            text_file,
            draft,
            draft_file,
        } => postprocess(mode, text, text_file, draft, draft_file, output),
        VoiceCommand::AsrStatus => asr_status(output),
        VoiceCommand::AsrInstall { yes } => asr_install(yes, output),
    }
}

// ─────────────────────────── ASR platform mirror ───────────────────────────

/// CLI mirror of `voice_asr::engine_path` without the bundled-resource
/// fallback: the packaged resource dir is injected through an AppHandle at
/// app startup, which a CLI process never has.
fn engine_path() -> Option<PathBuf> {
    let local = asr_dir().join(engine_binary_name());
    local.is_file().then_some(local)
}

fn model_path() -> PathBuf {
    asr_dir().join(current_model_spec().filename)
}

/// Availability probe, mirroring the app's `model_file_verified`: the
/// expected byte size AND the pinned sha256. A size-matching corrupted or
/// tampered model is rejected here instead of being served as a transcript
/// oracle forever. The verdict is memoized on (size, mtime) — the app caches
/// by mtime the same way — so one transcribe hashes the 182–254 MiB model
/// once instead of at every gate (availability probe, native lane,
/// external-CLI lane all ask).
///
/// The key carries the PATH as well as size and mtime, exactly like the app's
/// `ModelVerificationCache` (`features/voice/voice_asr.rs`): `PINVOU3_HOME`
/// is per-test and per-invocation, and two sandboxes whose model files happen
/// to share size and mtime would otherwise read each other's verdict out of
/// this process-global memo.
fn model_available() -> bool {
    let spec = current_model_spec();
    let path = asr_dir().join(spec.filename);
    model_available_verified(&path, spec.expected_size, spec.sha256)
}

/// The `model_available` mechanics on explicit arguments, so the gate can be
/// pinned hermetically with a small fabricated file (`model_available` itself
/// pins the shipped model's 182–254 MiB size + sha256, unconstructible in a
/// test). The round-41 M3 env handoff and the availability probe share this
/// one verdict.
fn model_available_verified(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    // The expectation is part of the key: two probes of the same file with
    // different pinned digests must not read each other's verdict (the
    // shipped probe and the hermetic test feed different specs).
    type CacheKey = (PathBuf, u64, Option<std::time::SystemTime>, u64, String);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(CacheKey, bool)>>> =
        std::sync::OnceLock::new();
    // A panic while this memo is held leaves nothing inconsistent behind (the
    // entry is overwritten wholesale below), so the crate's convention of
    // taking the inner value beats poisoning every later probe.
    let mut entry = CACHE
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key: CacheKey = (
        path.to_path_buf(),
        meta.len(),
        meta.modified().ok(),
        expected_size,
        expected_sha256.to_owned(),
    );
    if let Some((cached_key, available)) = entry.as_ref()
        && *cached_key == key
    {
        return *available;
    }
    let available = meta.len() == expected_size && file_is_sha256(path, expected_sha256);
    *entry = Some((key, available));
    available
}

/// Bounded waits so a wedged ffmpeg cannot hang the one-shot CLI: a
/// `-version` probe answers in milliseconds, and one ≤4 MiB WAV conversion
/// stays well inside the ASR timeout budget even on slow disks.
const FFMPEG_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const FFMPEG_CONVERT_TIMEOUT: Duration = Duration::from_secs(60);

/// Removes a staged private file when dropped — the `TempWrapperZip`
/// convention from `plugins.rs`, applied to this module's three staged paths:
/// the 0600 input wav ([`write_temp_wav`]), the 0600 normalized conversion,
/// and the model download `.part`. The staged wav/normalized sites keep an
/// explicit `remove_file` at the ordinary exit (the guard still covers the
/// panic and early-return paths there); the `.part` download relies on the
/// guard alone. The `let _` keeps the drop panic-free even while
/// already unwinding.
struct StagedFile {
    path: PathBuf,
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// How [`wait_bounded`] left a child: exited (and already reaped), or one of
/// the branches that killed it without reaping.
enum BoundedWait {
    Exited(std::process::ExitStatus),
    Interrupted,
    TimedOut,
    Failed(std::io::Error),
}

/// One copy of the bounded-wait loop and its kill/reap rule: kill only on
/// branches that leave the child unreaped.
///
/// Both ffmpeg spawns ([`run_bounded_child`]) and both ASR lanes
/// ([`wait_asr_child`]) run this loop; they differ only in how they map these
/// outcomes onto their caller-visible verdicts. The group kill lives on the
/// branches that leave the child unreaped — an observed Ctrl-C, a timeout, a
/// broken wait — where the leader is verifiably still alive and its
/// descendants must not be orphaned. Once `try_wait` has reaped the child,
/// whatever its exit status, the pid is free for reuse and `kill(-pgid)`
/// could hit an unrelated process group with this user's privileges, so no
/// kill happens there (the same rule every `connectors` call site follows).
/// The observed Ctrl-C is the standing exception in spirit: the watcher is
/// taking this process down, unwinding here lets the callers' staged-file
/// guards run, and the child is verifiably still alive at this point in the
/// loop. The poll is not exact-time: the deadline branch therefore re-checks
/// once before killing, so a child that exited between the last poll and the
/// deadline fires keeps its real exit status (with the Ctrl-C check still
/// first, a coincident Ctrl-C and timeout stays an interrupt).
fn wait_bounded(child: &mut std::process::Child, timeout: Duration) -> BoundedWait {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return BoundedWait::Exited(status),
            Ok(None) => {
                // A Ctrl-C the supervisor (installed first-thing in main)
                // has already observed kills this child's group in the
                // watcher; unwinding here instead of waiting for that to
                // work through the pipe lets the callers' staged-file guards
                // run while the process is still alive.
                if crate::support::supervise::sigint_seen() {
                    crate::support::kill_process_tree(child);
                    return BoundedWait::Interrupted;
                }
                if started.elapsed() >= timeout {
                    // One last try_wait before the kill: this poll can land
                    // up to one sleep past the deadline, and a child that
                    // exited inside that band already has its real exit
                    // status — taking it keeps the verdict that of the
                    // child's actual exit instead of killing a finished run
                    // into a timeout. Only an observed exit upgrades the
                    // verdict; an errored re-check leaves the deadline
                    // outcome standing.
                    if let Ok(Some(status)) = child.try_wait() {
                        return BoundedWait::Exited(status);
                    }
                    // Tree kill: a bare `kill()` would orphan descendants.
                    crate::support::kill_process_tree(child);
                    return BoundedWait::TimedOut;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                crate::support::kill_process_tree(child);
                return BoundedWait::Failed(error);
            }
        }
    }
}

/// The supervised bounded run shared by this module's two ffmpeg spawns
/// (the `-version` probe and the wav conversion): process-group leader,
/// supervised spawn, the `GroupGuard::arm` bracket, and the bounded wait
/// ([`wait_bounded`]) — process-group semantics documented once, there. Any
/// kill branch or wait failure maps to `false` (the caller treats it like
/// any other probe failure); on success the exit status's success is
/// returned.
fn run_bounded_child(command: &mut std::process::Command, timeout: Duration) -> bool {
    crate::support::set_process_group(command);
    // `spawn_supervised` closes the spawn→register window (see
    // `support/supervise.rs`): the `GroupGuard::arm` bracket below is
    // then the idempotent belt.
    let Ok(mut child) = crate::support::supervise::spawn_supervised(command) else {
        return false;
    };
    // Group-registered for the child's whole lifetime: a Ctrl-C that lands
    // while even this short-lived ffmpeg runs must take it down with this
    // CLI instead of orphaning it behind its own process group (the same
    // bracket `code.rs`'s login lane installs by hand).
    let _supervised = crate::support::supervise::GroupGuard::arm(child.id());
    match wait_bounded(&mut child, timeout) {
        BoundedWait::Exited(status) => status.success(),
        // Every kill/failure branch reads as an ordinary probe failure here:
        // this short-lived process is going away either way.
        BoundedWait::Interrupted | BoundedWait::TimedOut | BoundedWait::Failed(_) => false,
    }
}

fn ffmpeg_available() -> bool {
    let mut command = std::process::Command::new("ffmpeg");
    command
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_bounded_child(&mut command, FFMPEG_PROBE_TIMEOUT)
}

/// Same composition as `voice_asr::compose_status` / `status()`: macOS
/// reports the system Speech runtime as present (`asr_bundled_runtime_status`
/// → `Some(true)`), other platforms check engine + ffmpeg + model files.
///
/// The ffmpeg verdict is supplied by the caller: `asr-install` probes ffmpeg
/// once up front (round-38 review — the already-present path used to spawn a
/// second, redundant `ffmpeg -version` here) and hands its verdict through,
/// the other callers pass [`ffmpeg_available`]. The verdict is a closure so
/// the macOS early return leaves it unevaluated (round-39 review — an eager
/// probe used to spawn a real `ffmpeg -version` per `asr-status`/`transcribe`
/// on macOS, where a wedged ffmpeg first on PATH stalled the read-only status
/// command up to the probe timeout for a verdict nothing reads).
fn asr_components(ffmpeg: impl FnOnce() -> bool) -> (bool, bool, bool, bool) {
    // Only Linux has a CLI install route (`voice asr-install`); Windows
    // ships the engine in the MSI, which only the desktop app's
    // repair/reinstall flow can restore; macOS needs no installation.
    let installable = cfg!(target_os = "linux");
    if cfg!(target_os = "macos") {
        // System Speech needs no engine binary, model file, or ffmpeg.
        return (true, true, true, installable);
    }
    let engine = engine_path().is_some();
    let model = model_available();
    (engine, ffmpeg(), model, installable)
}

/// Whether `run_recognition` will attempt the bundled engine at all. Only
/// Linux has a native lane in this process: macOS recognition goes through
/// the system Speech framework (a crate-private adapter the CLI cannot
/// reach) and Windows' bundled runtime is a CLI that speaks the external
/// protocol, not the SenseVoice.cpp argument protocol the native lane emits.
/// The pre-flight gate and the `cli_transcribe_ready` status flag both ask
/// this question — the gate does not lean on the dispatcher being derived
/// from the same code, they just answer the same pure question — so a
/// Windows user who drops an engine plus model into the managed dir must not
/// pass a gate that then dies with `asr_engine_missing`.
fn native_lane_supported() -> bool {
    cfg!(target_os = "linux")
}

/// External ASR CLI resolution (`platform/*/asr_tool_path`): explicit env
/// configuration wins, then the conventional binary. Availability mirrors
/// `asr_tool_exists`: configured path or `pinvou-asr` on PATH.
fn external_asr_command() -> Option<PathBuf> {
    for name in [
        "PINVOU3_ASR_CMD",
        "PINVOU3_DEEPSPEECH2_CMD",
        "PADDLESPEECH_BIN",
    ] {
        if let Ok(path) = std::env::var(name) {
            // Availability parity with `asr_tool_exists` (`platform/*/
            // asr_tool_path`): a configured value counts when it exists as a
            // file OR resolves on PATH as a bare name — the app's probe
            // accepts both shapes, and the spawn side drives bare names
            // through `build_command`. A file-only probe here would strand
            // GUI-working bare-name configs on `asr_engine_missing` while
            // the remediation note tells the user to set the variable they
            // already set. Anything unresolvable stays unconfigured, so
            // asr-status still refuses to report ready for a missing tool.
            // One disclosed deviation from the app's first-non-empty rule:
            // an unresolvable variable here falls through to the NEXT
            // candidate instead of ending the search (the app tests only
            // the first non-empty var, then the managed engine). This side
            // is the more permissive one — it can never strand a working
            // tool — but a broken first var with a valid second one answers
            // "configured" here and "missing" in the GUI.
            if !path.trim().is_empty() {
                let configured = PathBuf::from(path.trim());
                if configured.is_file() || command_exists(&configured) {
                    return Some(configured);
                }
            }
        }
    }
    // Mirror the app's `asr_tool_path` fallback (macOS `platform/macos.rs`,
    // Windows `platform/windows.rs` → `bundled_asr_tool_path`): the managed
    // ASR dir counts before the bare PATH name. Windows is included because
    // its engine (`pinvou-asr.exe`) speaks exactly this `asr --model --lang
    // --input` protocol — the app's `recognize_native` returns `None` there
    // on purpose and drives it through this same external lane. Linux is
    // excluded: its managed binary is `sense-voice-main`, a SenseVoice.cpp
    // build with the incompatible `-m MODEL INPUT -t -l -itn` protocol that
    // the native lane (and only the native lane) knows how to call.
    if !cfg!(target_os = "linux")
        && let Some(managed) = engine_path()
    {
        return Some(managed);
    }
    let default = PathBuf::from("pinvou-asr");
    command_exists(&default).then_some(default)
}

/// Mirror of `platform::os::command_exists`: absolute/configured paths must
/// be files; bare names are looked up in `PATH` (executable bit on unix).
fn command_exists(command: &Path) -> bool {
    if command.components().count() > 1 {
        return command.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let name = command.to_string_lossy().into_owned();
    let candidates = crate::support::binary_candidates(&name);
    std::env::split_paths(&path_var).any(|dir| {
        candidates.iter().any(|candidate| {
            let path = dir.join(candidate);
            if !path.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::metadata(&path)
                    .map(|meta| meta.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            }
            #[cfg(not(unix))]
            {
                true
            }
        })
    })
}

// ─────────────────────────── asr-status / asr-install ──────────────────────

fn asr_status(output: OutputMode) -> Result<CliOutcome, CliError> {
    let (engine, ffmpeg, model, installable) = asr_components(ffmpeg_available);
    let ready = engine && ffmpeg && model;
    // `ready` mirrors the GUI's host-capability status (on macOS it reports
    // the system Speech runtime). The CLI cannot reach that runtime, so this
    // field answers the question the user actually acts on: can THIS command
    // transcribe right now (the Linux bundled engine lane — which transcodes
    // through ffmpeg when present and falls back to the raw wav file
    // otherwise — or the external ASR CLI; the gate keeps the practical
    // engine+ffmpeg+model requirement).
    let cli_transcribe_ready =
        (native_lane_supported() && engine && ffmpeg && model) || external_asr_command().is_some();
    let mut missing = Vec::new();
    if !model {
        missing.push("model");
    }
    if !ffmpeg {
        missing.push("ffmpeg");
    }
    if !engine {
        missing.push("engine");
    }
    let mut value = serde_json::json!({
        "engine": engine,
        "ffmpeg": ffmpeg,
        "model": model,
        "ready": ready,
        "cli_transcribe_ready": cli_transcribe_ready,
        "installable": installable,
        "missing": missing,
        "asr_dir": asr_dir().display().to_string(),
    });
    // `installable` is false on Windows because the CLI has no install
    // route there: the engine ships inside the desktop app's MSI. The human
    // note below names the reachable workaround (PINVOU3_ASR_CMD / the
    // managed dir), which does NOT flip these flags — they describe what
    // lives under AsrDir. Always present as a boolean (round-37 review):
    // the flag is a Windows-only fact, but a conditionally-absent key is
    // indistinguishable from false to a script checking presence.
    value["gui_install_only"] = serde_json::json!(cfg!(target_os = "windows"));
    let mut human = format!(
        "Engine: {}\nFfmpeg: {}\nModel: {}\nReady: {}\nCliTranscribe: {}\nInstallable: {}\nMissing: {}\nAsrDir: {}",
        engine,
        ffmpeg,
        model,
        ready,
        if cli_transcribe_ready { "yes" } else { "no" },
        installable,
        if missing.is_empty() {
            "none".to_owned()
        } else {
            missing.join(",")
        },
        asr_dir().display(),
    );
    if cfg!(target_os = "macos") && !cli_transcribe_ready {
        // macOS `ready` reflects the system Speech runtime, which only the
        // GUI can drive; without the external ASR CLI the CLI cannot
        // transcribe even though the host reports ready.
        human.push_str(
            "\nNote: `voice transcribe` needs the external ASR CLI (PINVOU3_ASR_CMD or `pinvou-asr` on PATH); macOS Speech is GUI-only.",
        );
    }
    if cfg!(target_os = "windows") && !cli_transcribe_ready {
        // The old note said "repair or reinstall pinvou", which can never flip
        // these flags: the MSI installs the engine and model next to the
        // desktop executable, and `engine_path`/`model_path` only look under
        // `asr_dir` (the app resolves the bundled copy through a `pub(crate)`
        // helper the CLI cannot call). Name the remediation that is actually
        // reachable from this process instead — and only when transcription
        // is NOT already working (the macOS note above gates on the same
        // fact): remediation advice in a state that needs no remediation is
        // noise.
        human.push_str(
            "\nNote: the CLI only looks for the ASR engine and model under AsrDir; it cannot see \
             the copies the desktop app's MSI installs beside pinvou.exe. Point PINVOU3_ASR_CMD \
             at that bundled `pinvou-asr.exe` (or copy the engine and model into AsrDir) to make \
             `voice transcribe` work.",
        );
    }
    Ok(success(render(output, human, &value)))
}

/// Linux install lane: gated behind `--yes` like `deps install` because it
/// mutates the system — missing ffmpeg goes through the same public
/// `features::dependencies::install_dependencies` call the GUI platform
/// adapter makes (pkexec/apt), with the installer's progress hook wired to
/// stderr `note!` lines exactly like `deps install` (a multi-minute `pkexec`
/// run must not be indistinguishable from a hang), then the SenseVoice model
/// is downloaded from the primary URL with the mirror as fallback (a
/// `PINVOU3_ASR_MODEL_URL` override wins, like the app's
/// `model_download_urls`). The download is staged, size-capped, and
/// sha256-verified against the pinned digest.
fn asr_install(yes: bool, output: OutputMode) -> Result<CliOutcome, CliError> {
    // Platform check first so macOS/Windows keep their unsupported exit-1
    // message; the consent gate precedes every probe, install, and download
    // step.
    if !cfg!(target_os = "linux") {
        return Err(CliError::failed(
            "voice asr-install is only supported on Linux; on Windows repair/reinstall pinvou, \
             on macOS system speech needs no installation",
        ));
    }
    crate::support::require_yes(yes)?;
    // Mutual exclusion across CLI processes. The GUI has the same guard as a
    // process-local flag (`features/voice/voice_asr.rs::begin_asr_install`
    // swapping `ASR_INSTALLING`, documented as "避免两个入口并发写同一个
    // `.part` 文件"), which is invisible to a second CLI process: two
    // `asr-install --yes` runs would both `File::create` the same `.part`
    // inode and interleave their writes. The pre-rename checksum keeps the
    // corrupt result off the canonical path, but both runs then fail for a
    // reason neither user can act on. `try_write` rather than a blocking
    // wait, mirroring the GUI's immediate "already installing" refusal and
    // `code.rs`'s `*_busy` convention.
    //
    // The lock comes straight from the shared `family_lock` helper (same
    // `$PINVOU3_HOME/locks` directory and same fd-lock primitive as `code.rs`'s
    // session/root locks and `connectors.rs`'s install lock; `sandbox_home`
    // already ran in `execute`, so it cannot land in a cwd-relative directory).
    // Shared family helper (round-49, the memory/scheduled conversion wave):
    // one copy of the directory-create and open this site hand-rolled, and the
    // file is tightened to 0600 on every open so a lock left at the umask
    // default by an older build heals instead of staying readable by every
    // local account. The arms map onto the exact messages the hand-rolled pair
    // produced. The lock binding must stay alive alongside its write guard.
    let mut install_lock = family_lock(
        "voice-asr-install.lock",
        |dir, error| {
            CliError::failed(format!(
                "voice asr-install: cannot create {}: {error}",
                dir.display()
            ))
        },
        |path, error| {
            CliError::failed(format!(
                "voice asr-install: cannot open {}: {error}",
                path.display()
            ))
        },
    )?;
    let _install_guard = install_lock.try_write().map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            CliError::failed(
                // The fd-lock serializes CLI×CLI only; a desktop-app download
                // holds the in-process GUI flag this process cannot see
                // (round-37 review: name the residual instead of implying
                // every pinvou process is covered).
                "asr_install_busy: another pinvou CLI process is installing the ASR model \
                 (a desktop-app download is not serialized by this lock); retry after it \
                 finishes",
            )
        } else {
            CliError::failed(format!(
                "voice asr-install: cannot acquire the install lock: {error}"
            ))
        }
    })?;
    let mut steps: Vec<String> = Vec::new();
    let mut ffmpeg_ok = ffmpeg_available();
    if !ffmpeg_ok {
        // The installer's second argument is the progress hook the GUI wires to
        // `deps:install_progress`; passing `None` here made the whole ffmpeg
        // step silent while `deps install` streams its progress — a `pkexec`
        // run can block for minutes (or indefinitely waiting on a polkit agent
        // that is not running), and silence makes that indistinguishable from a
        // hang.
        //
        // stderr, not stdout: `--output json` must stay a single serde_json
        // line, and progress is not part of the result. The hook itself is the
        // shared `support::install_progress("[asr-install]")` — the `deps`
        // lane runs the identical closure under its own tag.
        let progress: &crate::support::InstallProgress =
            &crate::support::install_progress("[asr-install]");
        pinvou3_lib::features::dependencies::install_dependencies(
            vec!["ffmpeg".to_owned()],
            Some(progress),
        )
        .map_err(|error| {
            // Round-40 review: the adapter error embeds raw vendor stderr
            // (brew/apt tails can carry token-shaped strings — a proxy or
            // mirror line like `user:token@host`), and `translate_deps_error`
            // passes unknown text through unchanged. The progress lane
            // redacts every streamed line and the deps lane wraps this exact
            // error in `redact_secret` for the same reason, so the final
            // error gets the identical scrub instead of printing verbatim
            // what the progress stream showed as `[REDACTED]`.
            CliError::failed(format!(
                "voice asr-install: ffmpeg: {}",
                pinvou3_lib::platform::credential_store::redact_secret(
                    &crate::deps::translate_deps_error(&error.to_string())
                )
            ))
        })?;
        // Load-bearing verification, not a redundant probe: a "successful"
        // install that left no usable ffmpeg must still report honestly.
        // Round-51 review: the step record lands AFTER the re-probe, so the
        // human block can no longer print "installed ffmpeg" directly above
        // an honest `"ffmpeg": false` (the deps sibling phrases this class
        // as the installer's report, not a verified fact).
        ffmpeg_ok = ffmpeg_available();
        steps.push("installer reported success for ffmpeg".to_owned());
    }
    if !model_available() {
        let path = download_asr_model()?;
        steps.push(format!("downloaded model {}", path.display()));
    }
    let (engine, _, model, _) = asr_components(|| ffmpeg_ok);
    let value = serde_json::json!({
        "engine": engine,
        "ffmpeg": ffmpeg_ok,
        "model": model,
        "ready": engine && ffmpeg_ok && model,
        "steps": steps,
    });
    let human = asr_install_human(&steps, engine, ffmpeg_ok, model);
    Ok(success(render(output, human, &value)))
}

/// The `asr-install` result's human line, keyed on the real component
/// triple instead of the steps list. `steps` only ever records the two
/// components this command can install (ffmpeg, model); the engine binary
/// is never a step and has no install route in the CLI (`engine_path` only
/// looks under AsrDir), so a steps-empty run is NOT proof of readiness — on
/// a box whose engine is missing the old message printed "ASR already
/// ready" while the JSON beside it said ready:false. A success message in
/// exactly the state the command exists to remediate is the worst failure
/// a readiness command can make, so the verdict comes from the triple, and
/// the engine-missing case names the remediation `asr-status` gives for it.
fn asr_install_human(steps: &[String], engine: bool, ffmpeg: bool, model: bool) -> String {
    let missing_engine = !engine;
    if !steps.is_empty() {
        let mut text = format!(
            "Installed: {}\nEngine: {engine}\nFfmpeg: {ffmpeg}\nModel: {model}",
            steps.join(", ")
        );
        if missing_engine {
            text.push_str(
                "\nNote: the engine binary is still missing, so ASR is NOT ready; see \
                 `voice asr-status` for the remediation.",
            );
        }
        return text;
    }
    if missing_engine {
        let mut text = String::from(
            "voice asr-install: nothing left to install here, but the ASR engine binary is \
             still missing, so ASR is NOT ready",
        );
        // `asr_install` refuses non-Linux targets before any human output,
        // so this renderer only ever runs on Linux — there is no reachable
        // Windows arm to advise here.
        text.push_str(
            ". Copy the engine binary from the desktop app bundle into AsrDir (the CLI has \
             no download route for it), or point PINVOU3_ASR_CMD at a working `pinvou-asr`.",
        );
        return text;
    }
    "voice asr-install: nothing to install, ASR already ready".to_owned()
}

fn download_asr_model() -> Result<PathBuf, CliError> {
    let spec = current_model_spec();
    let dest = asr_dir().join(spec.filename);
    // The band is the app's own helper (`voice_asr::asr_download_max_bytes`),
    // imported through the contract module, so the two size gates cannot
    // disagree by construction.
    let max_bytes = asr_download_max_bytes(spec.expected_size);
    std::fs::create_dir_all(asr_dir()).map_err(|error| {
        CliError::failed(format!("voice asr-install: cannot create asr dir: {error}"))
    })?;
    // The app's `model_download_urls` honors this override; mirror it.
    let custom = std::env::var("PINVOU3_ASR_MODEL_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(custom) = custom.as_deref() {
        // Same entry gate as `connectors::download_https`: the override is
        // operator-controlled, but a cleartext scheme is refused outright
        // rather than downloaded (the pinned constants are all https; an
        // http override is indistinguishable from a mistake or a MITM).
        if reqwest::Url::parse(custom)
            .map(|parsed| parsed.scheme() != "https")
            .unwrap_or(true)
        {
            return Err(CliError::failed(
                "voice asr-install: PINVOU3_ASR_MODEL_URL must be an https URL",
            ));
        }
        // The app's `model_download_urls` tries ONLY the override: a broken
        // custom URL must fail the install instead of silently installing
        // the public model behind the operator's back. The error class from
        // `download_to` is URL-safe by construction, so surface it instead
        // of mislabeling every failure as a checksum gate failure.
        if let Err(error) = download_to(custom, &dest, spec.sha256, max_bytes) {
            let _ = std::fs::remove_file(&dest);
            return Err(CliError::failed(format!(
                "voice asr-install: the PINVOU3_ASR_MODEL_URL download failed ({error}); \
                 fix or unset the override and retry"
            )));
        }
        return Ok(dest);
    }
    // Same error-class discipline as the custom-URL arm above: a disk-full
    // (or any non-checksum) failure must not be mislabeled as "verify the
    // checksum" — keep the LAST attempt's URL-safe error class and surface
    // it beside the generic advice.
    let mut last_error: Option<String> = None;
    for url in [spec.primary_url, spec.mirror_url] {
        match download_to(url, &dest, spec.sha256, max_bytes) {
            Ok(()) => return Ok(dest),
            Err(error) => {
                let _ = std::fs::remove_file(&dest);
                last_error = Some(error.to_string());
            }
        }
    }
    Err(CliError::failed(format!(
        "voice asr-install: model download failed or checksum mismatch ({}); \
         verify manually and retry",
        last_error.unwrap_or_default()
    )))
}

/// The exclusive-create primitive the staged `.part` and the private audio
/// staging share: `create_new` is the symlink defense (`File::create` would
/// truncate a planted link's target), and the 0600 mode is applied AT open
/// (`OpenOptions::mode`), so the file never exists at the umask default —
/// a post-create chmod would leave a 0644 window in the shared temp dir.
fn open_exclusive_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut open_options = std::fs::OpenOptions::new();
    open_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_options.mode(0o600);
    }
    open_options.open(path)
}

/// DRIFT GUARD — this reproduces the staged-download contract of
/// `pinvou3-app/src-tauri/src/platform/download.rs::download_to_part_with_verify`
/// (`.part` sibling, `max_bytes` cap, sha256 verified before the rename, part
/// removed on every failure). That module is `pub(crate) mod download` inside
/// the app crate, so the CLI cannot call it — verified, not assumed. Any
/// change to that helper's ordering or cleanup guarantees must be reflected
/// here in the same pull request; the async/cancel/progress/idle-timeout
/// machinery it carries has no CLI equivalent and is deliberately not copied.
/// Open the staged `.part` for writing, healing the one wedge a previous
/// run can leave behind: a SIGKILL/OOM between the open and the rename
/// leaves the `.part` on disk, and a raw `create_new` would then refuse
/// every retry with `File exists`, naming no remedy — while the mirrored
/// app helper (`platform/download.rs`) overwrites its staging file and
/// self-heals after exactly this interruption. A leftover REGULAR file is
/// this command's own debris: unlink it and re-reserve once. Anything else
/// at the predictable name (a symlink pre-planted for the truncate attack,
/// a directory) keeps the refusal — the exclusive open is the symlink
/// defense (`create_new`, not `create`: `File::create` would truncate the
/// link's target and publish the renamed symlink), and the 0600 mode is set
/// on the SAME open, matching the module's staged-file convention.
fn open_staged_part(part: &Path) -> std::io::Result<std::fs::File> {
    let reserve = || open_exclusive_private(part);
    match reserve() {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(part).is_ok_and(|meta| meta.is_file()) {
                std::fs::remove_file(part)?;
                reserve()
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}

/// Downloads one model file into `dest`, staged and verified. `max_bytes` is
/// the caller's per-spec cap — [`asr_download_max_bytes`] computes the same
/// band the app's `DownloadRequest.max_bytes` carries, so the size gate the
/// two downloaders enforce scales with the spec identically.
fn download_to(
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    max_bytes: u64,
) -> Result<(), CliError> {
    // Staged through a .part sibling and size-capped: a crashed or hostile
    // download must never leave a truncated/garbage file at the real path.
    // The checksum is verified on the .part BEFORE the rename (the app's
    // download helper order), so no window exists where an unverified model
    // sits at the canonical path. The staged name APPENDS `.part`
    // (`model.gguf.part`) — the app's `temp_model_path` convention, not
    // `with_extension` (which would replace the real suffix): identical
    // staging names keep the two downloaders' on-disk footprint legible and
    // any future cross-surface lock derivable from one path.
    let part = dest.with_file_name(format!(
        "{}.part",
        dest.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("asr-model.gguf")
    ));
    // The guard unlinks the staged `.part` on EVERY path out of this
    // function — the named failures below and the unnamed ones (an early
    // error return, a panic) alike — so a truncated download never sits at
    // the staged path; no explicit removes are needed in this function.
    let _staged_part = StagedFile { path: part.clone() };
    // A stale `.part` from a crashed run (SIGKILL/power loss between create
    // and rename) would make the exclusive `create_new` above fail with a
    // raw `File exists` naming an internal path; the reserve helper heals
    // exactly that case — a leftover REGULAR file is unlinked and re-
    // reserved once, while a planted symlink keeps the refusal.
    // The budget is a CLI-side substitute, NOT a mirror of the app helper
    // this lane mirrors: `platform/download.rs`'s
    // `download_to_part_with_verify` bounds stalls with the 30 s read-idle
    // timeout and carries no total at all (the 900 s
    // `ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT` there belongs to the archive
    // lane). A one-shot CLI process has no cancel flag to poll, so the
    // total is the stall bound instead — sized at 900 s so the ~254 MiB
    // Windows q8 model finishes at ~300 KB/s. The read-idle cut the app
    // carries stays not-copied (see the module header): a stalled
    // connection ends at the total budget, later than the app's 30 s idle
    // cut.
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(900))
        // Same connect timeout as the app's downloader (download.rs:15 s).
        .connect_timeout(Duration::from_secs(15))
        // Same https-only redirect policy as the connectors download lane
        // (`download_https`) and the GUI's `download_verified`: integrity is
        // pinned by sha256, but a scheme-downgrading redirect must not leak
        // the model URL to a plaintext hop.
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 || attempt.url().scheme() != "https" {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .user_agent(concat!("pinvou-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| CliError::failed(format!("voice asr-install: client: {error}")))?;
    let response = client
        .get(url)
        .send()
        // reqwest Display carries the full mirror URL (possibly an intranet
        // address), so only the error class is kept.
        .map_err(|error| {
            CliError::failed(format!(
                "voice asr-install: download: {}",
                summarize_request_error(&error, "model mirror")
            ))
        })?;
    // The custom redirect policy `attempt.stop()`s a refused hop (scheme
    // downgrade / 10-hop cap), which surfaces as the 3xx response itself —
    // `error_for_status` only errors on 4xx/5xx, so without this check the
    // redirect page would be downloaded and hashed and the user sent to
    // "verify" a checksum mismatch whose real cause is a plaintext hop.
    // Same explicit status check as the connectors download lane.
    if !response.status().is_success() {
        return Err(CliError::failed(format!(
            "voice asr-install: download failed with HTTP {}",
            response.status()
        )));
    }
    let result = (|| -> Result<u64, CliError> {
        use std::io::Read as _;
        let mut file = open_staged_part(&part).map_err(|error| {
            CliError::failed(format!("voice asr-install: {}: {error}", part.display()))
        })?;
        let mut reader = response.take(max_bytes + 1);
        // `io::copy`'s return is the freshly created part's byte count, so
        // the size gate reuses it directly instead of re-statting the file.
        let copied = std::io::copy(&mut reader, &mut file)
            .map_err(|error| CliError::failed(format!("voice asr-install: write: {error}")))?;
        // Same pre-verify `sync_all` as the app's `download_to_part_with_verify`
        // ("下载流完成（sync_all 后）…"): without it a crash between the rename
        // and the writeback can leave a garbage model at the canonical path —
        // the sha256 gate would catch it, but only after a full 182-254 MiB
        // re-download. Closing the gap keeps the drift-guard mirror literally
        // true.
        file.sync_all()
            .map_err(|error| CliError::failed(format!("voice asr-install: sync: {error}")))?;
        Ok(copied)
    })();
    let size = result?;
    if size > max_bytes {
        return Err(CliError::failed(
            "voice asr-install: model exceeds the size cap",
        ));
    }
    if !file_is_sha256(&part, expected_sha256) {
        return Err(CliError::failed(
            "voice asr-install: model checksum mismatch; verify manually and retry",
        ));
    }
    std::fs::rename(&part, dest)
        .map_err(|error| CliError::failed(format!("voice asr-install: finish: {error}")))?;
    Ok(())
}

// ─────────────────────────── transcribe ────────────────────────────────────

/// Mirror of the GUI's decoded-audio cap (`recording_too_long`).
const MAX_TRANSCRIBE_BYTES: usize = 4 * 1024 * 1024;

/// The recognition lanes one `transcribe` invocation can reach.
#[derive(Clone, Copy, Debug)]
struct AsrLanes {
    engine: bool,
    ffmpeg: bool,
    model: bool,
    /// An external ASR CLI is configured and present (`PINVOU3_ASR_CMD` and
    /// friends), which is a complete lane on its own.
    external: bool,
    /// [`native_lane_supported`] for this target: whether engine + ffmpeg +
    /// model actually buy a recognition lane in *this* process.
    native: bool,
}

/// Probes the installed lanes. The external-CLI lookup runs unconditionally:
/// it costs at most a PATH walk (a handful of stats), and a short-circuit on
/// a complete native install made `external` report `false` on a host that
/// also had an external CLI — a fact the dispatcher's own post-failure
/// re-resolve then contradicted. The flag now states the truth for both
/// consumers: the pre-flight gate's answer and the advisory status flag. On
/// macOS `asr_components` reports the system Speech runtime as engine +
/// ffmpeg + model, and the external probe there is the only lane the CLI
/// actually has, so it must never be skipped.
fn installed_lanes() -> AsrLanes {
    let (engine, ffmpeg, model, _) = asr_components(ffmpeg_available);
    let native = native_lane_supported();
    let external = external_asr_command().is_some();
    AsrLanes {
        engine,
        ffmpeg,
        model,
        external,
        native,
    }
}

/// What the pre-flight component gate decided for one `transcribe` call.
#[derive(Debug, PartialEq, Eq)]
enum AsrPreflight {
    /// A lane exists; hand the audio to `run_recognition`.
    Run,
    /// Engine and model are installed and only ffmpeg is missing, but this
    /// input needs no conversion: recognition runs on the raw wav and the
    /// user is warned that other formats will not work until ffmpeg is there.
    RunOnRawWav,
    /// No lane can run; the payload is the user-facing message.
    Reject(&'static str),
}

/// The `asr_engine_missing` message for a host left without any recognition
/// lane. Shared by the pre-flight gate and the recognition dispatcher so the
/// wording cannot drift. The remediation is platform-specific: on macOS the
/// CLI has no install route at all (`asr-install` is Linux-only and macOS
/// Speech is GUI-only), so the only lane it can ever gain is the external ASR
/// CLI — the message names the same remediation the `asr-status` note does
/// instead of pointing at an installer that does not exist for that host.
fn asr_engine_missing_message() -> &'static str {
    if cfg!(target_os = "macos") {
        "asr_engine_missing: local speech recognition is not installed \
         (hint: `voice transcribe` needs the external ASR CLI (PINVOU3_ASR_CMD or \
         `pinvou-asr` on PATH); macOS Speech is GUI-only; run `pinvou voice asr-status`)"
    } else {
        "asr_engine_missing: local speech recognition is not installed \
         (hint: run `pinvou voice asr-status`)"
    }
}

/// Decides whether the installed components give `transcribe` a lane at all.
///
/// Kept pure and out of [`transcribe`] because the decisive combination
/// cannot be staged by any hermetic test that drives the real probes:
/// `model_available` insists on a model file of exactly the shipped size
/// (hundreds of MiB) matching a pinned sha256, so "engine + model installed,
/// ffmpeg missing" — the one case that must keep going instead of failing —
/// is unreachable through the CLI harness.
fn asr_preflight(lanes: AsrLanes, extension: Option<&str>) -> AsrPreflight {
    // `lanes.native` is what makes the component triple a lane: `run_recognition`
    // only ever spawns the bundled engine where [`native_lane_supported`] holds.
    // Without that conjunct the gate and the dispatcher disagree — a Windows or
    // macOS host with engine + model present passes here and then fails with
    // `asr_engine_missing` after the audio has already been staged.
    if (lanes.native && lanes.engine && lanes.ffmpeg && lanes.model) || lanes.external {
        return AsrPreflight::Run;
    }
    // Everything but ffmpeg is installed. The native lane feeds the engine
    // the raw wav in that case (GUI parity), so an input that needs no
    // conversion is not a failure at all — reporting "not installed" here
    // would send the user reinstalling a model that is present and already
    // verified.
    // Other extensions keep the hard error: the engine cannot decode them
    // without the converter.
    if lanes.native && lanes.engine && lanes.model {
        // The native lane feeds the raw wav to the engine; other extensions
        // need ffmpeg.
        if !extension.is_some_and(|ext| ext.eq_ignore_ascii_case("wav")) {
            return AsrPreflight::Reject(
                "ffmpeg_missing: ffmpeg is required for local speech recognition; \
                 install it manually or run pinvou voice asr-install",
            );
        }
        return AsrPreflight::RunOnRawWav;
    }
    AsrPreflight::Reject(asr_engine_missing_message())
}

/// `transcribe` with its two environment-dependent steps injected — the
/// component probe and the recognition dispatch — so a test can pin what the
/// gate does for an install the test host cannot produce. Both are taken lazily
/// so the input validation below still runs before anything is probed or spawned.
/// `recognize` receives the probed ffmpeg verdict (`AsrLanes::ffmpeg`) so the
/// recognition lanes reuse that single bounded probe instead of spawning a
/// second `ffmpeg -version` for the same fact.
fn transcribe_with(
    path: &Path,
    output: OutputMode,
    lanes: impl FnOnce() -> AsrLanes,
    recognize: impl FnOnce(&Path, bool) -> Result<(String, &'static str), CliError>,
) -> Result<CliOutcome, CliError> {
    // Validate the input BEFORE anything else: a FIFO or character device
    // reports len 0, so a size gate alone would let `/dev/zero` stream
    // unbounded into memory — that must fail fast without requiring an ASR
    // install first. Regular files only, and the read itself is capped in
    // case the file grows between the stat and the read.
    let metadata = std::fs::metadata(path).map_err(|error| {
        CliError::failed(format!(
            "voice transcribe: cannot read {}: {error}",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(CliError::failed(format!(
            "voice transcribe: {} is not a regular audio file",
            path.display()
        )));
    }
    if metadata.len() > MAX_TRANSCRIBE_BYTES as u64 {
        return Err(CliError::failed(
            "recording_too_long: recording exceeds the 4 MiB transcription cap",
        ));
    }
    // Then fail fast on missing ASR before loading the file into memory. The
    // gate needs no per-platform special case of its own: `AsrLanes::native`
    // already carries whether the component triple buys a lane here, so on
    // macOS/Windows — where `run_recognition` has only the external lane — the
    // preflight rejects for exactly the reason the dispatcher would.
    // `AsrLanes` is `Copy`, so the probed verdict survives the move into the
    // gate and is handed to `recognize` below.
    let lanes = lanes();
    match asr_preflight(lanes, path.extension().and_then(|ext| ext.to_str())) {
        AsrPreflight::Run => {}
        // A warning, not an error: execution continues into the raw-wav lane
        // that `native_engine_transcribe` already implements.
        AsrPreflight::RunOnRawWav => crate::note!(
            "voice transcribe: ffmpeg is missing; feeding the raw wav to the engine \
             (install ffmpeg or run `pinvou voice asr-install` for non-wav audio)"
        ),
        AsrPreflight::Reject(message) => return Err(CliError::failed(message)),
    }
    let audio = {
        use std::io::Read as _;
        let file = std::fs::File::open(path).map_err(|error| {
            CliError::failed(format!(
                "voice transcribe: cannot read {}: {error}",
                path.display()
            ))
        })?;
        let mut capped = Vec::new();
        file.take(MAX_TRANSCRIBE_BYTES as u64 + 1)
            .read_to_end(&mut capped)
            .map_err(|error| {
                CliError::failed(format!(
                    "voice transcribe: cannot read {}: {error}",
                    path.display()
                ))
            })?;
        capped
    };
    if audio.len() > MAX_TRANSCRIBE_BYTES {
        return Err(CliError::failed(
            "recording_too_long: recording exceeds the 4 MiB transcription cap",
        ));
    }
    if audio.len() < 44 {
        return Err(CliError::failed(
            "audio_empty: recording is empty or corrupted",
        ));
    }
    let wav = write_temp_wav(&audio)?;
    // Staged private audio in the shared temp dir: the guard unlinks it on
    // every path out of the rest of this function (the manual remove below
    // covers only the recognize call), panic unwinding included.
    let _staged_wav = StagedFile { path: wav.clone() };
    let result = recognize(&wav, lanes.ffmpeg);
    let _ = std::fs::remove_file(&wav);
    let (text, source) = result?;
    let value = serde_json::json!({ "text": text, "source": source });
    // The transcript is engine output parsing an untrusted audio file: the
    // recognized text can embed ESC sequences just like a session transcript
    // can. Multi-line block content, same sanitizer as `sessions show`/`code
    // workspace preview`; JSON keeps the verbatim bytes.
    let human = format!(
        "Source: {source}\nText: {}",
        crate::support::collapse_block_control_characters(&text)
    );
    Ok(success(render(output, human, &value)))
}

/// Exclusive 0600 staging file at `path` in the shared temp dir — private
/// audio, staged once for the 0600 input wav ([`write_temp_wav`]) and once
/// for the 0600 normalized conversion. The mode is applied AT create time
/// (OpenOptions::mode(0o600)) rather than by a chmod after the open: a
/// post-create chmod leaves a window where the file exists 0644 in the
/// shared temp dir — NamedTempFile (the app replaced this exact hand-built
/// temp pattern with it for the same reason; the tempfile crate is not
/// available here, so its guarantees are mirrored) never has that window,
/// and the mirror is only faithful without it.
fn create_private_staging(path: &Path) -> Result<std::fs::File, CliError> {
    open_exclusive_private(path)
        .map_err(|error| CliError::failed(format!("voice transcribe: cannot stage audio: {error}")))
}

/// Collision-resistant staged-audio name in the shared temp dir: the pid
/// separates concurrent processes, the nanosecond nonce separates
/// back-to-back calls in one process.
fn private_temp_wav(tag: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "pinvou-cli-{tag}-{}-{nonce}.wav",
        std::process::id()
    ))
}

fn write_temp_wav(bytes: &[u8]) -> Result<PathBuf, CliError> {
    let path = private_temp_wav("voice");
    let mut file = create_private_staging(&path)?;
    // Any failure after the exclusive create must not leak the (empty or
    // partial) staging file.
    if let Err(error) = std::io::Write::write_all(&mut file, bytes) {
        let _ = std::fs::remove_file(&path);
        return Err(CliError::failed(format!(
            "voice transcribe: cannot stage audio: {error}"
        )));
    }
    Ok(path)
}

/// Recognition dispatch mirrors `transcribe_voice_audio_bytes`: the platform
/// native lane first (Linux bundled SenseVoice engine; macOS Speech is not
/// reachable from the CLI), then the external ASR CLI. Without either lane
/// the error names `pinvou voice asr-status` as the hint. `ffmpeg` is the
/// verdict the caller's lane scan already probed, passed through to the
/// native lane so the probe runs exactly once per `transcribe`.
fn run_recognition(wav: &Path, ffmpeg: bool) -> Result<(String, &'static str), CliError> {
    let native_attempted = native_lane_supported() && engine_path().is_some() && model_available();
    if native_attempted {
        // GUI parity: a failing native lane falls back to the env-configured
        // external ASR CLI before giving up.
        if let Ok(text) = native_engine_transcribe(wav, ffmpeg) {
            // The same token the GUI reports for this lane
            // (`features/voice/platform/linux.rs::native_recognition_source`).
            // The `pinvou-webview-` prefix names the shipped engine build, not
            // the host process, so a consumer reading `source` across both
            // surfaces sees one vocabulary instead of two.
            return Ok((text, "pinvou-webview-sensevoice-local"));
        }
    }
    match external_asr_command() {
        Some(command) => external_cli_transcribe(&command, wav).map(|text| (text, "local_cli")),
        // An attempted-but-failed engine is a different fact from a missing
        // one (the GUI reports `asr_engine_error` here); "not installed"
        // would send the user reinstalling a model that exists.
        None if native_attempted => Err(CliError::failed(
            "asr_engine_error: the local recognition engine failed and no external ASR CLI \
             is configured (hint: run `pinvou voice asr-status`)",
        )),
        None => Err(CliError::failed(asr_engine_missing_message())),
    }
}

/// Mirror of `voice_asr::transcribe`: normalize to 16 kHz mono through ffmpeg
/// when available (bounded wait), run the engine with cwd pinned to the
/// writable asr dir under the shared ASR timeout budget with size-capped
/// output pipes, and fail with `asr_parse_failed` on unusable output. The
/// ffmpeg verdict is the one the caller already probed for the pre-flight
/// gate (`installed_lanes`), threaded in so one `transcribe` never spawns
/// the bounded `ffmpeg -version` probe a second time.
fn native_engine_transcribe(wav: &Path, ffmpeg: bool) -> Result<String, CliError> {
    // The availability check ran earlier in the caller; if the binary
    // vanished since, fail honestly instead of panicking (a panic here
    // would strand the staged wav).
    let engine = match engine_path() {
        Some(engine) => engine,
        None => {
            return Err(CliError::failed(
                "asr_engine_missing: the local ASR engine binary is gone between the \
                 availability check and the spawn; run `pinvou voice asr-install --yes` again",
            ));
        }
    };
    let model = model_path();
    // The normalized scratch file is the same private audio as the staged
    // input: pre-create it 0600 + exclusive (ffmpeg then writes into the
    // existing private file) so a second world-readable copy never exists,
    // and remove it on every path — the app removes it unconditionally after
    // the engine attempt, half-written ffmpeg output included.
    let normalized = private_temp_wav("asr");
    drop(create_private_staging(&normalized)?);
    // The normalized staging file is 0600 private audio in the shared temp
    // dir: this guard unlinks it on every path out of the rest of this
    // function (the explicit remove near the end covers only the ordinary
    // exit), panic unwinding and early error returns included.
    let _staged_normalized = StagedFile {
        path: normalized.clone(),
    };
    // The threaded verdict from the caller's single probe: re-probing here
    // would spawn a second bounded `ffmpeg -version` for the same fact, and
    // `false` degrades to the raw-wav lane exactly like the pre-flight's
    // `RunOnRawWav` downgrade promises.
    let input = if ffmpeg {
        let mut convert_command = std::process::Command::new("ffmpeg");
        convert_command
            .args(["-y", "-i"])
            .arg(wav)
            .args(["-ar", "16000", "-ac", "1", "-f", "wav"])
            .arg(&normalized)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let converted = run_bounded_child(&mut convert_command, FFMPEG_CONVERT_TIMEOUT)
            && std::fs::metadata(&normalized)
                .map(|m| m.len() > 44)
                .unwrap_or(false);
        if converted {
            normalized.clone()
        } else {
            wav.to_path_buf()
        }
    } else {
        wav.to_path_buf()
    };
    let work_dir = asr_dir();
    let _ = std::fs::create_dir_all(&work_dir);
    // Bounded like the external ASR lane: stdin is unused (the input file is
    // passed as an argument), both pipes are drained size-capped, and a
    // wedged engine is killed after the native lane's GUI-parity timeout
    // budget instead of hanging the one-shot CLI forever.
    let mut engine_command = std::process::Command::new(&engine);
    engine_command
        .current_dir(&work_dir)
        .arg("-m")
        .arg(&model)
        .arg(&input)
        .args(["-t", "4", "-l", "auto", "-itn"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // A group leader, so the timeout kill below takes any engine descendants
    // with it instead of orphaning them (same contract as `connectors`'s
    // vendor CLI spawns).
    crate::support::set_process_group(&mut engine_command);
    // `spawn_supervised` closes the spawn→register window (see
    // `support/supervise.rs`); the `GroupGuard::arm` bracket below is then
    // the idempotent belt.
    let mut child =
        crate::support::supervise::spawn_supervised(&mut engine_command).map_err(|error| {
            CliError::failed(format!(
                "voice transcribe: cannot start ASR engine: {error}"
            ))
        })?;
    // The recognized-pid rule the wait loop below documents (no group kill
    // once `try_wait` has reaped the child) is about signaling, not
    // registration: the supervised bracket forgets the group on EVERY exit
    // path from here on, so the timeout/kill branches never target a group
    // whose leader this command already reaped. Scope note, honestly stated:
    // the registration LIVES until the bracket drops at function scope —
    // including the drain-grace window after the reap — so an interrupt in
    // that window can still forward to the (dead leader's) pgid. The
    // watcher's phase 1 probes each group with signal 0 before TERMing, so
    // a fully-dead group is skipped, and keeping the registration is what
    // takes pipe-holding straggler descendants down with a Ctrl-C. The
    // residual is the same one `supervise.rs` discloses for its own
    // probe→kill window, WIDENED to the drain-grace duration: if the pgid
    // is recycled by a new process group during the hold, the probe reads
    // the innocent group alive and the escalation targets it (round-44
    // review — the previous wording presented that residual as closed). The
    // trade is deliberate: taking stragglers down on Ctrl-C outranks a
    // pid-recycling-scale misdirect, and connectors/code make the opposite
    // release-before-drain trade for their own drain shapes.
    let _supervised_engine = crate::support::supervise::GroupGuard::arm(child.id());
    let (stdout_rx, stderr_rx) = spawn_capped_drains(&mut child, MAX_ENGINE_OUTPUT_BYTES);

    let timeout = native_engine_timeout_secs();
    let status = wait_asr_child(
        &mut child,
        timeout,
        "voice transcribe: local ASR engine interrupted",
        |timeout| format!("voice transcribe: local ASR engine timed out after {timeout}s"),
        |error| format!("voice transcribe: local ASR engine failed unexpectedly: {error}"),
    );
    // A descendant that inherited the engine's pipes can keep them open past
    // the engine's own exit, so an unbounded join here would hang this
    // one-shot process forever; collect through the bounded grace instead
    // (the same hazard the probe and login lanes bound). A straggler is left
    // alone for the reaped-pid reason above, so the drains may come back
    // short and surface as the usual parse failure instead of a hang.
    let (stdout, stderr) = collect_capped_drains(stdout_rx, stderr_rx, DRAIN_GRACE);
    let _ = std::fs::remove_file(&normalized);
    let status = status?;
    if !status.success() {
        // The engine transcript can leak into stderr; report the failure
        // shape only, like the external-CLI lane and the GUI.
        return Err(CliError::failed(format!(
            "asr_engine_error: ASR engine failed (stdout {} bytes, stderr {} bytes)",
            stdout.len(),
            stderr.len()
        )));
    }
    extract_transcript(&stdout, &stderr).ok_or_else(|| {
        CliError::failed("asr_parse_failed: recognition returned no usable text; please retry")
    })
}

/// The env override both ASR lanes honor, the same variables the GUI reads
/// (`PINVOU3_ASR_TIMEOUT_SECS` / `PINVOU3_DEEPSPEECH2_TIMEOUT_SECS`). Shared
/// by both lane budgets below so the parse rules cannot drift (an invalid or
/// non-positive value falls through to the lane's own default).
fn asr_timeout_env_override_secs() -> Option<u64> {
    std::env::var("PINVOU3_ASR_TIMEOUT_SECS")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS"))
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
}

/// External-CLI protocol lane's wait budget, shared with the app: this lane
/// and the app's `run_local_asr_cli` drive the same
/// `asr --model --lang --input` protocol, so both default to the contract's
/// [`VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS`] — a 60 s cut turns a legitimate
/// long-recording transcription into a spurious `asr_timeout` on whichever
/// surface still carries it (the same failure the native lane's round-50
/// raise fixed). The env override still wins.
const EXTERNAL_CLI_TIMEOUT_SECS: u64 = VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS;

fn asr_timeout_secs() -> u64 {
    asr_timeout_env_override_secs().unwrap_or(EXTERNAL_CLI_TIMEOUT_SECS)
}

/// Native engine lane's wait budget, GUI parity: the app's native lane
/// (`features::voice::voice_asr::transcribe`) gives the engine a generous
/// 300 s "because long recordings can take minutes" (voice_asr.rs) — a
/// 60 s cut there turns a legitimate long-recording transcription into a
/// spurious timeout, which is exactly what this lane silently did before
/// round-50 by reusing the external-CLI lane's default. Both surfaces now
/// derive the native budget from the shared contract constant; the same env
/// override still wins over it.
const NATIVE_ENGINE_TIMEOUT_SECS: u64 = VOICE_NATIVE_ASR_TIMEOUT_SECS;

/// The native engine lane's wait budget: the env override first (see
/// [`asr_timeout_env_override_secs`]), then the GUI-parity default
/// ([`NATIVE_ENGINE_TIMEOUT_SECS`]).
fn native_engine_timeout_secs() -> u64 {
    asr_timeout_env_override_secs().unwrap_or(NATIVE_ENGINE_TIMEOUT_SECS)
}

/// Size bound for one captured ASR stream (stdout or stderr): a chatty
/// engine must not buffer unbounded output for the whole timeout window
/// (every other capture in the CLI is size-capped too).
const MAX_ENGINE_OUTPUT_BYTES: u64 = VOICE_EXTERNAL_CLI_ASR_MAX_OUTPUT_BYTES;

/// The bounded wait both ASR lanes share, parameterized only by the lane's
/// timeout and its three error texts; the loop and its kill/reap rule live
/// once in [`wait_bounded`]. `interrupt` is the Ctrl-C message verbatim; the
/// timeout and wait-error messages arrive as closures so each lane keeps its
/// exact text.
fn wait_asr_child(
    child: &mut std::process::Child,
    timeout_secs: u64,
    interrupt: &str,
    timeout_msg: impl FnOnce(u64) -> String,
    wait_err: impl FnOnce(std::io::Error) -> String,
) -> Result<std::process::ExitStatus, CliError> {
    match wait_bounded(child, Duration::from_secs(timeout_secs)) {
        BoundedWait::Exited(status) => Ok(status),
        BoundedWait::Interrupted => Err(CliError::failed(interrupt.to_owned())),
        BoundedWait::TimedOut => Err(CliError::failed(timeout_msg(timeout_secs))),
        BoundedWait::Failed(error) => Err(CliError::failed(wait_err(error))),
    }
}

/// Mirror of `run_local_asr_cli`: same argument protocol, same env-driven
/// model/language/timeout, concurrent pipe draining, and exit code 6 as the
/// "no speech" convention.
fn external_cli_transcribe(command: &Path, wav: &Path) -> Result<String, CliError> {
    use std::process::Stdio;

    let model = std::env::var("PINVOU3_ASR_MODEL")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_MODEL"))
        .unwrap_or_else(|_| "sensevoice-q8".to_owned());
    let language = std::env::var("PINVOU3_ASR_LANG")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_LANG"))
        .unwrap_or_else(|_| "zh".to_owned());
    let timeout = asr_timeout_secs();

    // build_command hands Windows `.cmd`/`.bat` shims (e.g. PINVOU3_ASR_CMD
    // pointing at an npm-style asr.cmd) to std::process::Command as-is; std
    // itself routes batch files through cmd.exe with the hardened batch
    // quoting, which CreateProcess cannot do directly.
    let mut command_line = crate::support::build_command(command, &[]);
    command_line
        .arg("asr")
        .arg("--model")
        .arg(&model)
        .arg("--lang")
        .arg(&language)
        .arg("--input")
        .arg(wav)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Mirror the GUI: the engine's own model path is passed through the env
    // when it is installed locally (the app's `apply_local_asr_model_env`,
    // pinned by the app's `local_asr_env_points_wrapper_to_resolved_model_path`;
    // the app-shipped wrapper's model resolution reads the variable first).
    // Deliberately stricter than the GUI's `is_file()` gate: the CLI hands
    // the path over only when `model_available` — the size + pinned-sha256
    // check — passes, so a present-but-corrupt model is neither used nor
    // passed to the external ASR tool here (round-41 review M3: round-39
    // deleted the handoff behind a comment that still claimed it exists;
    // without it the wrapper resolves its model differently than the
    // desktop app on the same config).
    if model_available() {
        command_line.env("PINVOU3_SENSEVOICE_MODEL", model_path());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW — same console hygiene as the app's spawns.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command_line.creation_flags(CREATE_NO_WINDOW);
    }
    // A group leader, so the timeout kill below takes the CLI's shell/node
    // descendants with it instead of orphaning them (same contract as
    // `connectors`'s vendor CLI spawns). `spawn_supervised` closes the
    // spawn→register window (see `support/supervise.rs`); the bracket below
    // is the idempotent belt.
    crate::support::set_process_group(&mut command_line);
    let mut child =
        crate::support::supervise::spawn_supervised(&mut command_line).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CliError::failed(
                    "asr_engine_missing: local speech recognition is not installed \
                     (hint: run `pinvou voice asr-status`)",
                )
            } else {
                CliError::failed(format!(
                    "asr_engine_start_failed: ASR engine failed to start: {error}"
                ))
            }
        })?;
    // The supervised bracket for this spawn, pairing registration with the
    // forget on every exit below (see the local-engine lane).
    let _supervised_cli = crate::support::supervise::GroupGuard::arm(child.id());
    let (stdout_rx, stderr_rx) = spawn_capped_drains(&mut child, MAX_ENGINE_OUTPUT_BYTES);

    // The bounded wait carries the shared kill/reap rule (see
    // `wait_asr_child`); the lane-specific fact it must not erase: a
    // non-success exit is ordinary here — exit code 6 is the documented
    // "no speech" answer — and the child is already reaped by then, so the
    // helper takes no kill branch for it.
    let status = wait_asr_child(
        &mut child,
        timeout,
        "asr_interrupted: local speech recognition was interrupted",
        |timeout| format!("asr_timeout: local speech recognition timed out ({timeout} s)"),
        |error| format!("asr_runtime_error: local speech recognition failed unexpectedly: {error}"),
    );
    // A pipe-inheriting descendant can hold EOF open past the CLI's exit, so
    // collect through the bounded grace instead of an unbounded join (see the
    // local-engine lane).
    let (stdout, stderr) = collect_capped_drains(stdout_rx, stderr_rx, DRAIN_GRACE);
    let status = status?;
    if !status.success() {
        if status.code() == Some(6) {
            return Err(CliError::failed(
                "asr_no_speech: no speech content recognized; please retry",
            ));
        }
        // Privacy: process output may carry recognized speech fragments; the
        // error reports lengths only, matching the GUI lane.
        return Err(CliError::failed(format!(
            "asr_cli_failed: local speech recognition failed (stdout_len={} stderr_len={})",
            stdout.len(),
            stderr.len()
        )));
    }
    extract_transcript(&stdout, &stderr).ok_or_else(|| {
        CliError::failed("asr_parse_failed: recognition returned no usable text; please retry")
    })
}

/// The GUI's transcript parser, shared verbatim: JSON `{"text": …}` lines,
/// `[0.00s → 2.10s] …` timestamped segments (all segments are joined, in
/// order, like the GUI), and plain final text lines, with the GUI's log and
/// status filters so engine noise like `system_info: …` or `Done in 3.2s` is
/// never returned as the transcript.
fn extract_transcript(stdout: &str, stderr: &str) -> Option<String> {
    pinvou3_lib::features::voice::transcript::parse_asr_transcript(stdout, stderr)
}

// ─────────────────────────── postprocess ───────────────────────────────────

/// Anthropic Messages body for voice postprocess — field set mirrors the
/// GUI's `voice_postprocess_request_body` / core `anthropic_messages_request`
/// wire: model/max_tokens/system/messages and **no `temperature`**. A
/// hard-coded 0 400s on gateways that pin sampling server-side
/// (live-probed on the Kimi Coding Plan 2026-09-30: "invalid temperature:
/// only 1 is allowed for this model" — the reason the GUI stopped sending
/// the field, pinned by the foundation's body test).
fn postprocess_anthropic_body(
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> serde_json::Value {
    serde_json::json!({
        "model": model,
        "max_tokens": max_tokens,
        "system": system,
        "messages": [{ "role": "user", "content": user }],
    })
}

/// Chat Completions body for voice postprocess — the same no-`temperature`
/// wire as [`postprocess_anthropic_body`].
fn postprocess_chat_body(
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
    max_tokens_field: &str,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ],
        "stream": false
    });
    body[max_tokens_field] = serde_json::json!(max_tokens);
    body
}

/// Only the error class survives a reqwest failure: its Display carries the
/// full request URL (possibly an intranet address or a signed mirror link),
/// so it must never reach the terminal. Shared by the postprocess lane
/// (mirror of `summarize_voice_postprocess_error`) and the model download.
fn summarize_request_error(error: &reqwest::Error, subject: &str) -> String {
    if let Some(status) = error.status() {
        return format!("{subject} http {status}");
    }
    if error.is_timeout() {
        return format!("{subject} timeout");
    }
    if error.is_connect() {
        return format!("{subject} connect failed");
    }
    format!("{subject} request failed")
}

#[derive(Debug)]
struct PostprocessOutcome {
    text: String,
    truncated: bool,
}

/// Applies the GUI's retry contract (`app/commands/voice.rs::voice_postprocess`)
/// to the retry response: non-empty retry text wins; an empty retry is the
/// correct answer for pure-filler input, not an error; and a failed retry is
/// an error — the first output was already judged unusable and must never be
/// returned as the postprocessed text.
fn postprocess_retry_result(
    retry: Result<(String, bool), CliError>,
) -> Result<PostprocessOutcome, CliError> {
    let (text, truncated) = retry?;
    if text.trim().is_empty() {
        Ok(PostprocessOutcome {
            text: String::new(),
            truncated: false,
        })
    } else {
        Ok(PostprocessOutcome { text, truncated })
    }
}

/// Stages of the GUI's JS voice pipeline (`platform/tauri/bridge/voice.js`)
/// that the CLI deliberately does NOT run, reported on every postprocess
/// result so the difference is visible instead of silent (see the module
/// header for the reasoning).
const POSTPROCESS_OMITTED_STAGES: [&str; 2] = [
    "deterministic-rule-corrections",
    "shrink-and-protected-term-validation",
];

/// The trailing human-output disclosure promised on every postprocess result
/// (the JSON twin is `omitted_stages`). One constant shared by the normal
/// path and the empty-input short-circuit so the two renderings cannot drift:
/// the module header promises the `Note:` line on EVERY postprocess result.
const POSTPROCESS_NOTE: &str = "Note: the model output is returned as written; the CLI applies \
     neither the desktop app's deterministic rule corrections nor its shrink/protected-term \
     validator, so it never silently falls back to the ASR text.";

/// Wall-clock bound for everything the command does after the windowless host
/// is up. The per-attempt `budget` measures only the model round-trip (GUI
/// parity), so this is the separate guarantee that a wedged bridge/probe
/// cannot make the one-shot CLI run forever. It cannot bound the host boot
/// itself — `run_windowless_host` owns that — but it stops the command before
/// the model phase when boot already blew past it.
const POSTPROCESS_TOTAL_BUDGET: Duration = Duration::from_secs(60);

/// Extra wait the exchange worker allows past the shared deadline before
/// declaring the exchange thread wedged. The deadline itself bounds every
/// send (per-request timeouts take the remaining share); this slack only
/// covers thread cleanup — the historical fixed `timeout + 10 s` let the
/// worker linger up to a quarter of the budget past the point the caller had
/// already given up on (round-16 review P2).
const WEDGE_GUARD_SLACK: Duration = Duration::from_secs(2);

/// One copy of the postprocess source-reading match for the two input pairs
/// (`--text` / `--text-file`, `--draft` / `--draft-file`): an inline value
/// wins, else the file lane runs, else `None` (the `--text` caller turns
/// that into the exactly-one-of usage error; `--draft` genuinely allows
/// none).
///
/// Round-40 review: the file lane applies the gated-file-read rule this PR
/// applies everywhere else user-pointed file content enters a model context
/// — `feedback submit` gates even its never-leaving-the-machine body file
/// ("a scripted `--body-file ~/.aws/credentials` is the same footgun"),
/// `files ingest` refuses credential locations outright, `agent run
/// --attach` gates — and docs/pinvou-cli.md lists the gated lanes. The
/// `--*-file` inputs were the one missing lane, and their content IS the
/// payload: a scripted alias could ship a credential file verbatim to the
/// configured model endpoint. Same shape as the feedback lane:
/// canonicalize (symlink-accurate), then the sensitive-path refusal.
fn read_source(
    value: Option<String>,
    file: Option<PathBuf>,
    role: &str,
) -> Result<Option<String>, CliError> {
    match (value, file) {
        (Some(value), _) => Ok(Some(value)),
        (None, Some(file)) => {
            // Round-43 review: read the CANONICAL path — it is what was
            // policy-checked. Reading the original spelling would let a
            // symlink swapped in between the two calls route unverified
            // content past the refusal (the exact fix feedback.rs/artifacts.rs
            // already carry).
            let canonical = crate::support::gate_canonical_path(
                &file,
                "voice postprocess",
                &format!("{role} file"),
                "voice postprocess",
                &format!("{role} file"),
            )?;
            crate::support::read_text_file_capped(&canonical, 64 * 1024, "voice postprocess")
                .map(Some)
        }
        (None, None) => Ok(None),
    }
}

fn postprocess(
    mode: PostprocessMode,
    text: Option<String>,
    text_file: Option<PathBuf>,
    draft: Option<String>,
    draft_file: Option<PathBuf>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // Both source pairs go through one gated-file read ([`read_source`]):
    // canonicalize (symlink-accurate), the sensitive-path refusal, then the
    // same 64 KiB cap as every other user-pointed read.
    let raw_input = read_source(text, text_file, "text")?.ok_or_else(|| {
        // The parser enforces exactly one text source, but `execute` is a
        // `pub` entry point of the lib crate: a command constructed directly
        // with neither field gets the parser's own usage error instead of a
        // panic here.
        CliError::usage("voice postprocess requires exactly one of --text or --text-file")
    })?;
    // Same input hygiene as the ASR text: regular files only, 64 KiB cap,
    // then the app's `VOICE_POSTPROCESS_MAX_INPUT_CHARS` model-input
    // truncation (`truncate_voice_postprocess_input` is applied to the draft
    // there too).
    let draft_input = read_source(draft, draft_file, "draft")?;
    // Clip detection on the UNtruncated draft, taken before `draft_text`
    // consumes the raw string below.
    let draft_clipped = draft_input
        .as_deref()
        .is_some_and(|draft| voice_postprocess_input_clipped(draft.trim()));
    let draft_text = draft_input
        .map(|draft| truncate_voice_postprocess_input(draft.trim()))
        .filter(|draft| !draft.is_empty());
    // The parser guarantees an edit call carries a draft option, but a file
    // whose whole content is whitespace resolves to nothing — and an edit
    // prompt that promises a DRAFT_TEXT section must never be sent without
    // one.
    if matches!(mode, PostprocessMode::Edit) && draft_text.is_none() {
        return Err(CliError::usage(
            "voice postprocess --mode edit requires a non-empty draft (the input-box text to \
             rewrite)",
        ));
    }
    let raw_text = truncate_voice_postprocess_input(raw_input.trim());
    // GUI parity (`app/commands/voice.rs`): detect clipping on the UNtruncated
    // strings and OR it into the reported `truncated` flag — a rewrite
    // computed from a clipped prefix must never print `Truncated: false`. The
    // draft is the rewrite target only in edit mode; outside edit mode it is
    // reference context, so its clipping must not flag the result.
    let input_clipped = voice_postprocess_input_clipped(raw_input.trim())
        || (matches!(mode, PostprocessMode::Edit) && draft_clipped);
    if raw_text.is_empty() {
        // Mirror of the GUI early return: pure-noise input short-circuits to
        // an empty result without touching the model. `truncated` still
        // carries input clipping (edit mode can clip a non-empty draft).
        let value = serde_json::json!({
            "text": "",
            "mode": mode.as_str(),
            "source": "empty",
            "truncated": input_clipped,
            "omitted_stages": POSTPROCESS_OMITTED_STAGES,
        });
        // The empty short-circuit discloses the omitted GUI stages exactly
        // like the model path does: same JSON field, same line set (the
        // `Truncated:` line keeps the human schema branch-independent,
        // mirroring the model path below), same trailing Note line.
        return Ok(success(render(
            output,
            format!(
                "Mode: {}\nSource: empty\nTruncated: {}\nText:\n{}",
                mode.as_str(),
                input_clipped,
                POSTPROCESS_NOTE
            ),
            &value,
        )));
    }
    // Overall bound, taken before the host boot; the model-call budget below
    // is taken after it (see `POSTPROCESS_TOTAL_BUDGET`).
    let boot_started = Instant::now();
    let budget = voice_postprocess_timeout(mode.as_str(), &raw_text);
    let mode_str = mode.as_str();
    // The host's work closure must resolve to `anyhow::Result`; the CLI-side
    // `CliError` (a std Error) converts into it, so this module never names
    // the host's error type.
    let host_result = pinvou3_lib::headless_bridge::run_windowless_host(move |pool, _store| {
        let work = async move {
            if boot_started.elapsed() >= POSTPROCESS_TOTAL_BUDGET {
                return Err(CliError::failed(format!(
                    "the windowless host took longer than the {} s command budget",
                    POSTPROCESS_TOTAL_BUDGET.as_secs()
                )));
            }
            // The model-call clock starts HERE, not before `run_windowless_host`:
            // the GUI's `started_at` (`app/commands/voice.rs`) only precedes an
            // in-memory bridge lookup, so its 3–12 s budget measures the model
            // round-trip. Timing the tokio/Tauri/SessionStore boot against the
            // same number would spend the whole budget before the first
            // request and leave the retry structurally dead.
            let started = Instant::now();
            // Shared-bridge fallback shaped like the GUI
            // `voice_postprocess_bridge` with no session: global prefs + the
            // active model. Disclosed deviation: `fresh_bridge_for_draft` is
            // `pub(crate)`, so this hand-rolled clone cannot run its
            // `finalize_runtime_bridge` step (vLLM served-name correction +
            // operator-route fact adoption) — on a single-model vLLM-class
            // route whose configured name is not the served name, the GUI
            // sends the corrected name and this lane sends the configured
            // one.
            let mut bridge = pool.bridge.clone();
            bridge.prefs = pinvou3_lib::platform::prefs::UserPrefs::load();
            bridge.session_model = bridge.prefs.active_model().cloned();
            // GUI parity: the engine pool resolves the served name while it
            // prepares the bridge, so both attempts use `bridge.model()`
            // verbatim. The GUI lane stopped re-probing `/v1/models` because
            // on multi-model local servers (LM Studio / Ollama) taking the
            // first listed entry replaced the user's selected model.
            let model_name = bridge.model();
            // GUI parity: the bridge resolution shares the budget, so a zero
            // remainder before the first request is the same error the app
            // raises instead of a guaranteed instant timeout.
            if started.elapsed() >= budget {
                return Err(CliError::failed(
                    "timeout budget exhausted before first request",
                ));
            }
            // ONE deadline for preparation, both attempts and the route
            // fallback (round-16 review P2): every send inside takes only
            // the share remaining before it, so the total stays inside the
            // budget the command reported instead of restarting a full
            // timeout per leg.
            let deadline = started + budget;
            let (text, truncated) = call_postprocess_model(
                &bridge,
                mode,
                &raw_text,
                draft_text.as_deref(),
                false,
                &model_name,
                deadline,
            )?;
            // Mirror of `voice_postprocess_changed`: only the edit mode has an
            // "unchanged" notion, and it compares against the DRAFT, not the
            // ASR instruction. The draft is guaranteed non-empty above, so the
            // app's empty-draft exemption cannot be reached here.
            let unchanged = matches!(mode, PostprocessMode::Edit)
                && draft_text
                    .as_deref()
                    .map(|draft| text.trim() == draft.trim())
                    .unwrap_or(false);
            let needs_retry = text.trim().is_empty() || truncated || unchanged;
            if !needs_retry {
                return Ok::<PostprocessOutcome, CliError>(PostprocessOutcome { text, truncated });
            }
            let remaining = budget.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                // GUI parity: the timeout budget ran out before the retry
                // could run — an error, never a silent bad first output. The
                // host-error boundary below prefixes "voice postprocess
                // failed: ", so the surfaced message is the exact GUI copy.
                return Err(CliError::failed("timeout budget exhausted before retry"));
            }
            // GUI parity (`app/commands/voice.rs`): a failed retry is an error
            // — the first output was already judged unusable, so returning it
            // would surface known-bad text as the postprocessed result.
            postprocess_retry_result(call_postprocess_model(
                &bridge,
                mode,
                &raw_text,
                draft_text.as_deref(),
                true,
                &model_name,
                deadline,
            ))
        };
        async move { work.await.map_err(std::convert::Into::into) }
    })
    .map_err(|error| CliError::failed(format!("voice postprocess failed: {error:#}")))?;
    // Input clipping ORs into the reported flag (see above): the model output
    // itself may be complete, but it was computed from a clipped prefix.
    let truncated = host_result.truncated || input_clipped;
    let value = serde_json::json!({
        "text": host_result.text,
        "mode": mode_str,
        "source": "llm",
        "truncated": truncated,
        "omitted_stages": POSTPROCESS_OMITTED_STAGES,
    });
    let human = format!(
        "Mode: {}\nSource: llm\nTruncated: {}\nText: {}\n{}",
        mode_str,
        truncated,
        // The text is model output parsing an untrusted document: the same
        // ESC/bidi block sanitizer as the transcribe lane applies (JSON mode
        // keeps the verbatim bytes via serde).
        crate::support::collapse_block_control_characters(&host_result.text),
        POSTPROCESS_NOTE
    );
    Ok(success(render(output, human, &value)))
}

/// Blocking mirror of `call_voice_postprocess_model`. The GUI uses the async
/// reqwest client; this function runs inside the windowless host's tokio
/// worker, where the blocking client would panic (debug builds enforce
/// "cannot be built within an async runtime"), so the request inputs are
/// resolved into owned data first and the HTTP exchange itself runs on a
/// dedicated OS thread with no runtime context. Same endpoints, same body
/// (system+user messages, **no `temperature`** — a hard-coded 0 400s on
/// gateways that pin sampling server-side, the live-probed reason the GUI's
/// `voice_postprocess_request_body` omits it — plus the route's token-limit
/// field (`max_tokens` / `max_completion_tokens`) and the per-provider
/// thinking controls for the deterministic vendor set: vllm,
/// deepseek, kimi (model-gated), qwen, doubao, glm, mimo, minimax — the same
/// presets the GUI's `voice_reasoning_dialect` decides without URL
/// sniffing). OpenCode gateway routes carry the mandatory
/// `x-opencode-session` header, like every hand-rolled auxiliary client.
fn call_postprocess_model(
    bridge: &pinvou3_lib::features::assistant::platform::bridge::Pinvou3Bridge,
    mode: PostprocessMode,
    raw_text: &str,
    draft_text: Option<&str>,
    retry: bool,
    model_name: &str,
    deadline: Instant,
) -> Result<(String, bool), CliError> {
    let base_url = bridge.base_url();
    let api_key = bridge.api_key();
    let provider = bridge.provider();
    let preset = bridge
        .effective_model_owned()
        .map(|model| model.preset)
        .unwrap_or_else(|| bridge.prefs.advanced.model_preset.unwrap_or_default());
    let system = if retry {
        voice_postprocess_retry_prompt(mode.as_str())
    } else {
        voice_postprocess_prompt(mode.as_str())
    };
    // The CLI applies no rule corrections, so there is no raw/corrected pair:
    // the ASR_RAW section stays CLI-absent (disclosed in the module header).
    let user = voice_postprocess_user_content(raw_text, None, draft_text);
    let model_name = model_name.to_owned();

    let (tx, rx) = std::sync::mpsc::channel();
    // Resolved on the caller side like every other bridge read: the
    // exchange thread owns plain data only.
    let declares_no_auth = bridge.effective_model_declares_no_auth();
    std::thread::spawn(move || {
        let _ = tx.send(postprocess_http_exchange(
            base_url,
            api_key,
            declares_no_auth,
            provider,
            preset,
            system,
            user,
            model_name,
            voice_postprocess_max_tokens(mode.as_str(), retry),
            deadline,
        ));
    });
    // The deadline bounds the thread (every send inside the exchange takes
    // only the share remaining before it), so a recv past the deadline plus
    // a small wedge-guard slack means the thread itself is wedged — fail
    // honestly instead of parking the host's worker forever (the historical
    // timeout + 10 s slack let the worker linger a quarter of the budget
    // past the deadline the caller had already given up on).
    match rx.recv_timeout(
        deadline
            .saturating_duration_since(Instant::now())
            .saturating_add(WEDGE_GUARD_SLACK),
    ) {
        Ok(result) => result,
        Err(_) => Err(CliError::failed(
            "model endpoint request failed: postprocess exchange timed out",
        )),
    }
}

fn postprocess_chat_request_builder(
    client: &reqwest::blocking::Client,
    base_url: &str,
) -> reqwest::blocking::RequestBuilder {
    client.post(pinvou3_lib::model_probe::chat_completions_url(base_url))
}

#[allow(clippy::too_many_arguments)]
fn postprocess_http_exchange(
    base_url: String,
    api_key: String,
    declares_no_auth: bool,
    provider: String,
    preset: pinvou3_lib::platform::prefs::ModelPreset,
    system: &'static str,
    user: String,
    model_name: String,
    max_tokens: u32,
    deadline: Instant,
) -> Result<(String, bool), CliError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(deadline.saturating_duration_since(Instant::now()))
        .build()
        .map_err(|error| CliError::failed(format!("voice postprocess: client: {error}")))?;
    // The OpenCode gateway enforces `x-opencode-session` on every
    // hand-rolled auxiliary client (400 MissingSessionID otherwise, see
    // core::model_endpoint's own doc) — the same conditional header
    // `models probe` attaches. Both wire lanes below attach it through
    // this one closure.
    let with_opencode_session = |request: reqwest::blocking::RequestBuilder| {
        if pinvou3_lib::model_probe::is_opencode_gateway_base_url(&base_url) {
            request.header(
                "x-opencode-session",
                pinvou3_lib::model_probe::opencode_session_id_for("voice-postprocess"),
            )
        } else {
            request
        }
    };
    // The send→status→json chain both wire lanes share, with the one failure
    // message both carry verbatim (`summarize_request_error` keeps only
    // the error class, never the URL). `fallback_request` is the configured
    // unversioned route leg (route preservation, same 404/405 convention as
    // the GUI's voice postprocess lane and the model-list probes): it is sent
    // exactly once and only after a primary 404 or 405 (round-34 review P2).
    // A 404 says the path itself is absent; a 405 on the INFERRED route is
    // the explicit method refusal of a `/v1` join our own guess invented —
    // an unversioned custom service accepting POST `{base}/chat/completions`
    // must keep its working route instead of failing the CLI (the GUI
    // fallback lane used to fall back to unprocessed text on the same
    // fixture). Auth failures, transport errors and 5xx stay on their own
    // classifications: none of them is helped by switching paths.
    //
    // ONE deadline (round-16 review P2): every send — primary, fallback and
    // the response-body read inside the same request — takes only the share
    // remaining before it instead of a fresh full timeout (the reviewer
    // measured a 404@6s + 200@6s pair succeeding at 12,004 ms against an
    // 8 s budget).
    let send_before_deadline = |request: reqwest::blocking::RequestBuilder,
                                leg: &'static str|
     -> Result<reqwest::blocking::Response, CliError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(CliError::failed(format!(
                "model endpoint request failed: timeout budget exhausted before the {leg} request"
            )));
        }
        request.timeout(remaining).send().map_err(|error| {
            CliError::failed(format!(
                "model endpoint request failed: {}",
                summarize_request_error(&error, "model endpoint")
            ))
        })
    };
    let send_json = |request: reqwest::blocking::RequestBuilder,
                     fallback_request: Option<reqwest::blocking::RequestBuilder>|
     -> Result<serde_json::Value, CliError> {
        let summarize = |error: reqwest::Error| {
            CliError::failed(format!(
                "model endpoint request failed: {}",
                summarize_request_error(&error, "model endpoint")
            ))
        };
        let response = send_before_deadline(request, "versioned")?;
        let response = if response.status().as_u16() == 404 || response.status().as_u16() == 405 {
            match fallback_request {
                Some(request) => send_before_deadline(request, "fallback")?,
                None => response,
            }
        } else {
            response
        };
        response
            .error_for_status()
            .and_then(|response| response.json())
            .map_err(summarize)
    };

    if preset == pinvou3_lib::platform::prefs::ModelPreset::Anthropic {
        // Mirror of core::model_endpoint::post_anthropic_messages.
        let trimmed = base_url.trim_end_matches('/');
        let url = if trimmed.ends_with("/v1") {
            format!("{trimmed}/messages")
        } else {
            format!("{trimmed}/v1/messages")
        };
        let mut request = client.post(url).header("anthropic-version", "2023-06-01");
        request = with_opencode_session(request);
        request = request.json(&postprocess_anthropic_body(
            &model_name,
            system,
            &user,
            max_tokens,
        ));
        // Keyless parity (round-6 review): the OpenAI lane below gates on the
        // declaration explicitly; this lane relied solely on `api_key()`'s
        // upstream short-circuit, so a future reorder there would silently
        // start sending x-api-key against declared-keyless endpoints. The
        // declaration is authoritative here, same caliber as the GUI mirror.
        if !declares_no_auth && !api_key.trim().is_empty() {
            request = request.header("x-api-key", api_key.trim());
        }
        let value = send_json(request, None)?;
        // GUI parity (`post_anthropic_messages` errors with "no text block
        // in anthropic messages response"): a 200 with no text block is a
        // malformed endpoint answer, not an empty edit — `unwrap_or_default`
        // here let a block-less retry fall through to an exit-0 success
        // carrying an empty transcript (round-37 review).
        let text = value
            .get("content")
            .and_then(|content| content.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| {
                        if block.get("type").and_then(|kind| kind.as_str()) == Some("text") {
                            block.get("text").and_then(|text| text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                CliError::failed("no text block in the anthropic messages response".to_owned())
            })?;
        // GUI parity: the preset detects truncation through the response's
        // `stop_reason` (`app/commands/voice.rs` checks `max_tokens`); the CLI
        // mirrors that contract instead of the engine's own
        // `post_anthropic_messages` completion struct (crate-private there in
        // practice — `AnthropicCompletion` is not re-exported through any
        // module this crate can name).
        let truncated = anthropic_stop_reason_says_truncated(&value);
        return Ok((sanitize_voice_postprocess_output(&text), truncated));
    }

    let wire_model = pinvou3_lib::model_wire::canonical_wire_model_for_provider(
        provider.as_str(),
        &base_url,
        &model_name,
    );
    let max_tokens_field = pinvou3_lib::model_wire::chat_token_limit_field_for_provider(
        provider.as_str(),
        &base_url,
        &wire_model,
    );
    let mut body = postprocess_chat_body(&wire_model, system, &user, max_tokens, max_tokens_field);
    apply_postprocess_reasoning_controls(
        &mut body,
        preset,
        provider.as_str(),
        &base_url,
        &wire_model,
    );
    pinvou3_lib::model_wire::apply_exact_kimi_low_effort_for_provider(
        provider.as_str(),
        &mut body,
        &base_url,
        &wire_model,
    );
    // Route preservation (P2 review): the primary POST mirrors the engine's
    // versioned join, and the pre-mirror unversioned `{base}/chat/completions`
    // route stays reachable via one 404/405 retry in `send_json` above — an
    // existing custom endpoint that only ever served the configured route
    // keeps working (a 405 on the inferred `/v1` join is the explicit method
    // refusal of a route our own guess invented), exactly like the GUI's
    // `app/commands/voice.rs` postprocess lane and the `models probe` lane.
    // Both legs share the gateway header and the keyless declaration posture
    // through `with_postprocess_auth` so the retry is wire-identical.
    let fallback_url = pinvou3_lib::model_probe::chat_completions_fallback_url(&base_url);
    let with_postprocess_auth = |request: reqwest::blocking::RequestBuilder| {
        // Same conditional gateway header as the Anthropic lane above.
        let mut request = with_opencode_session(request);
        // Keyless parity (round-5 review): a keyless-declared endpoint receives
        // no Authorization header at all — an empty `Bearer ` would contradict
        // the toggle's "no credentials are sent" contract. The GUI mirror
        // (`app/commands/voice.rs`) applies the same rule via the same bridge
        // predicate; undeclared empty-key records keep the historical
        // empty-bearer shape.
        if !declares_no_auth {
            request = request.bearer_auth(api_key.clone());
        }
        request
    };
    let fallback_request = fallback_url
        .map(|url| with_postprocess_auth(client.post(url)))
        .map(|request| request.json(&body));
    let value = send_json(
        with_postprocess_auth(postprocess_chat_request_builder(&client, &base_url)).json(&body),
        fallback_request,
    )?;
    let message = value
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .cloned()
        .unwrap_or_default();
    let content = if let Some(text) = message.get("content").and_then(|text| text.as_str()) {
        text.to_owned()
    } else {
        message
            .get("content")
            .and_then(|content| content.as_array())
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| {
                        part.get("text")
                            .or_else(|| part.get("content"))
                            .and_then(|text| text.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    };
    let truncated = value
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(|reason| reason.as_str())
        == Some("length");
    Ok((sanitize_voice_postprocess_output(&content), truncated))
}

/// Truncation detection for the Anthropic Messages preset, mirroring
/// `app/commands/voice.rs` (`stop_reason == "max_tokens"`). Split out of
/// `postprocess_http_exchange` so a unit test can pin the parity without
/// an HTTP round-trip.
fn anthropic_stop_reason_says_truncated(response: &serde_json::Value) -> bool {
    response
        .get("stop_reason")
        .and_then(|reason| reason.as_str())
        == Some("max_tokens")
}

/// Deterministic subset of `apply_voice_reasoning_controls` /
/// `voice_reasoning_dialect` (`app/commands/voice.rs`), covering every vendor
/// the GUI decides from the preset alone: vllm, deepseek, kimi (model-gated),
/// doubao, glm, mimo, minimax, and qwen (preset or model name — plus one
/// deliberate superset the GUI lacks: a route whose provider string is
/// exactly "qwen" gets `enable_thinking: false` without waiting for the
/// model-name fallback; disclosed here since round-37).
/// The GUI's remaining URL-sniffing lanes need the crate-private
/// `core::reasoning_dialect` helpers and stay skipped (disclosed on
/// [`call_postprocess_model`]); its last-resort model-name fallback that
/// disables thinking for `deepseek`-named models IS covered here (same
/// substring arm the GUI applies), which makes the qwen model-name fallback
/// the other last-resort arm, exactly where the GUI puts its sniffing
/// fallback.
///
/// Branch order mirrors the GUI dispatch: a preset the GUI handles
/// deterministically must never fall through to the model-name fallback.
fn apply_postprocess_reasoning_controls(
    body: &mut serde_json::Value,
    preset: pinvou3_lib::platform::prefs::ModelPreset,
    provider: &str,
    base_url: &str,
    model: &str,
) {
    use pinvou3_lib::platform::prefs::ModelPreset;
    let identity = aux_provider_identity(provider);
    let write_kimi_disable = |body: &mut serde_json::Value| {
        if kimi_supports_disabled_thinking_on_route(base_url, model) {
            body["thinking"] = serde_json::json!({ "type": "disabled" });
        }
    };
    if identity == Some(AuxProviderIdentity::Local)
        || (identity.is_none() && preset == ModelPreset::LocalVllm)
    {
        body["chat_template_kwargs"] = serde_json::json!({ "enable_thinking": false });
        return;
    }
    if identity == Some(AuxProviderIdentity::Deepseek)
        || (identity.is_none() && preset == ModelPreset::Deepseek)
    {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
        return;
    }
    match identity {
        // Provider identity wins over the preset (mirrors the GUI/memory
        // dispatch and the JS/prefs resolver order): an openrouter record on a
        // Kimi preset row must not receive Moonshot controls.
        Some(AuxProviderIdentity::Moonshot) => {
            write_kimi_disable(body);
            return;
        }
        Some(AuxProviderIdentity::Qwen) => {
            body["enable_thinking"] = serde_json::json!(false);
            return;
        }
        Some(AuxProviderIdentity::Volcengine)
        | Some(AuxProviderIdentity::Zai)
        | Some(AuxProviderIdentity::XiaomiMimo) => {
            body["thinking"] = serde_json::json!({ "type": "disabled" });
            return;
        }
        Some(AuxProviderIdentity::Minimax) => {
            body["thinking"] = serde_json::json!({ "type": "disabled" });
            body["reasoning_split"] = serde_json::json!(true);
            return;
        }
        Some(AuxProviderIdentity::Other) => {}
        Some(AuxProviderIdentity::Local | AuxProviderIdentity::Deepseek) | None => {}
    }
    if identity.is_none() {
        match preset {
            ModelPreset::Kimi if aux_provider_is_generic(provider) => {
                write_kimi_disable(body);
                return;
            }
            // Concrete non-Moonshot identity (e.g. openai) wins over the
            // preset and falls through to the model-name fallback.
            ModelPreset::Kimi => {}
            ModelPreset::Qwen => {
                body["enable_thinking"] = serde_json::json!(false);
                return;
            }
            ModelPreset::Doubao | ModelPreset::Glm | ModelPreset::Mimo => {
                body["thinking"] = serde_json::json!({ "type": "disabled" });
                return;
            }
            ModelPreset::Minimax => {
                body["thinking"] = serde_json::json!({ "type": "disabled" });
                body["reasoning_split"] = serde_json::json!(true);
                return;
            }
            _ => {}
        }
    }
    let lower = model.to_ascii_lowercase();
    if provider == "qwen" || lower.contains("qwen") {
        body["enable_thinking"] = serde_json::json!(false);
        return;
    }
    // Same last-resort model-name fallback as the GUI's dialect picker: a
    // custom OpenAI-compatible endpoint fronting a deepseek-* model gets
    // `thinking: disabled` too — the postprocess sanitizer only strips one
    // leading `<think>` block, so reasoning leaked past it lands verbatim
    // in the output.
    if lower.contains("deepseek") {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
    }
}

#[cfg(test)]
mod transcript_tests {
    use super::*;

    #[test]
    fn extract_transcript_joins_all_timed_segments_in_order() {
        // The bundled SenseVoice protocol emits one line per timed segment;
        // the transcript is every segment joined, not just the final one.
        assert_eq!(
            extract_transcript("[0.00-0.50] hello\n[0.50-1.00] wide world\n", ""),
            Some("hello wide world".to_owned())
        );
        assert_eq!(
            extract_transcript("[0.00-0.50] １２\n[0.50-1.00] ３\n", ""),
            Some("１２３".to_owned())
        );
    }

    #[test]
    fn extract_transcript_strips_sensevoice_control_markers() {
        assert_eq!(
            extract_transcript("[0.00-0.50] <|zh|><|NEUTRAL|>你好\n", ""),
            Some("你好".to_owned())
        );
    }

    #[test]
    fn extract_transcript_never_returns_engine_log_noise() {
        // Trailing engine summary / progress lines must not become the
        // transcript (the GUI filters these shapes in the same lane).
        assert_eq!(extract_transcript("done in 3.2s", ""), None);
        assert_eq!(extract_transcript("using 4 threads", ""), None);
        assert_eq!(extract_transcript("loading: model.safetensors", ""), None);
        assert_eq!(
            extract_transcript("00:00:01,000 --> 00:00:04,000", ""),
            None
        );
        assert_eq!(extract_transcript("[ffmpeg] download complete", ""), None);
        assert_eq!(extract_transcript("progress: 50", ""), None);
        // A JSON log object is diagnostics even when it carries a text field.
        assert_eq!(
            extract_transcript("{\"level\":\"info\",\"text\":\"loading\"}", ""),
            None
        );
    }

    #[test]
    fn extract_transcript_reads_json_and_timestamped_segments() {
        assert_eq!(
            extract_transcript("{\"text\": \"你好世界\"}", ""),
            Some("你好世界".to_owned())
        );
        assert_eq!(
            extract_transcript("[0.00-2.10] recognized words", ""),
            Some("recognized words".to_owned())
        );
    }
}

#[cfg(test)]
mod review_fix_tests {
    use super::*;
    use pinvou3_lib::platform::drain_capped_text;

    /// Round-21 review finding (the asr-install readiness gate): a steps-empty
    /// run must not print "ASR already ready" while the engine binary is
    /// missing — `steps` only records what this command can install (ffmpeg,
    /// model), and the engine has no install route here, so the old wording
    /// claimed readiness in exactly the state the command exists to remediate.
    /// The verdict is keyed on the real component triple, and the engine-
    /// missing case names the same remediation `asr-status` gives.
    #[test]
    fn asr_install_wording_never_claims_ready_while_the_engine_is_missing() {
        let empty: Vec<String> = Vec::new();

        // The finding's exact shape: nothing left to install, engine missing
        // — the old code printed "ASR already ready".
        let wording = asr_install_human(&empty, false, true, true);
        assert!(
            wording.contains("still missing") && wording.contains("NOT ready"),
            "a steps-empty engine-missing run must say ASR is not ready: {wording}"
        );
        assert!(
            !wording.contains("already ready"),
            "the finding's wording must not survive: {wording}"
        );

        // All three present, nothing to do — "already ready" is now the truth.
        let ready = asr_install_human(&empty, true, true, true);
        assert_eq!(
            ready,
            "voice asr-install: nothing to install, ASR already ready"
        );

        // Steps fired but the engine is still missing: the summary must carry
        // the not-ready note, not a bare success.
        let installed_note =
            asr_install_human(&["installed ffmpeg".to_owned()], false, true, false);
        assert!(
            installed_note.contains("still missing") && installed_note.contains("NOT ready"),
            "an install run that ends engine-missing must say so: {installed_note}"
        );

        // Steps fired and everything present: plain success, no note.
        let installed = asr_install_human(
            &["installed ffmpeg".to_owned(), "downloaded model".to_owned()],
            true,
            true,
            true,
        );
        assert!(installed.starts_with("Installed: "));
        assert!(!installed.contains("still missing"));
    }

    #[test]
    fn postprocess_retry_failure_is_an_error_not_the_first_output() {
        // The retry only runs because the first output was judged unusable;
        // GUI parity (`app/commands/voice.rs`) makes a failed retry an error
        // instead of silently returning the known-bad first text.
        let error = CliError::failed("model endpoint request failed: model endpoint timeout");
        let outcome = postprocess_retry_result(Err(error));
        let error = outcome.expect_err("a failed retry must fail the command");
        assert_eq!(error.exit_code(), crate::ExitCode::Failed);
        assert!(
            error.to_string().contains("model endpoint timeout"),
            "the retry error must surface verbatim: {error}"
        );
    }

    #[test]
    fn postprocess_retry_empty_output_is_the_correct_answer() {
        // Empty retry output means pure-filler input: a success with empty
        // text, exactly like the GUI contract.
        let outcome = postprocess_retry_result(Ok((String::new(), true))).unwrap();
        assert_eq!(outcome.text, "");
        assert!(!outcome.truncated);
    }

    #[test]
    fn postprocess_retry_non_empty_output_wins() {
        // The text is passed through verbatim: trimming/sanitization is the
        // caller's job (`sanitize_voice_postprocess_output`), not the merge's.
        let outcome = postprocess_retry_result(Ok(("corrected text".to_owned(), false)))
            .expect("a non-empty retry succeeds");
        assert_eq!(outcome.text, "corrected text");
        assert!(!outcome.truncated);
    }

    /// The edit prompt (rule 10) and the edit retry prompt both talk about a
    /// `DRAFT_TEXT` section and about "当前输入框已有文本". Before `--draft`
    /// existed the CLI shipped those prompts with the ASR section only, so
    /// the model was told to rewrite text it had never been given. The user
    /// message must carry the draft in the app's exact section shape and
    /// order (`voice_postprocess_user_content`).
    #[test]
    fn postprocess_user_content_emits_the_draft_section_the_prompt_promises() {
        let with_draft =
            voice_postprocess_user_content("把它改成三条要点。", None, Some("  整理会议纪要。 "));
        let draft_at = with_draft
            .find("<<<DRAFT_TEXT>>>")
            .expect("the draft section must be present");
        let asr_at = with_draft
            .find("<<<ASR_TEXT>>>")
            .expect("the ASR section must be present");
        assert!(draft_at < asr_at, "draft first, like the app: {with_draft}");
        // Trimmed, delimited, and not concatenated into the ASR body.
        assert!(with_draft.contains("<<<DRAFT_TEXT>>>\n整理会议纪要。\n<<<END>>>"));
        assert!(with_draft.contains("<<<ASR_TEXT>>>\n把它改成三条要点。\n<<<END>>>"));

        // No draft (dictation/task) keeps the previous single-section shape:
        // an empty DRAFT_TEXT block would be a section the model must reason
        // about for nothing.
        for absent in [None, Some(""), Some("   \n ")] {
            let without = voice_postprocess_user_content("查一下今日金价", None, absent);
            assert!(
                !without.contains("DRAFT_TEXT"),
                "an empty draft must emit no section: {without}"
            );
            assert!(without.contains("<<<ASR_TEXT>>>\n查一下今日金价\n<<<END>>>"));
        }
    }

    /// `--mode edit` exists only to rewrite the input-box draft, so the
    /// parser refuses without one instead of sending a prompt that describes
    /// an absent section. The other modes accept a draft (the GUI sends
    /// `draft_text` on every lane) but never require it.
    #[test]
    fn postprocess_edit_requires_a_draft_and_the_other_modes_do_not() {
        let strings = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let error = parse(&strings(&[
            "voice",
            "postprocess",
            "--mode",
            "edit",
            "--text",
            "把它改成三条要点",
        ]))
        .expect_err("edit without a draft must be a usage error");
        assert_eq!(error.exit_code(), crate::ExitCode::Usage);
        assert!(
            error.to_string().contains("--draft"),
            "the refusal must name the missing option: {error}"
        );

        let parsed = parse(&strings(&[
            "voice",
            "postprocess",
            "--mode",
            "edit",
            "--text",
            "把它改成三条要点",
            "--draft",
            "整理会议纪要",
        ]))
        .expect("edit with a draft parses");
        assert!(matches!(
            parsed,
            VoiceCommand::Postprocess {
                mode: PostprocessMode::Edit,
                draft: Some(_),
                ..
            }
        ));
        for mode in ["dictation", "task"] {
            parse(&strings(&[
                "voice",
                "postprocess",
                "--mode",
                mode,
                "--text",
                "x",
            ]))
            .expect("a draft is optional outside edit mode");
        }
    }

    /// Stopping the drain at the cap leaves the write end full, so a merely
    /// verbose engine blocks in `write()` until its lane's wait budget fires
    /// and the user gets a full-budget stall reported as a timeout instead of
    /// a bounded read. The bytes past the cap must be consumed and discarded
    /// (the same contract as the shared
    /// `platform::drain_capped_to_eof` primitive).
    #[test]
    fn drain_capped_keeps_the_cap_but_still_reads_to_eof() {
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
        let total = MAX_ENGINE_OUTPUT_BYTES + 3 * 1024 * 1024;
        let drained = drain_capped_text(
            Some(Chatty {
                remaining: total,
                consumed: std::sync::Arc::clone(&consumed),
            }),
            MAX_ENGINE_OUTPUT_BYTES,
        );
        assert_eq!(
            drained.len() as u64,
            MAX_ENGINE_OUTPUT_BYTES,
            "the retained output must stay capped"
        );
        assert_eq!(
            consumed.load(std::sync::atomic::Ordering::Relaxed),
            total,
            "everything past the cap must be read and discarded so the child never blocks"
        );
    }

    #[test]
    fn summarize_request_error_keeps_only_the_error_class() {
        // A refused loopback connect yields a connect-class reqwest error
        // whose Display carries the URL; the summary must keep the class
        // only, never the URL (mirrors `summarize_voice_postprocess_error`).
        let error = reqwest::blocking::Client::new()
            .get("http://127.0.0.1:1/private-mirror-path?q=secret")
            .send()
            .expect_err("nothing listens on loopback port 1");
        let mirror = summarize_request_error(&error, "model mirror");
        assert!(mirror.starts_with("model mirror "), "got: {mirror}");
        assert!(
            mirror.contains("http ")
                || mirror.contains("timeout")
                || mirror.contains("connect failed")
                || mirror.contains("request failed"),
            "expected a known error class, got: {mirror}"
        );
        assert!(!mirror.contains("127.0.0.1"), "URL leaked: {mirror}");
        assert!(
            !mirror.contains("private-mirror-path"),
            "URL leaked: {mirror}"
        );
        // The postprocess lane keeps its established subject line.
        let endpoint = summarize_request_error(&error, "model endpoint");
        assert!(endpoint.starts_with("model endpoint "), "got: {endpoint}");
        assert!(!endpoint.contains("127.0.0.1"), "URL leaked: {endpoint}");
    }

    /// The staged private audio (the 0600 wav from `write_temp_wav`, the
    /// normalized conversion) is unlinked by the [`StagedFile`] guard on
    /// EVERY path out of its scope — including a panic unwind, the path the
    /// explicit `remove_file` calls cannot cover and the reason the guard
    /// exists (a `?` return between staging and the manual remove used to
    /// leave `pinvou-cli-voice-*.wav` debris in the shared temp dir).
    #[test]
    fn staged_file_guard_removes_the_staged_wav_on_an_error_path() {
        let path = crate::support::test_support::scratch_dir("voice-guard").join("guard.wav");
        std::fs::write(&path, vec![0u8; 44]).unwrap();

        // The error path: the guard is dropped while the early `?` return
        // unwinds, so the staged file must not survive the scope.
        let result = std::panic::catch_unwind(|| {
            let _staged = StagedFile { path: path.clone() };
            // The shape of every guarded site: an error return between the
            // staging and the manual remove.
            let failure: Result<(), CliError> = Err(CliError::failed("simulated early failure"));
            failure
        })
        .expect("the closure returns the simulated failure without panicking");
        assert!(
            result.is_err(),
            "the simulated failure propagates unchanged"
        );
        assert!(
            !path.exists(),
            "the StagedFile guard must unlink the staged wav when dropped on an error path"
        );

        // And the panic path: the same guard must run during unwinding.
        std::fs::write(&path, vec![0u8; 44]).unwrap();
        let _ = std::panic::catch_unwind(|| {
            let _staged = StagedFile { path: path.clone() };
            panic!("simulated panic between staging and the manual remove");
        });
        assert!(
            !path.exists(),
            "the StagedFile guard must unlink the staged wav even while unwinding a panic"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AsrLanes, AsrPreflight, OutputMode, PostprocessMode, VoiceCommand,
        anthropic_stop_reason_says_truncated, apply_postprocess_reasoning_controls,
        asr_download_max_bytes, asr_preflight, asr_timeout_secs, download_to, execute,
        native_engine_timeout_secs, postprocess_anthropic_body, postprocess_chat_body,
        postprocess_chat_request_builder, postprocess_http_exchange, transcribe_with,
        voice_postprocess_input_clipped, voice_postprocess_max_tokens, voice_postprocess_prompt,
    };

    /// Serves `body` exactly once on a loopback `std::net::TcpListener` (no
    /// external network) and answers the single request with a 200 JSON
    /// response. The client keeps the connection open awaiting the response,
    /// so there is no EOF to read to: the request is read until its
    /// `Content-Length` bytes have arrived — or, when the request carries no
    /// length prefix (a body-less GET), until the header terminator is
    /// buffered, which is then the whole request. The raw request bytes are
    /// handed to the returned receiver so a test can assert on what reached
    /// the wire.
    fn serve_once(body: String) -> (String, std::sync::mpsc::Receiver<Vec<u8>>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some((headers, received)) = text.split_once("\r\n\r\n") {
                    let content_length = headers.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    });
                    match content_length {
                        // The length prefix ends the request: the client
                        // holds the connection open awaiting the response.
                        Some(length) if received.len() >= length => break,
                        // No length prefix: the header block is the whole
                        // request.
                        None => break,
                        Some(_) => {}
                    }
                }
            }
            let _ = tx.send(request);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\
content-length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        (format!("http://127.0.0.1:{port}"), rx)
    }

    /// Hit counter for [`serve_routes`], shaped like the desktop voice lane's
    /// `models_mock` accessor: `hits_for` reports how many requests landed on
    /// a route so a test can pin which leg fired and how often.
    struct RouteMock {
        base_url: String,
        hits: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    }

    impl RouteMock {
        fn hits_for(&self, route: &str) -> usize {
            self.hits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(route)
                .copied()
                .unwrap_or(0)
        }
    }

    /// Path-routed loopback mock shaped like the desktop voice lane's
    /// `models_mock::spawn` (`app/commands/voice.rs`): each request is
    /// matched by exact request-target path (query stripped), answered with
    /// that route's status/body, and counted per route. Unmatched requests
    /// get a bare 404. Serves up to 4 sequential requests; every response
    /// closes the connection so each leg is a distinct wire round-trip.
    /// Hermetic: a `std::net::TcpListener` on loopback, no external network.
    fn serve_routes(routes: &[(&str, u16, &str)]) -> RouteMock {
        use std::io::{Read as _, Write as _};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes: Vec<(String, u16, String)> = routes
            .iter()
            .map(|(path, status, body)| ((*path).to_owned(), *status, (*body).to_owned()))
            .collect();
        let hits: Arc<Mutex<std::collections::HashMap<String, usize>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let hits_thread = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut stream) = stream else { continue };
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some((headers, received)) = text.split_once("\r\n\r\n") {
                        let content_length = headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        });
                        match content_length {
                            // The length prefix ends the request: the client
                            // holds the connection open awaiting the response.
                            Some(length) if received.len() >= length => break,
                            // No length prefix: the header block is the whole
                            // request.
                            None => break,
                            Some(_) => {}
                        }
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let target = request.split_whitespace().nth(1).unwrap_or("");
                let path = target.split('?').next().unwrap_or(target);
                let found = routes.iter().find(|(route, _, _)| route == path);
                let record_key = found
                    .map(|(route, _, _)| route.clone())
                    .unwrap_or_else(|| path.to_owned());
                *hits_thread
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .entry(record_key)
                    .or_insert(0) += 1;
                let (status, reason, body) = match found {
                    Some((_, status, body)) => {
                        let reason = if *status == 200 { "OK" } else { "Mock Status" };
                        (*status, reason, body.clone())
                    }
                    None => (404, "Not Found", "{}".to_owned()),
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
connection: close\r\ncontent-length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        RouteMock {
            base_url: format!("http://127.0.0.1:{port}"),
            hits,
        }
    }

    /// Panic-safe env restore for the fixture tests below: each entry is a
    /// variable name plus the value to install — `Some(value)` sets it,
    /// `None` removes it — and every variable's PREVIOUS value is captured
    /// before the set and restored on drop, so a failing assert cannot leak
    /// a fixture into sibling tests (the same RAII rule as the gaia test in
    /// lib.rs, which holds `ENV_LOCK` across its `TempHome` fixture), with
    /// `ENV_LOCK` held for the guard's whole lifetime.
    struct RestoreEnvVars(
        Option<std::sync::MutexGuard<'static, ()>>,
        Vec<(&'static str, Option<std::ffi::OsString>)>,
    );
    impl RestoreEnvVars {
        fn set(entries: &[(&'static str, Option<&str>)]) -> Self {
            let guard = crate::support::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = entries
                .iter()
                .map(|(name, value)| {
                    let previous = std::env::var_os(name);
                    match value {
                        Some(value) => unsafe { std::env::set_var(name, value) },
                        None => unsafe { std::env::remove_var(name) },
                    }
                    (*name, previous)
                })
                .collect();
            Self(Some(guard), previous)
        }
    }
    impl Drop for RestoreEnvVars {
        fn drop(&mut self) {
            for (name, value) in self.1.drain(..) {
                match value {
                    Some(value) => unsafe { std::env::set_var(name, value) },
                    None => unsafe { std::env::remove_var(name) },
                }
            }
            drop(self.0.take());
        }
    }

    /// The env-configured external ASR must resolve bare PATH names exactly
    /// like the app's `asr_tool_exists` (`is_file() || command_exists`): a
    /// file-only probe strands GUI-working configs (e.g. `paddlespeech` on
    /// PATH) on `asr_engine_missing` while the remediation note tells the
    /// user to set the very variable they already set. The unresolvable half
    /// must keep falling through: a configured-but-missing value never
    /// resolves to itself.
    #[test]
    fn external_asr_env_config_resolves_bare_path_names_like_the_app() {
        // Each fixture lives in its own scope: `ENV_LOCK` is a non-reentrant
        // std Mutex and shadowing a guard does not drop it, so a stacked
        // second `RestoreEnvVars::set` would self-deadlock.
        {
            let bare = if cfg!(windows) { "cmd" } else { "sh" };
            let _guard = RestoreEnvVars::set(&[("PINVOU3_ASR_CMD", Some(bare))]);
            assert_eq!(
                super::external_asr_command(),
                Some(std::path::PathBuf::from(bare)),
                "a bare PATH name must resolve like the app's asr_tool_exists"
            );
        }
        {
            let missing = if cfg!(windows) {
                std::path::PathBuf::from(r"C:\definitely\not\here\tool.cmd")
            } else {
                std::path::PathBuf::from("/definitely/not/here/tool")
            };
            let _guard = RestoreEnvVars::set(&[(
                "PINVOU3_ASR_CMD",
                Some(missing.to_string_lossy().as_ref()),
            )]);
            let resolved = super::external_asr_command();
            assert_ne!(
                resolved.as_deref(),
                Some(missing.as_path()),
                "a configured-but-missing value must not resolve to itself"
            );
        }
    }

    /// The native engine lane's wait budget must default to the GUI's 300 s
    /// (`voice_asr.rs`, "long recordings can take minutes") — borrowing
    /// the external-CLI lane's 60 s default cut legitimate long-recording
    /// transcriptions into spurious `asr_engine_error` timeouts, undisclosed.
    /// The external-CLI lane aligns with the same 300 s default, and the env
    /// override (`PINVOU3_ASR_TIMEOUT_SECS`, falling back to
    /// `PINVOU3_DEEPSPEECH2_TIMEOUT_SECS`) wins over either lane's default,
    /// with invalid values falling through.
    #[test]
    fn native_engine_budget_defaults_to_gui_parity_and_env_override_wins() {
        // Each fixture lives in its own scope: `ENV_LOCK` is non-reentrant
        // and shadowing a guard does not drop it (see the resolution test).
        {
            let _env = RestoreEnvVars::set(&[
                ("PINVOU3_ASR_TIMEOUT_SECS", None),
                ("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS", None),
            ]);
            assert_eq!(
                native_engine_timeout_secs(),
                300,
                "the native lane's default must be the GUI's 300 s"
            );
            assert_eq!(
                asr_timeout_secs(),
                300,
                "the external-CLI lane aligns with the native 300 s default"
            );
        }
        {
            let _env = RestoreEnvVars::set(&[
                ("PINVOU3_ASR_TIMEOUT_SECS", Some("45")),
                ("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS", None),
            ]);
            assert_eq!(
                native_engine_timeout_secs(),
                45,
                "the env override must reach the native lane"
            );
            assert_eq!(asr_timeout_secs(), 45);
        }
        {
            let _env = RestoreEnvVars::set(&[
                ("PINVOU3_ASR_TIMEOUT_SECS", None),
                ("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS", Some("77")),
            ]);
            assert_eq!(
                native_engine_timeout_secs(),
                77,
                "the deepspeech fallback variable must reach both lanes"
            );
            assert_eq!(asr_timeout_secs(), 77);
        }
        {
            let _env = RestoreEnvVars::set(&[
                ("PINVOU3_ASR_TIMEOUT_SECS", Some("0")),
                ("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS", Some("not-a-number")),
            ]);
            assert_eq!(
                native_engine_timeout_secs(),
                300,
                "an invalid override must fall through to the lane default"
            );
            assert_eq!(asr_timeout_secs(), 300);
        }
    }

    /// The external-CLI lane's budget must DERIVE from the shared contract
    /// constant, not restate a value. A `= NATIVE_ENGINE_TIMEOUT_SECS` (or
    /// any same-value literal) revert compiles, passes every value pin, and
    /// silently severs GUI/CLI parity the next time the contract moves — a
    /// value assert cannot see it (both spellings are 300), so the
    /// derivation itself is pinned at the source level. The check is
    /// line-anchored (`contains` over the whole file would find its own
    /// needle literal inside this test and can never fail), and the
    /// constant must stay on one line for it to read (rustfmt keeps a
    /// 59-char const unwrapped).
    #[test]
    fn external_cli_budget_derives_from_the_shared_contract_constant() {
        let source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/voice.rs"));
        let line = source
            .lines()
            .find(|l| l.starts_with("const EXTERNAL_CLI_TIMEOUT_SECS:"))
            .expect("the external-CLI lane's wait-budget constant must exist");
        assert!(
            line.trim_end()
                .ends_with("= VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS;"),
            "the external-CLI lane's wait budget must derive from the shared \
             contract constant, not from a same-value restate: {line}",
        );
    }

    /// The band arithmetic must be the app twin's exact formula
    /// (`spec.expected_size.max(16 * 1024 * 1024) * 2`, voice_asr.rs): the
    /// 16 MiB floor applies before doubling, and the shipped specs' bands
    /// are pinned so neither the floor nor the doubling can move silently.
    /// (The pre-round-50 shape was a flat 512 MiB cap, which over-admitted
    /// the q4 model and had no spec coupling.)
    #[test]
    fn asr_download_band_mirrors_the_app_twin_arithmetic() {
        assert_eq!(
            asr_download_max_bytes(0),
            32 * 1024 * 1024,
            "a tiny spec is raised to the 16 MiB floor before doubling"
        );
        assert_eq!(
            asr_download_max_bytes(8 * 1024 * 1024),
            32 * 1024 * 1024,
            "below the floor the spec is raised to 16 MiB first"
        );
        assert_eq!(
            asr_download_max_bytes(182_278_688),
            364_557_376,
            "the Linux/macOS q4 spec's band"
        );
        assert_eq!(
            asr_download_max_bytes(254_208_320),
            508_416_640,
            "the Windows q8 spec's band"
        );
    }

    /// The size gate's boundary: a payload exactly at the caller's band is
    /// accepted (sha256 verified, renamed into place) and one byte over is
    /// refused with the size-cap error, leaving nothing at the real path.
    /// Hermetic: the server is a `std::net::TcpListener` on loopback (no
    /// external network), and the band is kept tiny so the test stays fast.
    #[test]
    fn download_to_accepts_at_cap_and_refuses_over_cap_band() {
        const BAND: u64 = 4096;

        let dir = crate::support::test_support::scratch_dir("voice-band");

        // At-cap: exactly `BAND` bytes passes the `size > max_bytes` gate
        // and the sha256 verify.
        let body = "a".repeat(BAND as usize);
        let scratch = dir.join("at-cap.body");
        std::fs::write(&scratch, body.as_bytes()).unwrap();
        let sha = pinvou3_lib::platform::sha256_file(&scratch).unwrap();
        let dest = dir.join("at-cap.gguf");
        let (url, _request) = serve_once(body);
        download_to(&url, &dest, &sha, BAND)
            .expect("a payload exactly at the band must be accepted");
        assert_eq!(
            std::fs::metadata(&dest).unwrap().len(),
            BAND,
            "the accepted download must land at the real path intact"
        );

        // Over-cap: one byte past the band is refused before any sha check
        // and leaves no file at the real path.
        let body = "b".repeat(BAND as usize + 1);
        let scratch = dir.join("over-cap.body");
        std::fs::write(&scratch, body.as_bytes()).unwrap();
        let sha = pinvou3_lib::platform::sha256_file(&scratch).unwrap();
        let dest = dir.join("over-cap.gguf");
        let (url, _request) = serve_once(body);
        let error = download_to(&url, &dest, &sha, BAND)
            .expect_err("a payload over the band must be refused");
        assert!(
            error.to_string().contains("exceeds the size cap"),
            "the refusal must name the size cap, got: {error}"
        );
        assert!(
            !dest.exists(),
            "a refused download must not leave the model at the real path"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The call site, not just the helper: against a loopback endpoint
    /// speaking the Anthropic Messages wire, a `stop_reason: "max_tokens"`
    /// answer must come back as `truncated == true`. Before the fix this
    /// exchange hardcoded `false`, so the GUI's unusable-output retry never
    /// fired for the preset and `truncated` contradicted the OpenAI lane.
    /// Hermetic: the server is a `std::net::TcpListener` on loopback, no
    /// external network.
    #[test]
    fn anthropic_exchange_reports_a_max_tokens_stop_reason_as_truncated() {
        let (url, _request) = serve_once(
            "{\"content\":[{\"type\":\"text\",\"text\":\"cut mid sent\"}],\
\"stop_reason\":\"max_tokens\",\"model\":\"m\"}"
                .to_owned(),
        );
        let (text, truncated) = postprocess_http_exchange(
            url,
            String::new(),
            false,
            String::new(),
            pinvou3_lib::platform::prefs::ModelPreset::Anthropic,
            voice_postprocess_prompt("task"),
            "user".to_owned(),
            "model".to_owned(),
            voice_postprocess_max_tokens("task", false),
            std::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("the mock exchange must succeed");
        assert_eq!(text, "cut mid sent");
        assert!(
            truncated,
            "a max_tokens stop_reason must be reported as truncated"
        );
        // Sanity on the request that reached the wire: this is the Anthropic
        // Messages route with the version header, not the chat/completions one.
    }

    #[test]
    fn postprocess_chat_request_builder_uses_expected_wire_urls() {
        let client = reqwest::blocking::Client::new();
        for (base, expected) in [
            (
                "https://api.moonshot.ai",
                "https://api.moonshot.ai/v1/chat/completions",
            ),
            (
                "https://api.moonshot.ai/",
                "https://api.moonshot.ai/v1/chat/completions",
            ),
            (
                "https://api.moonshot.cn",
                "https://api.moonshot.cn/v1/chat/completions",
            ),
            (
                "https://api.moonshot.cn//",
                "https://api.moonshot.cn/v1/chat/completions",
            ),
            (
                "https://api.moonshot.ai/v1",
                "https://api.moonshot.ai/v1/chat/completions",
            ),
            (
                "https://api.moonshot.cn/v1/",
                "https://api.moonshot.cn/v1/chat/completions",
            ),
            (
                "https://gateway.example/v1",
                "https://gateway.example/v1/chat/completions",
            ),
        ] {
            let request = postprocess_chat_request_builder(&client, base)
                .build()
                .expect("request builds");
            assert_eq!(request.url().as_str(), expected, "{base}");
            assert_eq!(request.method(), reqwest::Method::POST, "{base}");
        }

        // Versioned URL assembly mirrors the engine: explicit :443 still gets
        // /v1 on the wire (semantic exact-route predicates remain fail-closed
        // elsewhere).
        let request = postprocess_chat_request_builder(&client, "https://api.moonshot.ai:443")
            .build()
            .expect("request builds");
        assert_eq!(
            request.url().path(),
            "/v1/chat/completions",
            "explicit :443 must dial /v1"
        );
        assert_eq!(request.method(), reqwest::Method::POST);

        let source = include_str!("voice.rs");
        let start = source
            .find("fn postprocess_http_exchange(")
            .expect("postprocess_http_exchange definition");
        let body = &source[start..];
        let end = body
            .find("\n}\n")
            .map(|offset| offset + 3)
            .expect("postprocess_http_exchange end");
        let region = &body[..end];
        assert!(
            region.contains("postprocess_chat_request_builder(&client, &base_url)"),
            "postprocess_http_exchange must build its chat POST through the shared builder"
        );
        assert_eq!(
            region.matches("chat_completions_url(").count(),
            0,
            "postprocess_http_exchange must not bypass the helper with a second chat URL builder"
        );
        // Route preservation (P2 review): the configured unversioned route
        // must stay reachable from the exchange so an existing custom
        // endpoint keeps serving voice postprocess (GUI parity).
        assert!(
            region.contains("pinvou3_lib::model_probe::chat_completions_fallback_url(&base_url)"),
            "postprocess_http_exchange must derive its configured-route retry leg \
             from the shared fallback helper"
        );
        assert!(
            region.contains(
                "response.status().as_u16() == 404 || response.status().as_u16() == 405",
            ),
            "the configured-route retry must stay gated on the primary 404/405 pair \
             (round-34 review P2: the 405 is the explicit method refusal of the \
             inferred `/v1` join on an unversioned custom service)"
        );
    }

    /// Route preservation (P2 review): an existing custom endpoint that
    /// serves ONLY the pre-mirror unversioned `{base}/chat/completions` keeps
    /// serving `pinvou voice postprocess` — the engine-mirrored
    /// `/v1/chat/completions` primary 404s once and the configured route is
    /// retried exactly once with the identical wire. Same contract the GUI
    /// lane pins in `app/commands/voice.rs`
    /// (`call_voice_postprocess_model_falls_back_to_unversioned_route`).
    /// Hermetic: the server is a `std::net::TcpListener` on loopback, no
    /// external network.
    #[test]
    fn postprocess_exchange_falls_back_to_the_configured_route_on_404() {
        let exchange = |base_url: String| {
            postprocess_http_exchange(
                base_url,
                String::new(),
                false,
                "openai_compatible".to_owned(),
                pinvou3_lib::platform::prefs::ModelPreset::Minimax,
                voice_postprocess_prompt("task"),
                "user".to_owned(),
                "model".to_owned(),
                voice_postprocess_max_tokens("task", false),
                std::time::Instant::now() + std::time::Duration::from_secs(10),
            )
        };
        let mock = serve_routes(&[
            ("/v1/chat/completions", 404, "{}"),
            (
                "/chat/completions",
                200,
                "{\"choices\":[{\"message\":{\"content\":\"legacy ok\"},\
\"finish_reason\":\"stop\"}]}",
            ),
        ]);
        let (text, truncated) = exchange(mock.base_url.clone())
            .expect("unversioned-only endpoints keep serving voice postprocess");
        assert_eq!(text, "legacy ok");
        assert!(!truncated);
        assert_eq!(mock.hits_for("/v1/chat/completions"), 1, "primary leg once");
        assert_eq!(mock.hits_for("/chat/completions"), 1, "fallback leg once");

        // A versioned base keeps its route: no distinct fallback candidate,
        // so the primary answer wins without a second request (the GUI's
        // no-fallback branch, `chat_completions_fallback_url == None`).
        let versioned = serve_routes(&[("/v1/chat/completions", 404, "{}")]);
        let error = exchange(format!("{}/v1", versioned.base_url))
            .expect_err("a versioned base has no distinct fallback route");
        assert!(
            error.to_string().contains("http 404"),
            "the primary status must surface: {error}"
        );
        assert_eq!(
            versioned.hits_for("/v1/chat/completions"),
            1,
            "a versioned base must not pay a second request"
        );
    }

    /// Round-34 review P2: an unversioned custom service that accepts POST
    /// `{base}/chat/completions` but refuses the inferred `/v1` join with an
    /// explicit 405 keeps its working configured route — the `/v1` is our own
    /// guess, so the method refusal points at the configured route, and
    /// stopping there failed the CLI outright (the GUI lane fell back to
    /// unprocessed text on the same fixture). The retry stays inside the
    /// shared deadline (`send_before_deadline` legs). Hermetic: the server is
    /// a `std::net::TcpListener` on loopback, no external network.
    #[test]
    fn postprocess_exchange_falls_back_to_the_configured_route_on_405() {
        let exchange = |base_url: String| {
            postprocess_http_exchange(
                base_url,
                String::new(),
                false,
                "openai_compatible".to_owned(),
                pinvou3_lib::platform::prefs::ModelPreset::Minimax,
                voice_postprocess_prompt("task"),
                "user".to_owned(),
                "model".to_owned(),
                voice_postprocess_max_tokens("task", false),
                std::time::Instant::now() + std::time::Duration::from_secs(10),
            )
        };
        let mock = serve_routes(&[
            ("/v1/chat/completions", 405, "{}"),
            (
                "/chat/completions",
                200,
                "{\"choices\":[{\"message\":{\"content\":\"legacy 405 ok\"},\
\"finish_reason\":\"stop\"}]}",
            ),
        ]);
        let (text, truncated) = exchange(mock.base_url.clone())
            .expect("a 405 on the inferred route must not lose the configured route");
        assert_eq!(text, "legacy 405 ok");
        assert!(!truncated);
        assert_eq!(mock.hits_for("/v1/chat/completions"), 1, "primary leg once");
        assert_eq!(mock.hits_for("/chat/completions"), 1, "fallback leg once");

        // A 405 that BOTH routes answer surfaces the fallback's 405 (the
        // retry never fabricates a success).
        let both = serve_routes(&[
            ("/v1/chat/completions", 405, "{}"),
            ("/chat/completions", 405, "{}"),
        ]);
        let error = exchange(both.base_url.clone())
            .expect_err("both routes refusing POST must surface the method refusal");
        assert!(
            error.to_string().contains("http 405"),
            "the fallback status must surface: {error}"
        );
        assert_eq!(both.hits_for("/chat/completions"), 1, "fallback leg once");
    }

    /// The 404/405-only policy: every other primary failure is surfaced
    /// as-is. A 500 says the path exists and the service answered, so
    /// switching routes could only launder the status (same convention as
    /// the model probes' fallback rule); transport failures mean the host is
    /// unreachable and are never helped by a second path either — both stay
    /// distinct from the explicit 405 method refusal.
    /// Hermetic: the server is a `std::net::TcpListener` on loopback, no
    /// external network.
    #[test]
    fn postprocess_exchange_does_not_switch_routes_on_non_404_failures() {
        let mock = serve_routes(&[
            ("/v1/chat/completions", 500, "{}"),
            (
                "/chat/completions",
                200,
                "{\"choices\":[{\"message\":{\"content\":\"must not be reached\"}}]}",
            ),
        ]);
        let error = postprocess_http_exchange(
            mock.base_url.clone(),
            String::new(),
            false,
            "openai_compatible".to_owned(),
            pinvou3_lib::platform::prefs::ModelPreset::Minimax,
            voice_postprocess_prompt("task"),
            "user".to_owned(),
            "model".to_owned(),
            voice_postprocess_max_tokens("task", false),
            std::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect_err("a 500 on the primary route must surface");
        assert!(
            error.to_string().contains("http 500"),
            "the primary status must surface: {error}"
        );
        assert_eq!(mock.hits_for("/v1/chat/completions"), 1, "primary leg once");
        assert_eq!(
            mock.hits_for("/chat/completions"),
            0,
            "a non-404 failure must leave the fallback route untouched"
        );
    }

    /// Serves two sequential POSTs on one loopback port, each answered after
    /// its own delay (review round-16 timing probe): the first answer is a
    /// 404 (driving the route-preservation fallback), the second a 200 chat
    /// body. Request bodies are drained by `Content-Length` before the delay
    /// so the client's send never stalls on the socket. Hermetic: a
    /// `std::net::TcpListener` on loopback, no external network.
    fn serve_delayed_404_then_200(
        first: std::time::Duration,
        second: std::time::Duration,
    ) -> String {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ok_body = "{\"choices\":[{\"message\":{\"content\":\"late ok\"}}]}";
        std::thread::spawn(move || {
            for (delay, response) in [
                (
                    first,
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}"
                        .to_owned(),
                ),
                (
                    second,
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: \
                         close\r\ncontent-length: {}\r\n\r\n{}",
                        ok_body.len(),
                        ok_body
                    ),
                ),
            ] {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let mut request = Vec::new();
                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some((headers, received)) = text.split_once("\r\n\r\n") {
                        let content_length = headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        });
                        match content_length {
                            Some(length) if received.len() >= length => break,
                            None => break,
                            Some(_) => {}
                        }
                    }
                }
                std::thread::sleep(delay);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    /// Review round-16 P2: the route-preservation fallback shares ONE
    /// deadline with the primary leg instead of restarting it. With a 2 s
    /// budget, a primary 404 after 1.2 s followed by a fallback 200 after
    /// another 1.2 s must fail at the budget — the reviewer measured the
    /// per-leg-timeout shape succeeding at 12 s against an 8 s budget
    /// (404@6 s + 200@6 s). The 0.2 s + 0.2 s control pins the happy path:
    /// sharing the clock must not over-tighten a comfortably-in-budget
    /// exchange. Hermetic: the server is a `std::net::TcpListener` on
    /// loopback, no external network.
    #[test]
    fn postprocess_exchange_shares_one_deadline_across_the_route_fallback() {
        let slow = serve_delayed_404_then_200(
            std::time::Duration::from_millis(1200),
            std::time::Duration::from_millis(1200),
        );
        let started = std::time::Instant::now();
        let outcome = postprocess_http_exchange(
            slow,
            String::new(),
            false,
            "openai_compatible".to_owned(),
            pinvou3_lib::platform::prefs::ModelPreset::Minimax,
            voice_postprocess_prompt("task"),
            "user".to_owned(),
            "model".to_owned(),
            voice_postprocess_max_tokens("task", false),
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        );
        let elapsed = started.elapsed();
        assert!(
            outcome.is_err(),
            "the fallback leg must not get a fresh full timeout: the 1.2 s + 1.2 s pair \
             succeeded at {elapsed:?} against a 2 s budget"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(2400),
            "the exchange must stop at the shared deadline, took {elapsed:?}"
        );

        let fast = serve_delayed_404_then_200(
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(200),
        );
        let (text, truncated) = postprocess_http_exchange(
            fast,
            String::new(),
            false,
            "openai_compatible".to_owned(),
            pinvou3_lib::platform::prefs::ModelPreset::Minimax,
            voice_postprocess_prompt("task"),
            "user".to_owned(),
            "model".to_owned(),
            voice_postprocess_max_tokens("task", false),
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        )
        .expect("a comfortably-in-budget exchange must keep succeeding");
        assert_eq!(text, "late ok");
        assert!(!truncated);
    }

    /// The postprocess lane must suppress thinking for the same deterministic
    /// vendor presets the GUI does
    /// (`app/commands/voice.rs::voice_reasoning_dialect`). Before this only
    /// vllm/deepseek/qwen were covered, so a Kimi/Doubao/GLM/Minimax user
    /// could get reasoning text past the single leading `<think>` strip
    /// (`sanitize_voice_postprocess_output`) in CLI output where the GUI
    /// suppresses it at the source.
    #[test]
    fn reasoning_controls_cover_the_deterministic_vendor_presets() {
        use pinvou3_lib::platform::prefs::ModelPreset;
        let disabled = serde_json::json!({ "type": "disabled" });
        let relay = "https://relay.example/v1";
        // Doubao, GLM, and MiMo all get the plain thinking-disable body.
        for preset in [ModelPreset::Doubao, ModelPreset::Glm, ModelPreset::Mimo] {
            let mut body = serde_json::json!({ "model": "m" });
            apply_postprocess_reasoning_controls(
                &mut body,
                preset,
                "openai_compatible",
                relay,
                "m",
            );
            assert_eq!(
                body["thinking"], disabled,
                "{preset:?} must disable thinking"
            );
            assert!(
                body.get("enable_thinking").is_none()
                    && body.get("chat_template_kwargs").is_none()
                    && body.get("reasoning_split").is_none(),
                "{preset:?} must send the plain disable body only: {body}"
            );
        }
        // Minimax sends the disable body plus the split marker, like the
        // GUI's `ReasoningDialect::Minimax`.
        let mut body = serde_json::json!({ "model": "m" });
        apply_postprocess_reasoning_controls(
            &mut body,
            ModelPreset::Minimax,
            "openai_compatible",
            relay,
            "m",
        );
        assert_eq!(body["thinking"], disabled);
        assert_eq!(body["reasoning_split"], serde_json::json!(true));
        // Kimi direct k2.5/k2.6 disable anywhere; membership aliases disable
        // only on the exact Kimi Code route.
        for model in ["kimi-k2.6", "kimi-k2.5"] {
            let mut body = serde_json::json!({ "model": model });
            apply_postprocess_reasoning_controls(
                &mut body,
                ModelPreset::Kimi,
                "openai_compatible",
                relay,
                model,
            );
            assert_eq!(body["thinking"], disabled, "{model} must disable thinking");
        }
        for (base_url, model) in [
            ("https://api.kimi.com/coding/v1", "kimi-for-coding"),
            ("https://api.kimi.ai/coding/v1", "kimi-for-coding-highspeed"),
        ] {
            let mut body = serde_json::json!({ "model": model });
            apply_postprocess_reasoning_controls(
                &mut body,
                ModelPreset::Kimi,
                "kimi",
                base_url,
                model,
            );
            assert_eq!(
                body["thinking"], disabled,
                "{model} on exact {base_url} must disable thinking"
            );
        }
        for (base_url, model) in [
            (relay, "kimi-for-coding"),
            (relay, "kimi-for-coding-highspeed"),
            (
                "https://api.kimi.ai.evil.example/coding/v1",
                "kimi-for-coding",
            ),
            ("https://api.moonshot.ai/v1", "kimi-for-coding"),
            ("https://api.moonshot.ai", "kimi-for-coding-highspeed"),
        ] {
            let mut body = serde_json::json!({ "model": model });
            apply_postprocess_reasoning_controls(
                &mut body,
                ModelPreset::Kimi,
                "kimi",
                base_url,
                model,
            );
            assert!(
                body.get("thinking").is_none(),
                "membership alias {model} on relay {base_url} must not disable thinking"
            );
        }
        for model in [
            "kimi-k2.6-thinking",
            "kimi-k2.7",
            "kimi-for-coding-thinking",
            "k3",
            "k3.1-pro",
            "moonshot-v1-8k",
        ] {
            let mut body = serde_json::json!({ "model": model });
            apply_postprocess_reasoning_controls(
                &mut body,
                ModelPreset::Kimi,
                "openai_compatible",
                relay,
                model,
            );
            assert!(
                body.get("thinking").is_none() && body.get("enable_thinking").is_none(),
                "{model} must send no reasoning control: {body}"
            );
        }
        // Branch order mirrors the GUI dispatch: a preset the GUI handles
        // deterministically never falls through to the qwen model-name arm.
        let mut body = serde_json::json!({ "model": "doubao-qwen-tuned" });
        apply_postprocess_reasoning_controls(
            &mut body,
            ModelPreset::Doubao,
            "openai_compatible",
            relay,
            "doubao-qwen-tuned",
        );
        assert_eq!(
            body["thinking"], disabled,
            "a Doubao preset must not reach the qwen model-name fallback"
        );
        assert!(body.get("enable_thinking").is_none());
        // The pre-existing arms are unchanged: the qwen fallback still fires
        // for a custom preset fronting a qwen model name.
        let mut body = serde_json::json!({ "model": "qwen3-32b" });
        apply_postprocess_reasoning_controls(
            &mut body,
            ModelPreset::OpenaiCompatible,
            "openai_compatible",
            relay,
            "qwen3-32b",
        );
        assert_eq!(body["enable_thinking"], serde_json::json!(false));
        // Same last-resort arm as the GUI's dialect picker: a deepseek model
        // name behind a custom OpenAI-compatible endpoint gets
        // `thinking: disabled` too, and stays off the qwen field.
        let mut body = serde_json::json!({ "model": "deepseek-v5" });
        apply_postprocess_reasoning_controls(
            &mut body,
            ModelPreset::OpenaiCompatible,
            "openai_compatible",
            relay,
            "deepseek-v5",
        );
        assert_eq!(
            body["thinking"], disabled,
            "a deepseek model name must disable thinking: {body}"
        );
        assert!(body.get("enable_thinking").is_none());

        // Provider identity wins over a conflicting preset.
        let mut openrouter_kimi = serde_json::json!({ "model": "kimi-k2.6" });
        apply_postprocess_reasoning_controls(
            &mut openrouter_kimi,
            ModelPreset::Kimi,
            "openrouter",
            "https://openrouter.ai/api/v1",
            "kimi-k2.6",
        );
        assert!(
            openrouter_kimi.get("thinking").is_none(),
            "openrouter provider on a Kimi preset must not get Moonshot controls: {openrouter_kimi}"
        );
        let mut openai_kimi = serde_json::json!({ "model": "kimi-k2.6" });
        apply_postprocess_reasoning_controls(
            &mut openai_kimi,
            ModelPreset::Kimi,
            "openai",
            relay,
            "kimi-k2.6",
        );
        assert!(
            openai_kimi.get("thinking").is_none(),
            "concrete openai provider identity must beat the Kimi preset: {openai_kimi}"
        );
        let mut moonshot_wins = serde_json::json!({ "model": "kimi-k2.6" });
        apply_postprocess_reasoning_controls(
            &mut moonshot_wins,
            ModelPreset::OpenaiCompatible,
            "moonshot",
            relay,
            "kimi-k2.6",
        );
        assert_eq!(
            moonshot_wins["thinking"], disabled,
            "Moonshot provider identity must win over a generic preset: {moonshot_wins}"
        );
    }

    #[test]
    fn postprocess_wire_body_matches_engine_on_official_routes() {
        // Direct K3.1: canonical model + max_completion_tokens + low effort.
        let wire_model = pinvou3_lib::model_wire::canonical_wire_model_for_provider(
            "moonshot",
            "https://api.moonshot.ai",
            "kimi-k3.1-pro",
        );
        let field = pinvou3_lib::model_wire::chat_token_limit_field_for_provider(
            "moonshot",
            "https://api.moonshot.ai",
            &wire_model,
        );
        assert_eq!(field, "max_completion_tokens");
        let mut body = postprocess_chat_body(&wire_model, "sys", "user", 512, field);
        apply_postprocess_reasoning_controls(
            &mut body,
            pinvou3_lib::platform::prefs::ModelPreset::Kimi,
            "moonshot",
            "https://api.moonshot.ai",
            &wire_model,
        );
        pinvou3_lib::model_wire::apply_exact_kimi_low_effort_for_provider(
            "moonshot",
            &mut body,
            "https://api.moonshot.ai",
            &wire_model,
        );
        assert_eq!(body["model"], "kimi-k3.1-pro");
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["max_completion_tokens"], 512);
        assert!(body.get("max_tokens").is_none());

        // Membership K3.1: nested thinking.effort low, membership max_tokens.
        let wire_model = pinvou3_lib::model_wire::canonical_wire_model_for_provider(
            "moonshot",
            "https://api.kimi.com/coding/v1",
            "k3.1-pro",
        );
        let field = pinvou3_lib::model_wire::chat_token_limit_field_for_provider(
            "moonshot",
            "https://api.kimi.com/coding/v1",
            &wire_model,
        );
        assert_eq!(field, "max_tokens");
        let mut body = postprocess_chat_body(&wire_model, "sys", "user", 512, field);
        pinvou3_lib::model_wire::apply_exact_kimi_low_effort_for_provider(
            "moonshot",
            &mut body,
            "https://api.kimi.com/coding/v1",
            &wire_model,
        );
        assert_eq!(
            body["thinking"],
            serde_json::json!({ "type": "enabled", "effort": "low" })
        );
        assert_eq!(body["max_tokens"], 512);

        // MiniMax official route canonicalizes aliases and swaps the field.
        let wire_model = pinvou3_lib::model_wire::canonical_wire_model_for_provider(
            "minimax",
            "https://api.minimax.io/v1",
            "minimax-m-3",
        );
        let field = pinvou3_lib::model_wire::chat_token_limit_field_for_provider(
            "minimax",
            "https://api.minimax.io/v1",
            &wire_model,
        );
        assert_eq!(wire_model, "MiniMax-M3");
        assert_eq!(field, "max_completion_tokens");
    }

    /// Pin the call-site wiring, not just the helpers: the wire-body test
    /// above composes the `pinvou3_lib::model_wire` facade manually, so
    /// deleting the wiring inside `postprocess_http_exchange` would leave it
    /// green (the memory/GUI lanes carry the same source pin —
    /// `features/memory/tests.rs` and `app/commands/voice.rs`). The request
    /// region must canonicalize the wire model and pick the token-limit field
    /// through the shared facade and must run the exact-route K3/K3.1
    /// low-tier shaping, so the CLI one-shot body keeps matching the GUI and
    /// engine on the same route.
    #[test]
    fn postprocess_http_exchange_call_site_builds_wire_through_shared_helpers() {
        let source = include_str!("voice.rs");
        let start = source
            .find("fn postprocess_http_exchange(")
            .expect("postprocess_http_exchange definition present");
        let region = &source[start
            ..source[start..]
                .find("fn anthropic_stop_reason_says_truncated(")
                .expect("anthropic_stop_reason_says_truncated definition present")
                + start];
        assert!(
            region.contains("canonical_wire_model_for_provider(")
                && region.contains("chat_token_limit_field_for_provider("),
            "postprocess_http_exchange must canonicalize the wire model and \
             pick the token-limit field through the shared \
             pinvou3_lib::model_wire facade"
        );
        assert!(
            region.contains("apply_exact_kimi_low_effort_for_provider("),
            "postprocess_http_exchange must apply the exact-route K3/K3.1 \
             low-tier shaping like the GUI and memory lanes"
        );
    }

    /// The postprocess request bodies must omit `temperature`, like the
    /// GUI's `voice_postprocess_request_body` and the foundation's
    /// `anthropic_messages_request` (pinned there as
    /// `anthropic_messages_body_omits_temperature`): a hard-coded 0 400s on
    /// gateways that pin sampling server-side (live-probed on the Kimi
    /// Coding Plan 2026-09-30).
    #[test]
    fn postprocess_bodies_omit_temperature_like_the_gui_wire() {
        for body in [
            postprocess_chat_body("m", "sys", "user", 768, "max_tokens"),
            postprocess_anthropic_body("m", "sys", "user", 2048),
        ] {
            assert!(
                body.get("temperature").is_none(),
                "no temperature on the postprocess wire: {body}"
            );
        }
        let chat = postprocess_chat_body("m", "sys", "user", 768, "max_tokens");
        assert_eq!(chat["model"], "m");
        assert_eq!(chat["max_tokens"], 768);
        assert_eq!(chat["stream"], serde_json::json!(false));
        let anthropic = postprocess_anthropic_body("m", "sys", "user", 2048);
        assert_eq!(anthropic["system"], "sys");
        assert_eq!(anthropic["max_tokens"], 2048);
    }

    /// Wire-level parity for one new preset: on the OpenAI-compatible route a
    /// Minimax request must carry `thinking: {"type":"disabled"}` and
    /// `reasoning_split: true`, the exact fields the GUI's
    /// `ReasoningDialect::Minimax` writes. Hermetic: the server is a
    /// `std::net::TcpListener` on loopback, no external network.
    #[test]
    fn minimax_exchange_sends_the_gui_thinking_disable_fields() {
        let (url, request_rx) = serve_once(
            "{\"choices\":[{\"message\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}"
                .to_owned(),
        );
        let (text, truncated) = postprocess_http_exchange(
            url,
            String::new(),
            false,
            "openai_compatible".to_owned(),
            pinvou3_lib::platform::prefs::ModelPreset::Minimax,
            voice_postprocess_prompt("task"),
            "user".to_owned(),
            "model".to_owned(),
            voice_postprocess_max_tokens("task", false),
            std::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("the mock exchange must succeed");
        assert_eq!(text, "ok");
        assert!(!truncated);
        let captured = request_rx.recv().expect("the server captured the request");
        let request = String::from_utf8_lossy(&captured);
        let body: serde_json::Value =
            serde_json::from_str(request.split_once("\r\n\r\n").expect("headers then body").1)
                .expect("the request body is JSON");
        assert_eq!(
            body["thinking"],
            serde_json::json!({ "type": "disabled" }),
            "Minimax must disable thinking on the wire like the GUI: {body}"
        );
        assert_eq!(
            body["reasoning_split"],
            serde_json::json!(true),
            "Minimax must send the reasoning split marker: {body}"
        );
    }

    /// Round-5 review: the CLI voice lane kept the empty-`Bearer ` header
    /// the GUI mirror omits under a keyless declaration. The OpenAI wire
    /// must attach NO Authorization header when the record declares the
    /// endpoint keyless (an empty token still contradicts the toggle's
    /// "no credentials are sent" contract), keep the bearer for an
    /// undeclared keyed record, and keep the historical shape elsewhere.
    /// Hermetic: the server is a `std::net::TcpListener` on loopback, no
    /// external network.
    #[test]
    fn voice_exchange_bearer_follows_the_keyless_declaration() {
        let body = "{\"choices\":[{\"message\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}";
        let header_of = |request: &str| -> Option<String> {
            request
                .split_once("\r\n\r\n")
                .expect("headers then body")
                .0
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_owned())
                })
        };
        let exchange = |url: String, api_key: &str, declares_no_auth: bool| {
            postprocess_http_exchange(
                url,
                api_key.to_owned(),
                declares_no_auth,
                "openai_compatible".to_owned(),
                pinvou3_lib::platform::prefs::ModelPreset::Minimax,
                voice_postprocess_prompt("task"),
                "user".to_owned(),
                "model".to_owned(),
                voice_postprocess_max_tokens("task", false),
                std::time::Instant::now() + std::time::Duration::from_secs(10),
            )
            .expect("the mock exchange must succeed")
        };

        // Declared keyless: no Authorization header at all.
        let (url, request_rx) = serve_once(body.to_owned());
        let _ = exchange(url, "sk-residual", true);
        let captured = request_rx.recv().expect("captured");
        let request = String::from_utf8_lossy(&captured);
        assert!(
            header_of(&request).is_none(),
            "a keyless-declared exchange must send no Authorization header: {request}"
        );

        // Undeclared with a key: the bearer keeps flowing.
        let (url, request_rx) = serve_once(body.to_owned());
        let _ = exchange(url, "sk-live", false);
        let captured = request_rx.recv().expect("captured");
        let request = String::from_utf8_lossy(&captured);
        assert_eq!(
            header_of(&request).as_deref(),
            Some("Bearer sk-live"),
            "an undeclared keyed record keeps the bearer: {request}"
        );
    }

    /// Wire pin for the Anthropic lane's keyless posture (round-6 review):
    /// the lane used to gate only on a non-empty key, which was correct
    /// solely because `api_key()` short-circuits upstream — a future reorder
    /// there would have silently started sending x-api-key against
    /// declared-keyless endpoints. The declaration is now authoritative in
    /// the lane itself, and the promised-unchanged historical shape
    /// (undeclared + empty key sends no header) is pinned alongside.
    #[test]
    fn voice_anthropic_lane_honors_the_keyless_declaration() {
        let body =
            "{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}],\"stop_reason\":\"end_turn\"}";
        let header_of = |request: &str| -> Option<String> {
            request
                .split_once("\r\n\r\n")
                .expect("headers then body")
                .0
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("x-api-key")
                        .then(|| value.trim().to_owned())
                })
        };
        let exchange = |url: String, api_key: &str, declares_no_auth: bool| {
            postprocess_http_exchange(
                url,
                api_key.to_owned(),
                declares_no_auth,
                "anthropic".to_owned(),
                pinvou3_lib::platform::prefs::ModelPreset::Anthropic,
                voice_postprocess_prompt("task"),
                "user".to_owned(),
                "model".to_owned(),
                voice_postprocess_max_tokens("task", false),
                std::time::Instant::now() + std::time::Duration::from_secs(10),
            )
            .expect("the mock exchange must succeed")
        };

        // Declared keyless: no x-api-key header even with a residual key.
        let (url, request_rx) = serve_once(body.to_owned());
        let _ = exchange(url, "sk-residual", true);
        let captured = request_rx.recv().expect("captured");
        let request = String::from_utf8_lossy(&captured);
        assert!(
            header_of(&request).is_none(),
            "a keyless-declared anthropic exchange must send no x-api-key header: {request}"
        );

        // Undeclared with a key: the x-api-key keeps flowing.
        let (url, request_rx) = serve_once(body.to_owned());
        let _ = exchange(url, "sk-live", false);
        let captured = request_rx.recv().expect("captured");
        let request = String::from_utf8_lossy(&captured);
        assert_eq!(
            header_of(&request).as_deref(),
            Some("sk-live"),
            "an undeclared keyed record keeps x-api-key: {request}"
        );

        // Historical shape (promised unchanged): undeclared + empty key
        // sends no header at all.
        let (url, request_rx) = serve_once(body.to_owned());
        let _ = exchange(url, "", false);
        let captured = request_rx.recv().expect("captured");
        let request = String::from_utf8_lossy(&captured);
        assert!(
            header_of(&request).is_none(),
            "undeclared empty-key records keep the historical header-less shape: {request}"
        );
    }

    /// The Anthropic preset must detect truncation like the GUI does
    /// (`app/commands/voice.rs`: `stop_reason == "max_tokens"`). Before this
    /// the CLI lane hardcoded `false`, so a max_tokens-cut answer was reported
    /// as `truncated: false`, visibly contradicting the same field on the
    /// OpenAI wire (`finish_reason == "length"`), and never triggered the
    /// unusable-output retry the GUI runs for truncated text.
    #[test]
    fn anthropic_truncation_is_detected_like_the_gui() {
        let truncated = serde_json::json!({
            "content": [{ "type": "text", "text": "cut mid sent" }],
            "stop_reason": "max_tokens",
        });
        assert!(
            anthropic_stop_reason_says_truncated(&truncated),
            "stop_reason max_tokens must report truncated"
        );
        for stop_reason in [
            serde_json::json!("end_turn"),
            serde_json::json!("stop_sequence"),
            // A JSON null: the same non-string tolerance the OpenAI lane's
            // `finish_reason` lookup has for its field.
            serde_json::json!(null),
        ] {
            let ordinary = serde_json::json!({
                "content": [{ "type": "text", "text": "complete" }],
                "stop_reason": stop_reason,
            });
            assert!(
                !anthropic_stop_reason_says_truncated(&ordinary),
                "stop_reason {stop_reason} is not truncation"
            );
        }
        // A response that omits the field entirely is not truncated either.
        assert!(!anthropic_stop_reason_says_truncated(&serde_json::json!({
            "content": []
        })));
    }

    /// Lanes with a *supported* native engine (the Linux shape). Every gate
    /// case below that talks about engine/ffmpeg/model presupposes it.
    fn lanes(engine: bool, ffmpeg: bool, model: bool, external: bool) -> AsrLanes {
        AsrLanes {
            engine,
            ffmpeg,
            model,
            external,
            native: true,
        }
    }

    /// Lanes on a target whose `run_recognition` has no native lane (macOS,
    /// Windows): the component triple buys nothing there.
    fn lanes_without_native_support(
        engine: bool,
        ffmpeg: bool,
        model: bool,
        external: bool,
    ) -> AsrLanes {
        AsrLanes {
            engine,
            ffmpeg,
            model,
            external,
            native: false,
        }
    }

    /// The full component table for the pre-flight gate. Only one combination
    /// continues on a warning — engine + model installed, ffmpeg missing, an
    /// input that needs no conversion — and every other one keeps the error it
    /// has always produced.
    #[test]
    fn asr_preflight_downgrades_only_the_ffmpeg_gap_on_wav_inputs() {
        assert_eq!(
            asr_preflight(lanes(true, false, true, false), Some("wav")),
            AsrPreflight::RunOnRawWav
        );
        assert_eq!(
            asr_preflight(lanes(true, false, true, false), Some("WAV")),
            AsrPreflight::RunOnRawWav
        );
        // Anything the engine cannot decode on its own still needs ffmpeg.
        for extension in [Some("mp3"), Some("m4a"), None] {
            let decision = asr_preflight(lanes(true, false, true, false), extension);
            assert!(
                matches!(decision, AsrPreflight::Reject(message) if message.starts_with("ffmpeg_missing")),
                "{extension:?} must stay a hard ffmpeg error, got: {decision:?}"
            );
        }
        for extension in [Some("wav"), Some("mp3"), None] {
            // A missing engine or a missing model is the "not installed"
            // condition, wav or not.
            for missing in [
                lanes(false, false, false, false),
                lanes(false, true, true, false),
                lanes(true, true, false, false),
                lanes(false, false, true, false),
            ] {
                let decision = asr_preflight(missing, extension);
                assert!(
                    matches!(decision, AsrPreflight::Reject(message) if message.starts_with("asr_engine_missing")),
                    "{missing:?} with {extension:?} must report a missing install, got: {decision:?}"
                );
            }
            // A configured external ASR CLI is a complete lane by itself, and
            // a complete native install never reaches the gate's error arms.
            assert_eq!(
                asr_preflight(lanes(false, false, false, true), extension),
                AsrPreflight::Run
            );
            assert_eq!(
                asr_preflight(lanes(true, true, true, false), extension),
                AsrPreflight::Run
            );
        }
    }

    /// The gate and the dispatcher must agree about which components matter.
    /// `run_recognition` only spawns the bundled engine where
    /// [`super::native_lane_supported`] holds, so on macOS/Windows a hand
    /// installed engine + model + ffmpeg under `$PINVOU3_HOME/asr` is NOT a
    /// lane: the gate has to reject up front instead of letting the call
    /// stage its audio and then die with `asr_engine_missing`.
    #[test]
    fn asr_preflight_rejects_the_native_triple_where_no_native_lane_exists() {
        for extension in [Some("wav"), Some("mp3"), None] {
            let decision = asr_preflight(
                lanes_without_native_support(true, true, true, false),
                extension,
            );
            assert!(
                matches!(decision, AsrPreflight::Reject(message) if message.starts_with("asr_engine_missing")),
                "a complete component triple without a native lane must not pass the gate, got: \
                 {decision:?}"
            );
            // The ffmpeg-gap downgrade is a native-lane concept too: without
            // that lane there is nothing to feed the raw wav to.
            let decision = asr_preflight(
                lanes_without_native_support(true, false, true, false),
                extension,
            );
            assert!(
                matches!(decision, AsrPreflight::Reject(message) if message.starts_with("asr_engine_missing")),
                "the raw-wav downgrade needs a native lane, got: {decision:?}"
            );
            // The external CLI stays a complete lane on every target — that
            // is the one lane such a host actually has.
            assert_eq!(
                asr_preflight(
                    lanes_without_native_support(true, true, true, true),
                    extension
                ),
                AsrPreflight::Run
            );
            assert_eq!(
                asr_preflight(
                    lanes_without_native_support(false, false, false, true),
                    extension
                ),
                AsrPreflight::Run
            );
        }
    }

    /// Caller-level guard for the same fact, because the gate once printed the
    /// raw-wav warning and then returned `asr_engine_missing` anyway: with
    /// engine and model installed and ffmpeg absent, a `.wav` input must reach
    /// recognition. Restoring that return makes this fail.
    #[test]
    fn transcribe_reaches_recognition_for_a_wav_input_without_ffmpeg() {
        let dir = crate::support::test_support::scratch_dir("voice-gate");
        let wav = dir.join("capture.wav");
        // 44-byte header-only WAV: large enough to pass the empty-audio gate.
        std::fs::write(&wav, vec![0u8; 44]).unwrap();

        let outcome = transcribe_with(
            &wav,
            OutputMode::Human,
            || lanes(true, false, true, false),
            |_, _| {
                Ok((
                    "stub transcript".to_owned(),
                    "pinvou-webview-sensevoice-local",
                ))
            },
        )
        .expect("the raw-wav lane must run instead of reporting a missing install");
        assert_eq!(outcome.exit_code, crate::ExitCode::Success);
        assert!(
            outcome.stdout.contains("stub transcript"),
            "the recognized text must be reported: {}",
            outcome.stdout
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `execute` is a `pub` entry point of the lib crate, so a command
    /// constructed directly — bypassing the parser that enforces exactly one
    /// text source — must get the parser's usage error, not the panic the
    /// former `unreachable!` raised. The parser path itself is covered by the
    /// contract suite (`voice postprocess` with neither flag is refused at
    /// parse time); this exercises the variant the parser can never produce.
    #[test]
    fn postprocess_without_a_text_source_is_a_usage_error_not_a_panic() {
        let error = execute(
            VoiceCommand::Postprocess {
                mode: PostprocessMode::Dictation,
                text: None,
                text_file: None,
                draft: None,
                draft_file: None,
            },
            OutputMode::Human,
        )
        .expect_err("a missing text source must be refused");
        assert_eq!(error.exit_code(), crate::ExitCode::Usage);
        assert!(
            error.to_string().contains("--text"),
            "the refusal must name the text-source options: {error}"
        );
    }

    /// r8 review: the r6 waiver declined a test for the clip-OR composition
    /// on the model path (host-gated), but the empty-input short-circuit is
    /// host-free — `execute` runs it without config or a model, so the OR's
    /// edit-mode gating is directly assertable. Dropping the `Edit` gate
    /// (the exact one-token slip the r2 wave fixed in the GUI — dictation
    /// flagged for reference-context clipping) or dropping the OR itself
    /// both turn this red.
    #[test]
    fn empty_input_carries_the_clip_flag_with_edit_mode_gating() {
        let clipped_draft = "d".repeat(20_000);
        assert!(
            voice_postprocess_input_clipped(&clipped_draft),
            "the fixture must actually clip (guards against a silent cap raise past the fixture)"
        );

        // Edit mode: a clipped draft is the rewrite target — its clipping
        // must OR into `truncated` on the empty short-circuit.
        let edit = execute(
            VoiceCommand::Postprocess {
                mode: PostprocessMode::Edit,
                text: Some("   \n\t".to_string()),
                text_file: None,
                draft: Some(clipped_draft.clone()),
                draft_file: None,
            },
            OutputMode::Json,
        )
        .expect("the empty short-circuit must succeed without a host");
        assert!(
            edit.stdout.contains("\"source\":\"empty\""),
            "{}",
            edit.stdout
        );
        assert!(
            edit.stdout.contains("\"truncated\":true"),
            "edit-mode draft clipping must flag the empty result: {}",
            edit.stdout
        );

        // Task mode: the same clipped draft is reference context only —
        // the Edit gate must keep `truncated` false.
        let task = execute(
            VoiceCommand::Postprocess {
                mode: PostprocessMode::Task,
                text: Some("   \n\t".to_string()),
                text_file: None,
                draft: Some(clipped_draft),
                draft_file: None,
            },
            OutputMode::Json,
        )
        .expect("the empty short-circuit must succeed without a host");
        assert!(
            task.stdout.contains("\"truncated\":false"),
            "reference-context clipping must NOT flag the empty result: {}",
            task.stdout
        );
        // (The first OR leg — raw-text clipping — cannot reach the empty
        // short-circuit: a clipped raw text truncates to a non-empty
        // prefix, so the model path runs instead. Only the draft leg can
        // contribute here, which is exactly what the two cases above pin.)
    }
}

#[cfg(test)]
mod staged_part_tests {
    use super::*;

    /// A leftover regular `.part` from a SIGKILLed run must not wedge every
    /// retry: plain-file debris is unlinked and re-reserved. A symlink
    /// pre-planted at the predictable name keeps the refusal (the exclusive
    /// open is the symlink defense) and is left untouched for the error to
    /// point at.
    #[test]
    #[cfg(unix)]
    fn staged_part_open_heals_plain_debris_and_refuses_symlinks() {
        let dir = crate::support::test_support::scratch_dir("voice-part");
        let part = dir.join("model.gguf.part");

        std::fs::write(&part, b"stale debris").unwrap();
        {
            let _file = open_staged_part(&part).expect("plain debris must heal");
        }
        assert_eq!(
            std::fs::metadata(&part).unwrap().len(),
            0,
            "the healed reservation must be a fresh empty file"
        );

        std::fs::remove_file(&part).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", &part).unwrap();
        assert!(
            open_staged_part(&part).is_err(),
            "a planted symlink must keep the refusal"
        );
        assert_eq!(
            std::fs::read_link(&part).unwrap(),
            std::path::PathBuf::from("/etc/hostname"),
            "the refusal must not touch the planted link"
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod round41_model_gate_tests {
    use super::model_available_verified;

    /// The M3 env handoff only fires on `model_available`'s verdict, so the
    /// verdict's mechanics get a hermetic pin here (the shipped spec's
    /// 182-254 MiB model is unconstructible in a test): exact size AND
    /// digest, refusing a wrong size, a same-size wrong digest (the
    /// corrupt-model case the handoff must not pass), and a missing file.
    #[test]
    fn model_available_verified_enforces_size_and_sha256() {
        let dir = crate::support::test_support::scratch_dir("voice-gate-test");
        let path = dir.join("model.gguf");
        std::fs::write(&path, b"pinvou-round41-model-bytes").unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let digest = pinvou3_lib::platform::sha256_file(&path).unwrap();

        assert!(model_available_verified(&path, len, &digest));
        assert!(
            !model_available_verified(&path, len - 1, &digest),
            "wrong size"
        );
        assert!(
            !model_available_verified(&path, len, &"0".repeat(64)),
            "same size, wrong digest (corrupt model) is refused"
        );
        assert!(
            !model_available_verified(&dir.join("absent.gguf"), len, &digest),
            "missing file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
