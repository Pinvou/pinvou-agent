// architecture-guard: allow-target-cfg -- voice_postprocess_tests drives real
// /bin/sh fixture scripts on Unix to pin the external-ASR success/timeout
// behavior (pipe-holding descendant, grandchild tree kill); those tests are
// Unix-only because they rely on shell scripts, exec bits, and signal liveness.
use super::prelude::*;
use crate::features::voice::contract::{
    VOICE_EXTERNAL_CLI_ASR_MAX_OUTPUT_BYTES, VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS,
    normalize_voice_postprocess_mode, sanitize_voice_postprocess_output,
    truncate_voice_postprocess_input, voice_postprocess_input_clipped,
    voice_postprocess_max_tokens, voice_postprocess_prompt, voice_postprocess_retry_prompt,
    voice_postprocess_timeout, voice_postprocess_user_content,
};
use anyhow::{Context, Result as AnyResult, anyhow};
use base64::Engine as _;
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize)]
pub struct VoiceTranscriptionRequest {
    /// Standard padded-base64-encoded WAV produced by the WebView recorder.
    /// Replaces the old `audio_bytes: Vec<u8>` JSON number array — 60s of
    /// 16kHz/16-bit mono is about 1.92MB, and per-element deserialization of
    /// that means 1.92M JSON values and ~25MB peak memory; base64 is just one
    /// string decode.
    pub audio_base64: String,
}

#[derive(Debug, Serialize)]
pub struct VoiceTranscriptionResponse {
    pub text: String,
    pub source: String,
}

#[derive(Debug, Deserialize)]
pub struct VoicePostprocessRequest {
    pub text: String,
    pub mode: String,
    pub session_id: Option<String>,
    pub draft_text: Option<String>,
    /// Raw ASR transcript (before rule-based correction). When present and
    /// different from `text`, it is sent along in the prompt so the model can
    /// undo deterministic rule mis-corrections against the original (e.g.
    /// "表哥" → "表格").
    pub raw_text: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct VoicePostprocessResponse {
    pub text: String,
    pub mode: String,
    pub source: String,
    /// The model output was truncated by max_tokens (finish_reason=length),
    /// OR the request input exceeded VOICE_POSTPROCESS_MAX_INPUT_CHARS and was
    /// clipped before the model saw it — in both cases the result cannot
    /// faithfully cover the full text; the frontend falls back on this and
    /// skips write-back (in edit mode a clipped rewrite would otherwise
    /// destroy the draft tail beyond the cap on confirm). The serde default
    /// keeps older caller constructions compatible.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct VoiceCommandError {
    pub category: String,
    pub stage: String,
    /// Stable machine-decidable error code: the frontend maps it to trilingual
    /// copy. The text in `message` is kept only as the raw log/diagnostic
    /// string and is no longer passed through to en/ja user interfaces.
    pub code: String,
    pub message: String,
}

#[tauri::command]
pub(crate) async fn set_voice_shortcut_enabled(enabled: bool) -> Result<(), String> {
    // Round-54 audit A5: sync commands run on the main thread, and the
    // settings transaction below holds the cross-process settings.json.lock
    // across keychain I/O — a CLI `models` command parked at a keychain
    // prompt would freeze the whole UI. The async conversion is transparent
    // to the frontend invoke; the transaction joins on a blocking worker
    // like the settings family (persist-first order unchanged: the hook
    // flip below only runs after a successful persist).
    // Persist first, then flip the in-memory hook (same order as
    // save_model/set_active_model): if the settings write fails, the native
    // hook must not disagree with what settings.json still says, or the
    // next launch would silently revert the user's choice. The frontend
    // localStorage is only a mirror; the authoritative state lives on the
    // Rust side (replayed into the AtomicBool at startup by lib.rs), so
    // repeated invokes from multi-window mounts are idempotent and clearing
    // WebView storage cannot lose the setting.
    super::settings::join_blocking("set_voice_shortcut_enabled", move || {
        crate::platform::prefs::UserPrefs::update_transaction(|prefs| {
            prefs.voice_shortcut_enabled = enabled;
            Ok(())
        })
    })
    .await?;
    // Round-2 review m3 disclosure: the await between the persist and the
    // hook flip means two racing opposite invokes can transiently leave
    // settings.json and the native hook disagreeing until the next invoke
    // or restart (lib.rs replays settings into the hook at startup) — the
    // accepted shape of the already-async settings family; invokes are
    // user-paced and idempotent.
    crate::features::voice_shortcut::set_enabled(enabled);
    Ok(())
}

/// Cross-window recording mutual exclusion: the frontend atomically claims
/// the recording ownership (its own window label bound to an operation token)
/// before opening the microphone, and releases it when recording ends/fails;
/// the native shortcut hook uses the current owner to pick the trigger target
/// window (see voice_shortcut::set_recording_owner). A window may only
/// register its own label, so a broken or compromised renderer cannot pin an
/// arbitrary window as the recording window and hijack the global Alt gesture.
/// The returned bool tells whether the claim/release landed; a failed claim
/// fails the recording start before any microphone is opened.
///
/// The handle is injected as a `Webview`, not a `WebviewWindow`: the main
/// window hosts browser-tab child WebViews (agent-browser-*), and Tauri's
/// single-WebView `WebviewWindow` injection fails once any tab exists.
#[tauri::command]
pub(crate) fn set_voice_shortcut_recording(
    webview: tauri::Webview,
    label: Option<String>,
    token: String,
) -> Result<bool, String> {
    if let Some(label) = &label {
        if label != webview.label() {
            return Err("voice shortcut recording label must match the calling window".to_string());
        }
    }
    crate::features::voice_shortcut::set_recording_owner(webview.label(), &token, label.is_some())
}

impl VoiceCommandError {
    pub(crate) fn new(code: &str, category: &str, stage: &str, message: impl Into<String>) -> Self {
        Self {
            category: category.to_string(),
            stage: stage.to_string(),
            code: code.to_string(),
            message: message.into(),
        }
    }
}

fn local_asr_command_name() -> String {
    crate::features::voice::asr_tool_path()
        .to_string_lossy()
        .into_owned()
}

fn local_asr_model_name() -> String {
    std::env::var("PINVOU3_ASR_MODEL")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_MODEL"))
        .unwrap_or_else(|_| "sensevoice-q8".to_string())
}

fn local_asr_language() -> String {
    std::env::var("PINVOU3_ASR_LANG")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_LANG"))
        .unwrap_or_else(|_| "zh".to_string())
}

fn local_asr_timeout() -> std::time::Duration {
    // GUI/CLI parity: the CLI drives this exact protocol under the same env
    // override, so both surfaces take the default from the shared contract
    // constant instead of carrying their own literal — the previous 60 s
    // GUI-only default cut a legitimate multi-minute transcription into a
    // spurious `asr_timeout` while the CLI on the same machine allowed 300 s
    // (the native lane's own budget, `features::voice::voice_asr`, is 300 s
    // for the same reason).
    let secs = std::env::var("PINVOU3_ASR_TIMEOUT_SECS")
        .or_else(|_| std::env::var("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS"))
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

fn has_explicit_asr_cli_fallback() -> bool {
    // 变量清单唯一实现在 `platform::asr_tool_path_from_env`（经
    // `features::voice::has_asr_cli_override` 暴露）：GUI 兜底门禁与平台
    // 探测读同一组变量，新增/移除变量名时不会漏改这一侧（RT27 F27-1）。
    crate::features::voice::has_asr_cli_override()
}

pub(super) fn apply_local_asr_model_env(
    command: &mut std::process::Command,
    model_path: Option<std::path::PathBuf>,
) {
    if let Some(path) = model_path.filter(|path| path.is_file()) {
        command.env("PINVOU3_SENSEVOICE_MODEL", path);
    }
}

struct LocalAsrOutput {
    text: String,
    /// Recognition backend source (system_speech /
    /// pinvou-webview-sensevoice-local / local_cli), passed through to
    /// VoiceTranscriptionResponse.source so the frontend/triage can tell them
    /// apart.
    source: String,
}

pub(super) fn parse_local_asr_text(stdout: &str, stderr: &str) -> Option<String> {
    crate::features::voice::parse_asr_transcript(stdout, stderr)
}

fn local_asr_start_failed(stage: &str, error: std::io::Error) -> VoiceCommandError {
    log::warn!(
        target: "pinvou.voice",
        "[voice_transcribe] local ASR {stage} failed: {error}"
    );
    VoiceCommandError::new(
        "asr_engine_start_failed",
        "recognition_failed",
        "transcribing",
        "Local speech recognition engine failed to start; check the recognition component installation and retry",
    )
}

fn local_asr_output_overflow(limit: u64) -> VoiceCommandError {
    log::warn!(
        target: "pinvou.voice",
        "[voice_transcribe] local ASR output exceeded {limit} bytes"
    );
    VoiceCommandError::new(
        "asr_runtime_error",
        "recognition_failed",
        "transcribing",
        "Local speech recognition failed unexpectedly; please retry",
    )
}

/// Terminates an unreaped external-ASR child on the timeout/wait-error/overflow
/// branches: request the whole process-tree kill, then fall back to the direct
/// single-PID kill (the Windows tree helper does not signal the root when
/// `taskkill` cannot spawn, budgets out, or exits non-zero; on Unix a failed
/// group kill must not leave the direct child alive), and reap on a bounded
/// grace so a D-state or unkillable child cannot hang the caller past the ASR
/// timeout budget.
fn terminate_local_asr_child(child: &mut std::process::Child) {
    if let Err(error) = crate::platform::process::kill_process_tree(child.id()) {
        log::warn!(
            target: "pinvou.voice",
            "[voice_transcribe] local ASR process-tree kill failed: {error}"
        );
    }
    let _ = child.kill();
    match crate::platform::process::reap_killed_child(child, crate::platform::process::REAP_GRACE) {
        crate::platform::process::Reap::Reaped => {}
        crate::platform::process::Reap::Abandoned => {
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] local ASR child did not exit within the reap grace"
            );
        }
        crate::platform::process::Reap::Failed(error) => {
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] local ASR child reap failed: {error}"
            );
        }
    }
}

fn run_local_asr_cli(wav_path: &std::path::Path) -> Result<LocalAsrOutput, VoiceCommandError> {
    use std::process::Stdio;

    let executable = local_asr_command_name();
    let model = local_asr_model_name();
    let language = local_asr_language();
    let timeout = local_asr_timeout();

    let mut command = std::process::Command::new(&executable);
    apply_local_asr_model_env(
        &mut command,
        Some(crate::features::voice::voice_asr::model_path()),
    );
    command
        .arg("asr")
        .arg("--model")
        .arg(&model)
        .arg("--lang")
        .arg(&language)
        .arg("--input")
        .arg(wav_path)
        .stdin(Stdio::null());
    crate::platform::process::hide_std_console(&mut command);
    // CLI parity: run the external ASR CLI in its own process group so a
    // timeout/wait failure kills the wrapper's whole descendant tree, not just
    // the direct child (Windows taskkill /T /F handles the tree there).
    crate::platform::process::std_process_group_leader(&mut command);
    let capture = crate::platform::process::TempOutputCapture::create()
        .map_err(|error| local_asr_start_failed("capture create", error))?;
    capture
        .wire(&mut command)
        .map_err(|error| local_asr_start_failed("capture wire", error))?;

    let mut child = command.spawn().map_err(|e| {
        let (code, message) = if e.kind() == std::io::ErrorKind::NotFound {
            (
                "asr_engine_missing",
                crate::features::voice::asr_missing_message().to_string(),
            )
        } else {
            // The io error detail goes to the log; the user-visible copy stays
            // generic, consistent with the macOS lane's copy style.
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] local ASR spawn failed: {e}"
            );
            (
                "asr_engine_start_failed",
                "Local speech recognition engine failed to start; check the recognition component installation and retry".to_string(),
            )
        };
        VoiceCommandError::new(code, "recognition_failed", "transcribing", message)
    })?;

    // Output goes to regular temp files instead of pipes: the child can
    // neither block on a full pipe nor keep the long-lived GUI waiting for a
    // detached descendant that inherited the handles, and no drain threads or
    // pipe fds are left behind per call. The capture bound is enforced both
    // while polling (a runaway writer is killed at the cap) and at readback.
    // The temp path unlinks on drop; on Windows an escaped handle holder can
    // delay that deletion until it exits (the same residual as
    // `platform::process::output_with_timeout`).
    let limit = VOICE_EXTERNAL_CLI_ASR_MAX_OUTPUT_BYTES;
    let started = std::time::Instant::now();
    let wait_result = loop {
        if capture.exceeded(limit) {
            // A burst writer may already have exited and been reaped by this
            // probe: return without a tree kill in that case (the pid is free
            // for reuse), and only break into the unreaped cleanup branch when
            // the root has not been reaped.
            if matches!(child.try_wait(), Ok(Some(_))) {
                return Err(local_asr_output_overflow(limit));
            }
            break Err(local_asr_output_overflow(limit));
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    // One last try_wait before timing out, aligned with the
                    // CLI's wait_bounded: a child that exited in the final
                    // poll interval keeps its real exit status instead of a
                    // timeout kill.
                    if let Ok(Some(status)) = child.try_wait() {
                        break Ok(status);
                    }
                    break Err(VoiceCommandError::new(
                        "asr_timeout",
                        "recognition_failed",
                        "transcribing",
                        format!(
                            "Local speech recognition timed out ({} s); confirm the recognition model and runtime are available",
                            timeout.as_secs()
                        ),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                log::warn!(
                    target: "pinvou.voice",
                    "[voice_transcribe] local ASR wait failed: {e}"
                );
                break Err(VoiceCommandError::new(
                    "asr_runtime_error",
                    "recognition_failed",
                    "transcribing",
                    "Local speech recognition failed unexpectedly; please retry",
                ));
            }
        }
    };
    let status = match wait_result {
        Ok(status) => status,
        Err(error) => {
            // Only the timeout/wait-error/overflow branches leave the child
            // unreaped; the success path was already reaped by `try_wait`,
            // where killing the tree would target a recycled pid/pgid.
            terminate_local_asr_child(&mut child);
            return Err(error);
        }
    };
    if capture.exceeded(limit) {
        return Err(local_asr_output_overflow(limit));
    }
    let (stdout, stderr) = capture.read_text(limit).map_err(|error| {
        log::warn!(
            target: "pinvou.voice",
            "[voice_transcribe] local ASR capture read failed: {error}"
        );
        VoiceCommandError::new(
            "asr_runtime_error",
            "recognition_failed",
            "transcribing",
            "Local speech recognition failed unexpectedly; please retry",
        )
    })?;

    if !status.success() {
        let exit_code = status.code();
        // Privacy: stdout/stderr may contain recognized speech fragments, so
        // the log records only lengths and the exit code; the user-visible
        // copy stays generic, consistent with the macOS lane's copy style.
        log::warn!(
            target: "pinvou.voice",
            "[voice_transcribe] local ASR failed exit={:?} stdout_len={} stderr_len={}",
            exit_code,
            stdout.len(),
            stderr.len()
        );
        // Exit code 6 = the CLI's "no speech recognized" convention (the
        // frontend's emptyResultLike check also classifies by exit 6); return
        // the empty_result category at the source so the frontend no longer
        // has to guess from English error text.
        if exit_code == Some(6) {
            return Err(VoiceCommandError::new(
                "asr_no_speech",
                "empty_result",
                "transcribing",
                "No speech content recognized; move closer to the microphone and retry",
            ));
        }
        return Err(VoiceCommandError::new(
            "asr_cli_failed",
            "recognition_failed",
            "transcribing",
            "Local speech recognition failed; please retry",
        ));
    }

    let text = parse_local_asr_text(&stdout, &stderr).ok_or_else(|| {
        // As above: the failure log carries no raw process output, only lengths.
        log::warn!(
            target: "pinvou.voice",
            "[voice_transcribe] local ASR returned no usable text: stdout_len={} stderr_len={}",
            stdout.len(),
            stderr.len()
        );
        VoiceCommandError::new(
            "asr_parse_failed",
            "empty_result",
            "transcribing",
            "Local speech recognition returned no usable text; please retry",
        )
    })?;

    Ok(LocalAsrOutput {
        text,
        source: "local_cli".to_string(),
    })
}

/// Transcribe a short one-shot voice capture from the desktop WebView using
/// local SenseVoice/FunASR ASR.
#[tauri::command]
pub async fn transcribe_voice_audio(
    request: VoiceTranscriptionRequest,
) -> Result<VoiceTranscriptionResponse, VoiceCommandError> {
    // Length pre-check before decoding: a normal 60s recording is ~1.9MiB of
    // WAV (≈2.6MB base64), so 4MiB already leaves ample headroom; without a
    // cap a misbehaving renderer could create memory pressure via unbounded
    // base64 decoding.
    const MAX_TRANSCRIBE_AUDIO_BYTES: usize = 4 * 1024 * 1024;
    let max_base64_chars = (MAX_TRANSCRIBE_AUDIO_BYTES / 3 + 1) * 4;
    if request.audio_base64.len() > max_base64_chars {
        return Err(VoiceCommandError::new(
            "recording_too_long",
            "recording_failed",
            "recording",
            "Voice recording too long; shorten it and retry",
        ));
    }
    let audio_bytes = base64::engine::general_purpose::STANDARD
        .decode(request.audio_base64.trim())
        .map_err(|error| {
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] audio base64 decode failed: {error}"
            );
            VoiceCommandError::new(
                "audio_invalid",
                "recording_failed",
                "recording",
                "Invalid voice audio data; please record again",
            )
        })?;
    transcribe_voice_audio_bytes(audio_bytes).await
}

/// Decoded WAV bytes go through the unified recognition path. Remote control
/// (`web_access_transcribe_voice_audio`) brings its own validation and
/// decoding and reuses this function directly.
pub(crate) async fn transcribe_voice_audio_bytes(
    audio_bytes: Vec<u8>,
) -> Result<VoiceTranscriptionResponse, VoiceCommandError> {
    if audio_bytes.len() < 44 {
        return Err(VoiceCommandError::new(
            "audio_empty",
            "recording_failed",
            "recording",
            "Recording is empty or corrupted; please record again",
        ));
    }

    let asr_output = tokio::task::spawn_blocking(move || {
        let wav_file = crate::features::voice::VoiceTempWav::create().map_err(|e| {
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] create temp wav failed: {e}"
            );
            VoiceCommandError::new(
                "temp_file_unavailable",
                "recording_failed",
                "recording",
                "Could not create temporary audio file; please retry",
            )
        })?;
        let wav_path = wav_file.write_and_close(&audio_bytes).map_err(|e| {
            log::warn!(
                target: "pinvou.voice",
                "[voice_transcribe] write temp wav failed: {e}"
            );
            VoiceCommandError::new(
                "temp_file_write_failed",
                "recording_failed",
                "recording",
                "Failed to write temporary audio file; please retry",
            )
        })?;
        // Recognition path branching (platform-neutral):
        //   macOS         → system Speech framework (no model download, no
        //                    ffmpeg, usable on first run)
        //   Linux/Windows → bundled SenseVoice (otherwise fall back to the CLI)
        // Platform selection is encapsulated in
        // `features::voice::recognize_native` (a platform/ adapter); this site
        // only dispatches on the return value and contains no cfg(target_os).
        let result = {
            // The recognition language follows the UI language preference
            // (decided by the system locale on first launch): this avoids a
            // UI/model language mismatch, e.g. a Chinese UI parsing Chinese
            // audio as English.
            let locale_tag = crate::platform::prefs::UserPrefs::load()
                .language
                .speech_recognition_locale();
            let native = crate::features::voice::recognize_native(&wav_path, locale_tag);
            match native {
                Some(Ok(text)) => Ok(LocalAsrOutput {
                    text,
                    source: crate::features::voice::native_recognition_source().to_string(),
                }),
                Some(Err(e)) => {
                    if has_explicit_asr_cli_fallback() {
                        run_local_asr_cli(&wav_path)
                    } else {
                        Err(VoiceCommandError::new(
                            "asr_engine_error",
                            "recognition_failed",
                            "transcribing",
                            e,
                        ))
                    }
                }
                None => run_local_asr_cli(&wav_path),
            }
        };
        result
    })
    .await
    .map_err(|e| {
        log::warn!(
            target: "pinvou.voice",
            "[voice_transcribe] recognition task join failed: {e}"
        );
        VoiceCommandError::new(
            "asr_join_failed",
            "recognition_failed",
            "transcribing",
            "Local speech recognition task failed unexpectedly; please retry",
        )
    })??;

    Ok(VoiceTranscriptionResponse {
        text: asr_output.text,
        source: asr_output.source,
    })
}

/// Frontend-facing error summary: a reqwest error's Display carries the full
/// URL (possibly an intranet address or embedded credentials), and a
/// status-with-body error carries the endpoint's response body; passing
/// either through rawMessage would land it in frontend diagnostics persisted
/// to localStorage. Keep only the error class and HTTP status here; the full
/// error chain goes to the local log only.
fn summarize_voice_postprocess_error(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(status_error) =
            cause.downcast_ref::<crate::core::model_endpoint::StatusWithBodyError>()
        {
            return format!("model endpoint http {}", status_error.status());
        }
        let Some(request_error) = cause.downcast_ref::<reqwest::Error>() else {
            continue;
        };
        if let Some(status) = request_error.status() {
            return format!("model endpoint http {status}");
        }
        if request_error.is_timeout() {
            return "model endpoint timeout".to_string();
        }
        if request_error.is_connect() {
            return "model endpoint connect failed".to_string();
        }
        return "model endpoint request failed".to_string();
    }
    // Non-HTTP errors (missing model/credential configuration etc.): the
    // outermost context is already a short human-written sentence and carries
    // no URL, so it is safe to pass through.
    error.to_string()
}

fn voice_postprocess_changed(mode: &str, text: &str, draft_text: Option<&str>) -> bool {
    if mode != "edit" {
        return true;
    }
    let draft = draft_text.unwrap_or("").trim();
    if draft.is_empty() {
        return true;
    }
    text.trim() != draft
}

/// voice 域的推理控制薄壳：dialect 判定与请求体写入统一委托
/// `core::reasoning_dialect` (the provider/preset dispatch shares
/// `aux_reasoning_dialect` with memory; since 2026-11-06 review goes through
/// the never-off features/review::apply_review_thinking_controls and no
/// longer passes through this module).
fn apply_voice_reasoning_controls(
    body: &mut Value,
    preset: crate::platform::prefs::ModelPreset,
    provider: &str,
    base_url: &str,
    model: &str,
) {
    crate::core::reasoning_dialect::apply_reasoning_dialect_controls(
        body,
        crate::core::reasoning_dialect::aux_reasoning_dialect(preset, provider, base_url, model),
    );
}

fn voice_chat_message_text(value: &Value) -> String {
    let Some(message) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
    else {
        return String::new();
    };
    if let Some(content) = message.get("content").and_then(Value::as_str) {
        return content.to_string();
    }
    if let Some(parts) = message.get("content").and_then(Value::as_array) {
        return parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .or_else(|| part.get("content"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

async fn voice_postprocess_bridge(
    session_id: Option<&str>,
    pool: &EnginePool,
    store: &SessionStore,
) -> AnyResult<crate::features::assistant::platform::bridge::Pinvou3Bridge> {
    if let Some(sid) = session_id.filter(|sid| !sid.trim().is_empty()) {
        // The error chain reaches the local log and the frontend diagnostics
        // verbatim (summarize_voice_postprocess_error), so keep the session
        // id out of it.
        crate::features::sessions::validate_session_id(sid)
            .map_err(|_| anyhow!("session id is invalid"))?;
        store
            .load(sid)
            .map_err(|_| anyhow!("session snapshot is unavailable"))?;
        return pool
            .fresh_bridge_for(sid)
            .await
            .context("prepare session model for voice postprocess");
    }
    // No session yet (an unsent draft): prepare the default model through the
    // same runtime path as chat instead of borrowing whichever session the
    // backend last marked active, which may bind a different model.
    pool.fresh_bridge_for_draft()
        .await
        .context("draft default model unavailable")
}

/// Returns (sanitized text, whether truncated by max_tokens). Truncation
/// detection: OpenAI-compatible endpoints report
/// choices[0].finish_reason == "length"; Anthropic endpoints report
/// stop_reason == "max_tokens", surfaced by post_anthropic_messages.
///
/// One deadline for the whole call (round-16 review P2): preparation before
/// the send, the route-preservation fallback, the body read and the caller's
/// content retry all share the command's budget clock — each send takes only
/// the share remaining before the deadline instead of restarting a full
/// timeout (the reviewer measured a 404@6s + 200@6s pair succeeding at
/// 12,004 ms against an 8 s budget; the command would also keep the single
/// postprocess slot busy long after the UI stopped waiting). The client-level
/// timeout bounds the single-request Anthropic lane; the OpenAI lane
/// overrides per send with the remaining share.
async fn call_voice_postprocess_model(
    bridge: &crate::features::assistant::platform::bridge::Pinvou3Bridge,
    mode: &str,
    raw_text: &str,
    asr_raw_text: Option<&str>,
    draft_text: Option<&str>,
    retry: bool,
    attempt: u8,
    model_name: &str,
    deadline: Instant,
) -> AnyResult<(String, bool)> {
    let client = Client::builder()
        .timeout(deadline.saturating_duration_since(Instant::now()))
        .build()
        .context("build voice postprocess client")?;
    // The share of the budget left before the deadline, checked at each send
    // (an expired budget is an explicit timeout error, never a fresh full
    // window).
    let remaining_before_deadline = |leg: &str| -> AnyResult<Duration> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(anyhow!(
                "voice postprocess timeout budget exhausted before the {leg} request"
            ))
        } else {
            Ok(remaining)
        }
    };
    let base_url = bridge.base_url();
    log::info!(
        target: "pinvou.voice",
        "[voice_postprocess] request attempt={} mode={} provider={} model={} timeout_ms={} draft_present={}",
        attempt,
        mode,
        bridge.provider(),
        model_name,
        deadline.saturating_duration_since(Instant::now()).as_millis(),
        draft_text.map(|text| !text.trim().is_empty()).unwrap_or(false)
    );
    let system = if retry {
        voice_postprocess_retry_prompt(mode)
    } else {
        voice_postprocess_prompt(mode)
    };
    let user = voice_postprocess_user_content(raw_text, asr_raw_text, draft_text);
    let preset = bridge
        .effective_model_owned()
        .map(|model| model.preset)
        .unwrap_or_else(|| bridge.prefs.advanced.model_preset.unwrap_or_default());

    if preset == crate::platform::prefs::ModelPreset::Anthropic {
        let completion = crate::core::model_endpoint::post_anthropic_messages(
            &client,
            &base_url,
            &bridge.api_key(),
            model_name,
            system,
            &user,
            voice_postprocess_max_tokens(mode, retry),
            bridge.opencode_conversation_key("voice-postprocess"),
        )
        .await?;
        let truncated = completion.stop_reason.as_deref() == Some("max_tokens");
        return Ok((
            sanitize_voice_postprocess_output(&completion.text),
            truncated,
        ));
    }

    let max_tokens = voice_postprocess_max_tokens(mode, retry);
    let provider = bridge.provider();
    let wire_model = crate::core::model_wire::canonical_wire_model_for_provider_string(
        &provider, &base_url, model_name,
    );
    let max_tokens_field = crate::core::model_wire::chat_token_limit_field_for_provider_string(
        &provider,
        &base_url,
        &wire_model,
    );
    let mut body =
        voice_postprocess_request_body(&wire_model, &system, &user, max_tokens, max_tokens_field);
    apply_voice_reasoning_controls(&mut body, preset, &provider, &base_url, &wire_model);
    crate::core::model_wire::apply_exact_kimi_low_effort_for_provider(
        &provider,
        &mut body,
        &base_url,
        &wire_model,
    );
    // Route preservation (P2 review): the primary route mirrors the engine's
    // versioned join, and the pre-mirror unversioned `{base}/chat/completions`
    // route stays reachable via one 404/405 retry — existing custom endpoints
    // that only ever served the unversioned route keep working (same
    // convention as the model-list probes' `models_probe_fallback_url`).
    // Round-34 review P2: the retry also fires on a primary 405 — for an
    // unversioned custom service the `/v1` join is our own guess, so the
    // explicit method refusal points at the configured route, and stopping
    // there made desktop voice postprocess fall back to unprocessed text on
    // a service that works. Transport failures and 5xx stay distinct: neither
    // is helped by switching paths.
    let primary_url = crate::core::model_endpoint::chat_completions_url(&base_url);
    let fallback_url = crate::core::model_endpoint::chat_completions_fallback_url(&base_url);
    let build_request = |url: &str| {
        let mut request = crate::core::model_endpoint::with_opencode_session_header(
            client.post(url),
            &base_url,
            bridge.opencode_conversation_key("voice-postprocess"),
        );
        // A keyless-declared endpoint receives no Authorization header at all —
        // an empty `Bearer ` would contradict the toggle's "no credentials are
        // sent" contract (keyed records keep the bearer; undeclared empty-key
        // records keep the historical empty-bearer shape).
        if !bridge.effective_model_declares_no_auth() {
            request = request.bearer_auth(bridge.api_key());
        }
        request.json(&body)
    };
    let mut resp = build_request(&primary_url)
        .timeout(remaining_before_deadline("versioned")?)
        .send()
        .await
        .context("post voice postprocess chat/completions")?;
    if resp.status().as_u16() == 404 || resp.status().as_u16() == 405 {
        if let Some(fallback) = fallback_url.as_deref() {
            resp = build_request(fallback)
                .timeout(remaining_before_deadline("fallback")?)
                .send()
                .await
                .context("post voice postprocess chat/completions")?;
        }
    }
    let mut resp = crate::core::model_endpoint::error_for_status_with_body(
        resp,
        "voice postprocess chat/completions status",
    )
    .await?;
    let value: Value = crate::core::endpoint_discovery::read_json_body_bounded(
        &mut resp,
        crate::core::model_endpoint::BOUNDED_JSON_BODY_CAP_BYTES,
    )
    .await
    .map_err(|fail| {
        anyhow!(
            "parse voice postprocess response json: {}",
            fail.json_detail()
        )
    })?;
    let content = voice_chat_message_text(&value);
    let truncated = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        == Some("length");
    Ok((sanitize_voice_postprocess_output(&content), truncated))
}

/// One-shot Chat Completions body for voice postprocess. Field set mirrors the
/// main-session engine wire (`model`/`messages`/token-limit field/`stream`,
/// and — pinned by foundation tests — **no `temperature`**): a hard-coded 0 400s on
/// gateways that pin sampling server-side (Kimi Coding Plan, live-probed
/// 2026-09-30: "invalid temperature: only 1 is allowed for this model"). No
/// `response_format`: postprocess returns prose, not JSON. Single source so
/// the wire-drift budget stays testable.
fn voice_postprocess_request_body(
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
    max_tokens_field: &str,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ],
        "stream": false
    });
    body[max_tokens_field] = json!(max_tokens);
    body
}

/// At most one in-flight postprocess request at a time: this command calls a
/// paid model endpoint with the user's key, and without a concurrency gate a
/// broken or compromised renderer could burn quota with high-frequency calls.
/// The frontend is serial anyway, so the normal path never hits the gate (the
/// conflicting caller falls back to the rule-corrected text).
static VOICE_POSTPROCESS_INFLIGHT: AtomicBool = AtomicBool::new(false);

struct VoicePostprocessSlot;

impl Drop for VoicePostprocessSlot {
    fn drop(&mut self) {
        VOICE_POSTPROCESS_INFLIGHT.store(false, Ordering::Relaxed);
    }
}

#[tauri::command]
pub async fn postprocess_voice_text(
    request: VoicePostprocessRequest,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<VoicePostprocessResponse, String> {
    let started_at = Instant::now();
    if VOICE_POSTPROCESS_INFLIGHT
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        log::warn!(
            target: "pinvou.voice",
            "[voice_postprocess] busy_conflict elapsed_ms={}",
            started_at.elapsed().as_millis()
        );
        return Err("voice postprocess busy".to_string());
    }
    let _slot = VoicePostprocessSlot;
    let mode = normalize_voice_postprocess_mode(&request.mode);
    // Truncate before the model: neither the ASR text nor the input-box draft
    // should reach the LLM unbounded. The clip is honest (limits-audit
    // EA6a-3): detect clipping on the UNtruncated strings first and carry it
    // into the response's `truncated` flag, so the frontend's
    // postprocess_truncated fallback (bridge/voice.js) refuses the write-back
    // instead of silently rewriting from a truncated prefix. Only the edit
    // lane writes the draft back — outside edit mode the draft is reference
    // context, so its clipping must not veto a dictation/task result that
    // lost nothing.
    let input_clipped = voice_postprocess_input_clipped(request.text.trim())
        || request
            .raw_text
            .as_deref()
            .map(|text| voice_postprocess_input_clipped(text.trim()))
            .unwrap_or(false)
        || (mode == "edit"
            && request
                .draft_text
                .as_deref()
                .map(|text| voice_postprocess_input_clipped(text.trim()))
                .unwrap_or(false));
    if input_clipped {
        log::warn!(
            target: "pinvou.voice",
            "[voice_postprocess] input_clipped mode={} raw_len={} draft_len={} cap={}",
            mode,
            request.text.trim().chars().count(),
            request.draft_text.as_deref().map(|text| text.trim().chars().count()).unwrap_or(0),
            crate::features::voice::contract::VOICE_POSTPROCESS_MAX_INPUT_CHARS,
        );
    }
    let raw_text = truncate_voice_postprocess_input(request.text.trim());
    let asr_raw_text = request
        .raw_text
        .as_deref()
        .map(|text| truncate_voice_postprocess_input(text.trim()));
    let draft_text = request
        .draft_text
        .as_deref()
        .map(|text| truncate_voice_postprocess_input(text.trim()));
    let draft_len = draft_text
        .as_deref()
        .map(|text| text.chars().count())
        .unwrap_or(0);
    if raw_text.is_empty() {
        log::info!(
            target: "pinvou.voice",
            "[voice_postprocess] skipped_empty mode={} elapsed_ms={}",
            mode,
            started_at.elapsed().as_millis()
        );
        return Ok(VoicePostprocessResponse {
            text: String::new(),
            mode: mode.to_string(),
            source: "empty".to_string(),
            truncated: input_clipped,
        });
    }
    let bridge = match voice_postprocess_bridge(request.session_id.as_deref(), &pool, &store).await
    {
        Ok(bridge) => bridge,
        Err(error) => {
            log::warn!(
                target: "pinvou.voice",
                "[voice_postprocess] prepare_failed mode={} raw_len={} draft_len={} elapsed_ms={} error={:#}",
                mode,
                raw_text.chars().count(),
                draft_len,
                started_at.elapsed().as_millis(),
                error
            );
            return Err(format!(
                "prepare voice postprocess model: {}",
                summarize_voice_postprocess_error(&error)
            ));
        }
    };
    // EnginePool already resolved the served model while preparing this bridge
    // (resolve_served_model keeps a configured name the server lists). Keep
    // that effective choice for both attempts: probing /v1/models again and
    // taking its first entry would replace the user's model B with an
    // unrelated model A on multi-model servers (LM Studio / Ollama).
    let model_name = bridge.model();
    // The frontend times the whole invoke against the same
    // voice_postprocess_timeout budget; both Rust attempts share ONE
    // deadline on that budget (round-16 review P2), and inside each attempt
    // the route fallback and body read take only the share remaining before
    // it, so the total latency cannot double and the command can no longer
    // hold the single postprocess slot long after the frontend stopped
    // waiting.
    let budget = voice_postprocess_timeout(mode, &raw_text);
    let deadline = started_at + budget;
    if started_at.elapsed() >= budget {
        // Symmetric with the retry guard below: bridge preparation and
        // model resolution can consume the whole budget, and handing a zero
        // timeout to the first request would guarantee an instant timeout
        // failure.
        log::warn!(
            target: "pinvou.voice",
            "[voice_postprocess] budget_exhausted_before_first_request mode={} elapsed_ms={}",
            mode,
            started_at.elapsed().as_millis()
        );
        return Err(
            "voice postprocess failed: timeout budget exhausted before first request".to_string(),
        );
    }
    let (text, truncated) = match call_voice_postprocess_model(
        &bridge,
        mode,
        &raw_text,
        asr_raw_text.as_deref(),
        draft_text.as_deref(),
        false,
        1,
        &model_name,
        deadline,
    )
    .await
    {
        Ok(output) => output,
        Err(error) => {
            log::warn!(
                target: "pinvou.voice",
                "[voice_postprocess] failed mode={} raw_len={} draft_len={} elapsed_ms={} error={:#}",
                mode,
                raw_text.chars().count(),
                draft_len,
                started_at.elapsed().as_millis(),
                error
            );
            return Err(format!(
                "voice postprocess failed: {}",
                summarize_voice_postprocess_error(&error)
            ));
        }
    };
    let needs_retry = text.trim().is_empty()
        || truncated
        || !voice_postprocess_changed(mode, &text, draft_text.as_deref());
    let (text, truncated) = if needs_retry {
        let retry_reason = if text.trim().is_empty() {
            "retry_empty_output"
        } else if truncated {
            "retry_truncated_output"
        } else {
            "retry_unchanged_output"
        };
        log::warn!(
            target: "pinvou.voice",
            "[voice_postprocess] {} mode={} raw_len={} draft_len={} elapsed_ms={}",
            retry_reason,
            mode,
            raw_text.chars().count(),
            draft_len,
            started_at.elapsed().as_millis()
        );
        let remaining = budget.saturating_sub(started_at.elapsed());
        if remaining.is_zero() {
            log::warn!(
                target: "pinvou.voice",
                "[voice_postprocess] retry_budget_exhausted mode={} elapsed_ms={}",
                mode,
                started_at.elapsed().as_millis()
            );
            return Err(
                "voice postprocess failed: timeout budget exhausted before retry".to_string(),
            );
        }
        match call_voice_postprocess_model(
            &bridge,
            mode,
            &raw_text,
            asr_raw_text.as_deref(),
            draft_text.as_deref(),
            true,
            2,
            &model_name,
            deadline,
        )
        .await
        {
            Ok((text, truncated)) if !text.trim().is_empty() => (text, truncated),
            Ok(_) => {
                log::warn!(
                    target: "pinvou.voice",
                    "[voice_postprocess] empty_output mode={} raw_len={} draft_len={} elapsed_ms={}",
                    mode,
                    raw_text.chars().count(),
                    draft_len,
                    started_at.elapsed().as_millis()
                );
                // The prompts define an empty output as the correct answer for
                // pure filler/noise input, so this is a success, not an error:
                // the frontend validator accepts an empty candidate exactly
                // when the raw/corrected text is filler-only (and discards it),
                // falling back to the rule-corrected text otherwise. Returning
                // an Err here would make the frontend write the filler back
                // into the input box.
                (String::new(), false)
            }
            Err(error) => {
                log::warn!(
                    target: "pinvou.voice",
                    "[voice_postprocess] failed mode={} raw_len={} draft_len={} elapsed_ms={} error={:#}",
                    mode,
                    raw_text.chars().count(),
                    draft_len,
                    started_at.elapsed().as_millis(),
                    error
                );
                return Err(format!(
                    "voice postprocess failed: {}",
                    summarize_voice_postprocess_error(&error)
                ));
            }
        }
    } else {
        (text, truncated)
    };
    let changed = voice_postprocess_changed(mode, &text, draft_text.as_deref());
    // Input clipping ORs into the response flag (see above): a rewrite
    // computed from a clipped prefix must never pass the frontend gate.
    let truncated = truncated || input_clipped;
    log::info!(
        target: "pinvou.voice",
        "[voice_postprocess] completed mode={} raw_len={} draft_len={} output_len={} changed={} truncated={} elapsed_ms={}",
        mode,
        raw_text.chars().count(),
        draft_len,
        text.chars().count(),
        changed,
        truncated,
        started_at.elapsed().as_millis()
    );
    Ok(VoicePostprocessResponse {
        text,
        mode: mode.to_string(),
        source: "llm".to_string(),
        truncated,
    })
}

use crate::features::voice::voice_asr as voice_asr_domain;
use voice_asr_domain::*;

/// 麦克风权限重置命令：feature 侧为裸 fn（原 microphone_permission 转发壳已扁平化），
/// 不适用 domain 模块的 passthrough 宏，直接薄转发。
/// The handle is injected as a `Webview`, not a `WebviewWindow`: the main
/// window hosts browser-tab child WebViews (agent-browser-*), and Tauri's
/// single-WebView `WebviewWindow` injection fails once any tab exists.
#[tauri::command]
pub async fn reset_microphone_permission(webview: tauri::Webview) -> Result<bool, String> {
    crate::features::voice::reset_microphone_permission(webview).await
}
async_command_passthrough!(voice_asr_domain, voice_asr_status() -> VoiceAsrStatus);
async_command_passthrough!(
    voice_asr_domain,
    install_voice_asr(app: AppHandle) -> Result<VoiceAsrStatus, String>
);
sync_command_passthrough!(voice_asr_domain, cancel_voice_asr());

#[cfg(test)]
mod voice_postprocess_tests {
    use super::*;

    #[test]
    fn explicit_asr_cli_fallback_evaluates_the_shared_override() {
        // Executing pin for the shape pins in
        // tests/macos_phase2_contract.test.js: a regression like
        // `fn has_explicit_asr_cli_fallback() -> bool { false }` keeps
        // every source-shape regex green (the doc comment still mentions
        // has_asr_cli_override), so the gate's behavior is pinned here
        // against the real env table.
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "PINVOU3_ASR_CMD",
            "PINVOU3_DEEPSPEECH2_CMD",
            "PADDLESPEECH_BIN",
        ]);
        // SAFETY: ENV_LOCK held by locked_env above; env writes are
        // serialized against the other env-writing tests.
        unsafe {
            std::env::remove_var("PINVOU3_ASR_CMD");
            std::env::remove_var("PINVOU3_DEEPSPEECH2_CMD");
            std::env::remove_var("PADDLESPEECH_BIN");
        }
        assert!(
            !has_explicit_asr_cli_fallback(),
            "no override configured: the CLI fallback gate must stay closed"
        );
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_CMD", "  ") };
        assert!(
            !has_explicit_asr_cli_fallback(),
            "a blank override must not count as configured"
        );
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_CMD", "/usr/bin/pinvou-asr") };
        assert!(
            has_explicit_asr_cli_fallback(),
            "a non-empty override must open the CLI fallback gate"
        );
    }

    /// GUI/CLI parity pin for the external-CLI ASR lane: the default wait
    /// budget must be the shared contract constant (300 s, the value the CLI
    /// lane and the native lane already use), and the env override must keep
    /// winning over it on both variables — including the two-variable
    /// precedence rows: the first variable wins when both are valid, and a
    /// set-but-invalid first variable shadows a valid second one (the value
    /// the operator set is the one that is judged; there is no fall-through
    /// to the second variable). A silent revert to the previous GUI-only
    /// 60 s default must turn this red.
    #[test]
    fn local_asr_timeout_defaults_to_shared_external_cli_budget() {
        use crate::features::voice::contract::VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS;
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "PINVOU3_ASR_TIMEOUT_SECS",
            "PINVOU3_DEEPSPEECH2_TIMEOUT_SECS",
        ]);
        // SAFETY: ENV_LOCK held by locked_env above; env writes are
        // serialized against the other env-writing tests.
        unsafe {
            std::env::remove_var("PINVOU3_ASR_TIMEOUT_SECS");
            std::env::remove_var("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS");
        }
        assert_eq!(VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS, 300);
        assert_eq!(local_asr_timeout(), Duration::from_secs(300));
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "45") };
        assert_eq!(local_asr_timeout(), Duration::from_secs(45));
        // A non-positive override is not a budget: it falls back to the
        // shared default rather than disabling the wait.
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "0") };
        assert_eq!(local_asr_timeout(), Duration::from_secs(300));
        // SAFETY: ENV_LOCK held.
        unsafe {
            std::env::remove_var("PINVOU3_ASR_TIMEOUT_SECS");
            std::env::set_var("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS", "77");
        }
        assert_eq!(local_asr_timeout(), Duration::from_secs(77));
        // Precedence rows, all with the second variable validly set to 77:
        // an unparsable first variable is judged as set and lands on the
        // shared default — it must NOT fall through to the second variable
        // (`or_else` consults the fallback variable only when the first is
        // unset), otherwise a refactor that re-ordered the chain would
        // silently flip the budget from 300 to 77 with no red test.
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "abc") };
        assert_eq!(local_asr_timeout(), Duration::from_secs(300));
        // A non-positive first variable shadows the second the same way.
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "0") };
        assert_eq!(local_asr_timeout(), Duration::from_secs(300));
        // When both parse, the first variable wins.
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "45") };
        assert_eq!(local_asr_timeout(), Duration::from_secs(45));
        // An unparsable first variable alone is invalid, not absent: shared
        // default rather than a disable.
        // SAFETY: ENV_LOCK held.
        unsafe {
            std::env::remove_var("PINVOU3_DEEPSPEECH2_TIMEOUT_SECS");
            std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", "abc");
        }
        assert_eq!(local_asr_timeout(), Duration::from_secs(300));
    }

    #[test]
    fn local_asr_timeout_derives_from_shared_contract_constant() {
        let source = include_str!("voice.rs");
        let start = source
            .find("fn local_asr_timeout()")
            .expect("local_asr_timeout definition present");
        let region = &source[start
            ..source[start..]
                .find("fn has_explicit_asr_cli_fallback()")
                .expect("has_explicit_asr_cli_fallback definition present")
                + start];
        // Strip comment-only lines so a commented-out call cannot satisfy
        // the pin.
        let code = region
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            code.contains(".unwrap_or(VOICE_EXTERNAL_CLI_ASR_TIMEOUT_SECS)"),
            "local_asr_timeout must derive its default from the shared contract constant"
        );
        assert!(
            !code.contains(".unwrap_or(300)"),
            "local_asr_timeout must not restate the 300 s literal"
        );
    }

    #[cfg(unix)]
    fn write_fake_asr_script(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.join("fake-asr");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).expect("write fake ASR script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake ASR script");
        script
    }

    #[cfg(unix)]
    fn lock_asr_env_for_fake_command(
        script: &std::path::Path,
        timeout_secs: Option<&str>,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        crate::platform::test_support::EnvRestore,
    ) {
        const VARS: &[&'static str] = &[
            "PINVOU3_ASR_CMD",
            "PINVOU3_DEEPSPEECH2_CMD",
            "PADDLESPEECH_BIN",
            "PINVOU3_ASR_TIMEOUT_SECS",
            "PINVOU3_DEEPSPEECH2_TIMEOUT_SECS",
            "PINVOU3_ASR_MODEL",
            "PINVOU3_DEEPSPEECH2_MODEL",
            "PINVOU3_ASR_LANG",
            "PINVOU3_DEEPSPEECH2_LANG",
        ];
        let (lock, restore) = crate::platform::test_support::locked_env(VARS);
        // SAFETY: ENV_LOCK is held by locked_env for the guard's lifetime.
        unsafe {
            for &name in VARS {
                std::env::remove_var(name);
            }
            std::env::set_var("PINVOU3_ASR_CMD", script);
            if let Some(secs) = timeout_secs {
                std::env::set_var("PINVOU3_ASR_TIMEOUT_SECS", secs);
            }
        }
        (lock, restore)
    }

    #[cfg(unix)]
    fn test_process_alive(pid: i32) -> bool {
        // SAFETY: libc::kill with signal 0 only probes liveness.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    fn stop_test_process(pid: i32) {
        // SAFETY: libc::kill sends SIGKILL to the test's own recorded child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }

    /// Behavioral success-path test: a descendant that inherits the output
    /// handles and outlives the direct child must not stall the caller or
    /// discard the completed transcript (the old pipe+join lane hung on it;
    /// the long-lived GUI leaked its drain threads/fds).
    #[cfg(unix)]
    #[test]
    fn gui_external_asr_lane_returns_success_without_waiting_for_a_pipe_holding_descendant() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let script = write_fake_asr_script(
            dir.path(),
            "sleep 5 &\necho $! > \"$7\"\nprintf 'hello from voice\\n'\nexit 0",
        );
        let pid_file = dir.path().join("descendant.pid");
        let (_lock, _restore) = lock_asr_env_for_fake_command(&script, None);

        let started = Instant::now();
        let result = run_local_asr_cli(&pid_file);
        let elapsed = started.elapsed();
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                stop_test_process(pid);
            }
        }

        let output = result.expect("successful child must return its transcript");
        assert_eq!(output.text, "hello from voice");
        assert_eq!(output.source, "local_cli");
        assert!(
            elapsed < Duration::from_secs(3),
            "the success path must not wait for a descendant holding the capture handles (took {elapsed:?})"
        );
    }

    /// Behavioral timeout-path test: a hung grandchild in the external ASR
    /// process group must be killed and the call must return within the
    /// timeout budget plus the bounded kill/reap tail.
    #[cfg(unix)]
    #[test]
    fn gui_external_asr_lane_timeout_kills_the_grandchild_and_stays_bounded() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let script = write_fake_asr_script(dir.path(), "sleep 30 &\necho $! > \"$7\"\nwait");
        let pid_file = dir.path().join("grandchild.pid");
        let (_lock, _restore) = lock_asr_env_for_fake_command(&script, Some("1"));

        let started = Instant::now();
        let result = run_local_asr_cli(&pid_file);
        let elapsed = started.elapsed();
        let pid = std::fs::read_to_string(&pid_file)
            .expect("fake ASR script must record its grandchild pid")
            .trim()
            .parse::<i32>()
            .expect("grandchild pid must parse");

        let mut dead = !test_process_alive(pid);
        for _ in 0..80 {
            if dead {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
            dead = !test_process_alive(pid);
        }
        if !dead {
            stop_test_process(pid);
        }

        let error = match result {
            Ok(output) => panic!(
                "a hung external ASR call must time out, got {} chars",
                output.text.chars().count()
            ),
            Err(error) => error,
        };
        assert_eq!(error.code, "asr_timeout");
        assert!(
            elapsed < Duration::from_secs(5),
            "timeout cleanup must stay bounded (took {elapsed:?})"
        );
        assert!(
            dead,
            "grandchild {pid} survived the timeout process-tree kill"
        );
    }

    #[test]
    fn summarize_reduces_status_with_body_error_to_class_and_status() {
        // error_for_status_with_body errors carry the endpoint's response
        // body; the frontend-facing summary must keep only the class and
        // status (same contract as the reqwest-error branch below), because
        // the raw string is persisted to localStorage diagnostics.
        // Mirrors the production chain exactly: the status error reaches
        // this summarizer unwrapped, so the fallthrough would surface the
        // endpoint body verbatim.
        let error = anyhow::Error::new(crate::core::model_endpoint::StatusWithBodyError::new(
            "voice postprocess chat/completions status",
            reqwest::StatusCode::BAD_REQUEST,
            Some("invalid temperature: only 1 is allowed for this model".to_string()),
        ));
        let summary = summarize_voice_postprocess_error(&error);
        assert_eq!(summary, "model endpoint http 400 Bad Request");
        assert!(
            !summary.contains("temperature"),
            "endpoint body must not reach the frontend-facing string: {summary}"
        );
    }

    #[test]
    fn summarize_passes_non_http_errors_through() {
        let error = anyhow::Error::msg("model not configured");
        assert_eq!(
            summarize_voice_postprocess_error(&error),
            "model not configured"
        );
    }

    /// Pin the call site, not just the builder: the builder pin above goes
    /// red when `voice_postprocess_request_body` itself changes, but a
    /// re-inlined body inside `call_voice_postprocess_model` would bypass it
    /// silently. The request region must build through the shared builder
    /// and must not carry a sampling parameter.
    #[test]
    fn call_voice_postprocess_model_builds_body_through_builder() {
        let source = include_str!("voice.rs");
        let start = source
            .find("async fn call_voice_postprocess_model")
            .expect("call_voice_postprocess_model definition present");
        let region = &source[start
            ..source[start..]
                .find("fn voice_postprocess_request_body")
                .expect("voice_postprocess_request_body definition present")
                + start];
        assert!(
            region.contains("voice_postprocess_request_body("),
            "call_voice_postprocess_model must build its body via \
             voice_postprocess_request_body"
        );
        assert!(
            !region.contains("\"temperature\""),
            "the postprocess request region must not re-inline a temperature \
             field"
        );
        assert!(
            region.contains("canonical_wire_model_for_provider_string(")
                && region.contains("chat_token_limit_field_for_provider_string(")
                && region.contains("apply_exact_kimi_low_effort_for_provider("),
            "call_voice_postprocess_model must canonicalize the wire model, pick \
             the token-limit field, and apply exact-route K3/K3.1 shaping"
        );
    }

    #[test]
    fn voice_postprocess_body_mirrors_engine_wire_no_temperature() {
        let body =
            voice_postprocess_request_body("k3", "sys prompt", "user content", 512, "max_tokens");
        assert!(
            body.get("temperature").is_none(),
            "aux voice body must mirror the engine wire (no temperature): a \
             hard-coded 0 400s on sampling-pinned gateways — Kimi Coding Plan \
             live 2026-09-30: only 1 is allowed for this model"
        );
        assert_eq!(body["model"], "k3");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["stream"], false);
        assert!(
            body.get("response_format").is_none(),
            "postprocess returns prose; no json mode"
        );
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "sys prompt");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "user content");
    }

    #[test]
    fn voice_postprocess_wire_body_matches_engine_on_official_routes() {
        // Direct K3.1 on the exact paired route: canonical model,
        // max_completion_tokens, top-level reasoning_effort=low.
        let wire_model = crate::core::model_wire::canonical_wire_model_for_provider_string(
            "moonshot",
            "https://api.moonshot.ai",
            "kimi-k3.1-pro",
        );
        let field = crate::core::model_wire::chat_token_limit_field_for_provider_string(
            "moonshot",
            "https://api.moonshot.ai",
            &wire_model,
        );
        assert_eq!(field, "max_completion_tokens");
        let mut body = voice_postprocess_request_body(&wire_model, "sys", "user", 512, field);
        apply_voice_reasoning_controls(
            &mut body,
            crate::platform::prefs::ModelPreset::Kimi,
            "moonshot",
            "https://api.moonshot.ai",
            &wire_model,
        );
        crate::core::model_wire::apply_exact_kimi_low_effort_for_provider(
            "moonshot",
            &mut body,
            "https://api.moonshot.ai",
            &wire_model,
        );
        assert_eq!(body["model"], "kimi-k3.1-pro");
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["max_completion_tokens"], 512);
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("thinking").is_none());

        // Membership K3.1 exact pair uses nested thinking.effort low and keeps
        // the membership max_tokens field.
        let wire_model = crate::core::model_wire::canonical_wire_model_for_provider_string(
            "moonshot",
            "https://api.kimi.com/coding/v1",
            "k3.1-pro",
        );
        let field = crate::core::model_wire::chat_token_limit_field_for_provider_string(
            "moonshot",
            "https://api.kimi.com/coding/v1",
            &wire_model,
        );
        assert_eq!(field, "max_tokens");
        let mut body = voice_postprocess_request_body(&wire_model, "sys", "user", 512, field);
        apply_voice_reasoning_controls(
            &mut body,
            crate::platform::prefs::ModelPreset::Kimi,
            "moonshot",
            "https://api.kimi.com/coding/v1",
            &wire_model,
        );
        crate::core::model_wire::apply_exact_kimi_low_effort_for_provider(
            "moonshot",
            &mut body,
            "https://api.kimi.com/coding/v1",
            &wire_model,
        );
        assert_eq!(body["model"], "k3.1-pro");
        assert_eq!(
            body["thinking"],
            json!({ "type": "enabled", "effort": "low" })
        );
        assert_eq!(body["max_tokens"], 512);
        assert!(body.get("reasoning_effort").is_none());

        // MiniMax official route canonicalizes aliases and swaps the field.
        let wire_model = crate::core::model_wire::canonical_wire_model_for_provider_string(
            "minimax",
            "https://api.minimax.io/v1",
            "minimax-m-3",
        );
        let field = crate::core::model_wire::chat_token_limit_field_for_provider_string(
            "minimax",
            "https://api.minimax.io/v1",
            &wire_model,
        );
        assert_eq!(wire_model, "MiniMax-M3");
        assert_eq!(field, "max_completion_tokens");
        let body = voice_postprocess_request_body(&wire_model, "sys", "user", 512, field);
        assert_eq!(body["model"], "MiniMax-M3");
        assert_eq!(body["max_completion_tokens"], 512);
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn sanitize_strips_one_wrapping_quote_pair_only() {
        assert_eq!(
            sanitize_voice_postprocess_output("\"你好世界\""),
            "你好世界"
        );
        assert_eq!(sanitize_voice_postprocess_output("'你好'"), "你好");
        // Content quotes must survive: dictated quotations and quoted code.
        assert_eq!(
            sanitize_voice_postprocess_output("'await' 关键字"),
            "'await' 关键字"
        );
        assert_eq!(
            sanitize_voice_postprocess_output("以引号结尾\""),
            "以引号结尾\""
        );
        // A lone quote is ambiguous output; keep it rather than emitting empty.
        assert_eq!(sanitize_voice_postprocess_output("\""), "\"");
        assert_eq!(sanitize_voice_postprocess_output("'"), "'");
        // A bare quote pair wraps an empty answer and still unwraps to empty.
        assert_eq!(sanitize_voice_postprocess_output("\"\""), "");
        assert_eq!(sanitize_voice_postprocess_output("''"), "");
        assert_eq!(sanitize_voice_postprocess_output("\u{feff}文本"), "文本");
    }

    #[test]
    fn sanitize_strips_one_wrapping_markdown_fence() {
        assert_eq!(
            sanitize_voice_postprocess_output("```text\n内容\n```"),
            "内容"
        );
        assert_eq!(sanitize_voice_postprocess_output("普通文本"), "普通文本");
    }

    #[test]
    fn sanitize_strips_leading_thinking_block_as_output_side_fallback() {
        // Paired leading think block: reasoning text must not reach the input box.
        assert_eq!(
            sanitize_voice_postprocess_output("<think>推理过程……</think>结构化结果"),
            "结构化结果"
        );
        // Whitespace before the block is tolerated.
        assert_eq!(
            sanitize_voice_postprocess_output("\n  <think>r</think>答案"),
            "答案"
        );
        // A BOM before the block must not defeat the strip: U+FEFF is not
        // White_Space, and the sanitize pipeline strips BOM only after this
        // step, so the block would otherwise leak verbatim into the input box.
        assert_eq!(
            sanitize_voice_postprocess_output("\u{feff}<think>r</think>答案"),
            "答案"
        );
        // Whitespace and BOM interleaved before the block.
        assert_eq!(
            sanitize_voice_postprocess_output(" \u{feff}\n<think>r</think>答案"),
            "答案"
        );
        // BOM right after the closing tag is also trimmed.
        assert_eq!(
            sanitize_voice_postprocess_output("<think>r</think>\u{feff}答案"),
            "答案"
        );
        // Unclosed leading block (truncation) falls through the empty-output contract.
        assert_eq!(sanitize_voice_postprocess_output("<think>被截断的推理"), "");
        // No think block: byte-identical passthrough.
        assert_eq!(sanitize_voice_postprocess_output("普通文本"), "普通文本");
        // A bare <think> in the middle is literal content, not a block.
        assert_eq!(
            sanitize_voice_postprocess_output("先说<think>再写"),
            "先说<think>再写"
        );
    }

    #[test]
    fn voice_reasoning_dialect_falls_back_to_model_name() {
        use crate::core::reasoning_dialect::aux_reasoning_dialect;
        use crate::platform::prefs::ModelPreset;
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "openai",
                "https://example.com/v1",
                "qwen2.5-72b-instruct"
            ),
            crate::core::reasoning_dialect::ReasoningDialect::QwenEnableThinking
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "openai",
                "https://example.com/v1",
                "deepseek-chat"
            ),
            crate::core::reasoning_dialect::ReasoningDialect::ThinkingDisabled
        );
        // Unknown URL and unknown model name: no dialect, as before.
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "openai",
                "https://example.com/v1",
                "meta-llama-3"
            ),
            crate::core::reasoning_dialect::ReasoningDialect::None
        );
        // The custom Responses preset rides the same URL-sniff fallback:
        // voice postprocess stays single-shot Chat (no tools), so the
        // dialect follows the endpoint/model, not the preset (the compiler
        // only pins arm exhaustiveness — this pins the semantics).
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiResponses,
                "openai",
                "https://example.com/v1",
                "qwen2.5-72b-instruct"
            ),
            crate::core::reasoning_dialect::ReasoningDialect::QwenEnableThinking
        );
    }

    #[test]
    fn voice_reasoning_dialect_kimi_membership_aliases_and_structural_hosts() {
        use crate::core::reasoning_dialect::ReasoningDialect;
        use crate::core::reasoning_dialect::aux_reasoning_dialect;
        use crate::platform::prefs::ModelPreset;
        // Direct k2.6 keeps its model-only disable contract; membership aliases
        // only disable on the exact Kimi Code / Moonshot platform routes.
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::Kimi,
                "kimi",
                "https://relay.example/v1",
                "kimi-k2.6"
            ),
            ReasoningDialect::ThinkingDisabled,
            "Kimi preset direct k2.6 must disable thinking"
        );
        for (base_url, model) in [
            ("https://api.kimi.com/coding/v1", "kimi-for-coding"),
            ("https://api.kimi.ai/coding/v1", "kimi-for-coding-highspeed"),
        ] {
            assert_eq!(
                aux_reasoning_dialect(ModelPreset::Kimi, "kimi", base_url, model),
                ReasoningDialect::ThinkingDisabled,
                "Kimi preset {model} on the exact Kimi Code route {base_url} must disable thinking"
            );
        }
        for (base_url, model) in [
            ("https://relay.example/v1", "kimi-for-coding"),
            ("https://relay.example/v1", "kimi-for-coding-highspeed"),
            (
                "https://api.kimi.ai.evil.example/coding/v1",
                "kimi-for-coding",
            ),
            ("https://api.moonshot.ai/v1", "kimi-for-coding"),
            ("https://api.moonshot.ai", "kimi-for-coding-highspeed"),
        ] {
            assert_eq!(
                aux_reasoning_dialect(ModelPreset::Kimi, "kimi", base_url, model),
                ReasoningDialect::None,
                "Kimi preset {model} on non-official relay {base_url} must not disable thinking"
            );
        }
        for model in ["k3", "k3.1-pro", "kimi-k2.7"] {
            assert_eq!(
                aux_reasoning_dialect(ModelPreset::Kimi, "kimi", "https://relay.example/v1", model),
                ReasoningDialect::None,
                "Kimi preset {model} must stay always-thinking"
            );
        }
        // URL sniff fallback for an OpenaiCompatible preset: the membership
        // alias disables on the exact Kimi Code route (route-gated like the
        // preset-driven lanes — a direct Moonshot authority is not the
        // membership route and must not disable), while lookalike hosts do
        // not sniff at all.
        for base in [
            "https://api.kimi.com/coding/v1",
            "https://api.kimi.ai/coding/v1",
        ] {
            assert_eq!(
                aux_reasoning_dialect(
                    ModelPreset::OpenaiCompatible,
                    "openai",
                    base,
                    "kimi-for-coding"
                ),
                ReasoningDialect::ThinkingDisabled,
                "{base} must shape membership aliases as Kimi"
            );
        }
        for base in [
            "https://api.moonshot.ai",
            "https://api.moonshot.cn/v1",
            "https://api.kimi.ai.evil.example/coding/v1",
            "https://api.kimi.ai@evil.example/coding/v1",
            "https://evil.example/api.kimi.ai/coding/v1",
            "https://api.moonshot.ai.evil.example/v1",
        ] {
            assert_eq!(
                aux_reasoning_dialect(
                    ModelPreset::OpenaiCompatible,
                    "openai",
                    base,
                    "kimi-for-coding"
                ),
                ReasoningDialect::None,
                "{base}: lookalike hosts must not sniff as Kimi, and direct \
                 Moonshot authorities are not the exact membership route, so \
                 the membership alias must not disable thinking"
            );
        }
        // Provider identity wins over a conflicting preset.
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::Kimi,
                "openrouter",
                "https://openrouter.ai/api/v1",
                "kimi-k2.6"
            ),
            ReasoningDialect::None,
            "openrouter provider on a Kimi preset must not get Moonshot controls"
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::Kimi,
                "openai",
                "https://relay.example/v1",
                "kimi-k2.6"
            ),
            ReasoningDialect::None,
            "concrete openai provider identity must beat the Kimi preset"
        );
        assert_eq!(
            aux_reasoning_dialect(
                ModelPreset::OpenaiCompatible,
                "moonshot",
                "https://relay.example/v1",
                "kimi-k2.6"
            ),
            ReasoningDialect::ThinkingDisabled,
            "Moonshot provider identity must win over a generic preset"
        );
    }

    /// Reproduced data-destruction regression (limits-audit r3 review M4):
    /// the clip boundary and the detection must share the exact same edge, or
    /// a rewrite computed from a clipped prefix prints `truncated: false` and
    /// the frontend lets it destroy the draft tail. 16000 chars = clean
    /// prefix; 16001 = clipped. CJK text pins char-count (not byte) semantics.
    #[test]
    fn voice_postprocess_clip_boundary_is_exact() {
        use crate::features::voice::contract::VOICE_POSTPROCESS_MAX_INPUT_CHARS;
        let at_cap = "字".repeat(VOICE_POSTPROCESS_MAX_INPUT_CHARS);
        let over_cap = format!("{at_cap}一");
        assert!(
            !voice_postprocess_input_clipped(&at_cap),
            "exactly-at-cap input must count as clean"
        );
        assert!(voice_postprocess_input_clipped(&over_cap));
        // The truncation keeps exactly the cap in chars and pairs with the
        // detection: what survives truncation is never "clipped", what is
        // dropped always is.
        let truncated = truncate_voice_postprocess_input(&over_cap);
        assert_eq!(truncated.chars().count(), VOICE_POSTPROCESS_MAX_INPUT_CHARS);
        assert_eq!(truncated, at_cap);
        assert!(!voice_postprocess_input_clipped(&truncated));
        // The disclosed VALUE is pinned too (the docs and the register row say
        // 16000): a silent revert to the pre-audit 4000 must turn this red.
        assert_eq!(VOICE_POSTPROCESS_MAX_INPUT_CHARS, 16000);
    }

    fn voice_test_bridge(
        base_url: &str,
    ) -> crate::features::assistant::platform::bridge::Pinvou3Bridge {
        use crate::features::assistant::platform::bridge::Pinvou3Bridge;
        use crate::platform::prefs::{ImageCapabilityOverride, ModelPreset, SavedModel};
        Pinvou3Bridge::test_fixture(Some(SavedModel {
            id: "voice-test".to_string(),
            name: "voice-test".to_string(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "test-model".to_string(),
            base_url: base_url.to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            auth_mode: None,
            image_capability_override: ImageCapabilityOverride::default(),
            vision_model_id: None,
            api_key: "test-key".to_string(),
            credential_ref: None,
            credential_state: Default::default(),
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        }))
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn call_voice_postprocess_model_bounds_response_bodies() {
        use crate::core::model_endpoint::{BOUNDED_JSON_BODY_CAP_BYTES, models_mock};

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ]);
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ] {
            // SAFETY: ENV_LOCK held by locked_env above; env writes are
            // serialized against the other env-writing tests.
            unsafe { std::env::remove_var(name) };
        }

        let ok = models_mock::spawn(&[(
            "/v1/chat/completions",
            200,
            r#"{"choices":[{"message":{"content":"done"}}]}"#.into(),
        )]);
        let bridge = voice_test_bridge(&ok.base_url);
        let (text, truncated) = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect("bounded voice response parses");
        assert_eq!(text, "done");
        assert!(!truncated);

        let oversized = BOUNDED_JSON_BODY_CAP_BYTES + 1;
        let over = models_mock::spawn_truncated("/v1/chat/completions", 200, "", oversized);
        let bridge = voice_test_bridge(&over.base_url);
        let err = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect_err("over-cap Content-Length must be rejected");
        assert!(
            err.to_string()
                .contains("response too large or invalid JSON"),
            "unexpected error: {err:#}"
        );

        let truncated_resp =
            models_mock::spawn_truncated("/v1/chat/completions", 200, "{\"choices\":", 512);
        let bridge = voice_test_bridge(&truncated_resp.base_url);
        let err = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect_err("mid-stream disconnect must error");
        assert!(
            err.to_string().contains("response stream interrupted"),
            "unexpected error: {err:#}"
        );
    }

    /// P2 review regression: an existing custom endpoint that serves ONLY the
    /// unversioned `{base}/chat/completions` keeps serving voice postprocess —
    /// the rewritten `/v1/chat/completions` 404s and the pre-mirror route is
    /// retried once with the identical body/headers.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn call_voice_postprocess_model_falls_back_to_unversioned_route() {
        use crate::core::model_endpoint::models_mock;

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ]);
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ] {
            // SAFETY: ENV_LOCK held by locked_env above; env writes are
            // serialized against the other env-writing tests.
            unsafe { std::env::remove_var(name) };
        }

        let ok = models_mock::spawn(&[
            ("/v1/chat/completions", 404, "{}".into()),
            (
                "/chat/completions",
                200,
                r#"{"choices":[{"message":{"content":"legacy ok"}}]}"#.into(),
            ),
        ]);
        let bridge = voice_test_bridge(&ok.base_url);
        let (text, truncated) = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect("unversioned-only endpoints keep serving voice postprocess");
        assert_eq!(text, "legacy ok");
        assert!(!truncated);
        assert_eq!(ok.hits_for("/v1/chat/completions"), 1, "primary leg once");
        assert_eq!(ok.hits_for("/chat/completions"), 1, "fallback leg once");
    }

    /// Round-34 review P2: an unversioned custom service that accepts POST
    /// `{base}/chat/completions` but refuses the inferred `/v1` join with an
    /// explicit 405 keeps its working configured route — the `/v1` is our own
    /// guess, so the method refusal points at the configured route; stopping
    /// there made postprocess fall back to unprocessed text on a service
    /// that works. The retry stays inside the shared deadline
    /// (`remaining_before_deadline` legs). Transport failures and 5xx stay
    /// distinct from the explicit method refusal: a 500 on the primary route
    /// is surfaced as-is without touching the configured route.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn call_voice_postprocess_model_falls_back_to_unversioned_route_on_405() {
        use crate::core::model_endpoint::models_mock;

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ]);
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ] {
            // SAFETY: ENV_LOCK held by locked_env above; env writes are
            // serialized against the other env-writing tests.
            unsafe { std::env::remove_var(name) };
        }

        let ok = models_mock::spawn(&[
            ("/v1/chat/completions", 405, "{}".into()),
            (
                "/chat/completions",
                200,
                r#"{"choices":[{"message":{"content":"legacy 405 ok"}}]}"#.into(),
            ),
        ]);
        let bridge = voice_test_bridge(&ok.base_url);
        let (text, truncated) = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect("a 405 on the inferred route must not lose the configured route");
        assert_eq!(text, "legacy 405 ok");
        assert!(!truncated);
        assert_eq!(ok.hits_for("/v1/chat/completions"), 1, "primary leg once");
        assert_eq!(ok.hits_for("/chat/completions"), 1, "fallback leg once");

        // A 405 that BOTH routes answer surfaces the fallback's status (the
        // retry never fabricates a success).
        let both = models_mock::spawn(&[
            ("/v1/chat/completions", 405, "{}".into()),
            ("/chat/completions", 405, "{}".into()),
        ]);
        let bridge = voice_test_bridge(&both.base_url);
        let err = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect_err("both routes refusing POST must surface the method refusal");
        assert!(
            err.to_string().contains("405"),
            "the fallback status must surface: {err:#}"
        );

        // A 500 on the primary route is a different signal: the path exists
        // and the service answered — surfaced as-is, no configured-route leg.
        let server_error = models_mock::spawn(&[
            ("/v1/chat/completions", 500, "{}".into()),
            (
                "/chat/completions",
                200,
                r#"{"choices":[{"message":{"content":"must not be reached"}}]}"#.into(),
            ),
        ]);
        let bridge = voice_test_bridge(&server_error.base_url);
        let err = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect_err("a 500 on the primary route must surface");
        assert!(
            err.to_string().contains("500"),
            "the primary status must surface: {err:#}"
        );
        assert_eq!(
            server_error.hits_for("/chat/completions"),
            0,
            "a 5xx failure must leave the configured route untouched"
        );
    }

    /// Serves two sequential POSTs on one loopback port, each answered after
    /// its own delay (review round-16 timing probe): the first answer is a
    /// 404 (driving the route-preservation fallback), the second a 200 chat
    /// body. Request bodies are drained by `Content-Length` before the delay
    /// so the client's send never stalls on the socket. A `std::net`
    /// listener, like `models_mock`; no external network.
    fn serve_delayed_404_then_200(first: Duration, second: Duration) -> String {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ok_body = r#"{"choices":[{"message":{"content":"late ok"}}]}"#;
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
    /// per-leg-timeout shape succeeding at 12,004 ms against an 8 s budget
    /// (404@6 s + 200@6 s), long after the frontend stopped waiting. The
    /// 0.2 s + 0.2 s control pins the happy path: sharing the clock must not
    /// over-tighten a comfortably-in-budget exchange.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn call_voice_postprocess_model_shares_one_deadline_across_the_route_fallback() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ]);
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ] {
            // SAFETY: ENV_LOCK held by locked_env above; env writes are
            // serialized against the other env-writing tests.
            unsafe { std::env::remove_var(name) };
        }

        let slow =
            serve_delayed_404_then_200(Duration::from_millis(1200), Duration::from_millis(1200));
        let bridge = voice_test_bridge(&slow);
        let started = Instant::now();
        let outcome = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            started + Duration::from_secs(2),
        )
        .await;
        let elapsed = started.elapsed();
        assert!(
            outcome.is_err(),
            "the fallback leg must not get a fresh full timeout: the 1.2 s + 1.2 s pair \
             succeeded at {elapsed:?} against a 2 s budget"
        );
        assert!(
            elapsed < Duration::from_millis(2400),
            "the attempt must stop at the shared deadline, took {elapsed:?}"
        );

        let fast =
            serve_delayed_404_then_200(Duration::from_millis(200), Duration::from_millis(200));
        let bridge = voice_test_bridge(&fast);
        let (text, truncated) = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .expect("a comfortably-in-budget exchange must keep succeeding");
        assert_eq!(text, "late ok");
        assert!(!truncated);
    }

    /// Review round-16 P2, slot release: the single postprocess slot must be
    /// free again the moment a deadline-bounded attempt returns. Before the
    /// shared deadline the command could keep the slot busy (a fresh full
    /// timeout per leg) long after the frontend stopped waiting at the same
    /// budget, so the next postprocess attempt fell into the busy fallback.
    /// The test walks the command's own acquire/drop discipline around a
    /// bounded attempt.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn voice_postprocess_slot_releases_after_a_deadline_bounded_attempt() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ]);
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
        ] {
            // SAFETY: ENV_LOCK held by locked_env above; env writes are
            // serialized against the other env-writing tests.
            unsafe { std::env::remove_var(name) };
        }

        assert!(
            !VOICE_POSTPROCESS_INFLIGHT.load(Ordering::Relaxed),
            "tests must observe the slot free at entry"
        );
        // The command's gate shape: compare_exchange claims the slot, the
        // guard releases it on every exit path.
        VOICE_POSTPROCESS_INFLIGHT.store(true, Ordering::Relaxed);
        let slot = VoicePostprocessSlot;
        let slow =
            serve_delayed_404_then_200(Duration::from_millis(1200), Duration::from_millis(1200));
        let bridge = voice_test_bridge(&slow);
        let started = Instant::now();
        let outcome = call_voice_postprocess_model(
            &bridge,
            "dictation",
            "raw input",
            None,
            None,
            false,
            1,
            "test-model",
            started + Duration::from_secs(2),
        )
        .await;
        assert!(
            outcome.is_err(),
            "the bounded attempt must fail at the deadline"
        );
        assert!(
            started.elapsed() < Duration::from_millis(2400),
            "the bounded attempt must return near the deadline, took {:?}",
            started.elapsed()
        );
        drop(slot);
        assert!(
            !VOICE_POSTPROCESS_INFLIGHT.load(Ordering::Relaxed),
            "the slot must be free once the bounded attempt returns"
        );
        // And the next attempt can claim it (the command's gate opens again).
        assert!(
            VOICE_POSTPROCESS_INFLIGHT
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok(),
            "a fresh postprocess attempt must be possible after the release"
        );
        VOICE_POSTPROCESS_INFLIGHT.store(false, Ordering::Relaxed);
    }
}
