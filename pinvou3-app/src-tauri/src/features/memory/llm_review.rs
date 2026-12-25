//! LLM 后台记忆复盘：触发判别、提示词、chat/completions 调用、响应清洗与
//! 自动落库。
//!
//! 抽离自 `mod.rs`。`review_turn_candidates_with_llm` 是 pub 入口；诊断日志、
//! reasoning dialect 控制、JSON 解析与候选清洗等 helper 集中在本模块内。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self as stdio, Write as IoWrite};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration as StdDuration;

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use parking_lot::Mutex;
use reqwest::Client;
use serde_json::{Value, json};

use crate::platform::paths;
use crate::platform::prefs::ModelPreset;

use super::io;
use super::types::{
    LLM_REVIEW_CONTEXT_ITEMS_MAX, LlmMemoryItem, LlmMemoryReview, MemoryReviewModel,
    MemoryReviewOutcome, MemorySuggestion, MemoryWriteEvent, ProfilePatch, SanitizedMemoryDecision,
    TurnMemoryCapture, clean_profile_memory_content, newest_never_memory_cmp,
    newest_pending_memory_cmp, normalize_preference_topic, normalize_timed_memory_topic,
    normalize_work_context_topic,
};
use super::util::{
    COMPLETED_WORK_STATUS_NEEDLES, clean_id, clean_text, contains_memory_block_marker,
    looks_completed_work_status, looks_sensitive, validate_memory_content,
};

const LLM_REVIEW_TIMEOUT: StdDuration = StdDuration::from_secs(75);

/// auto_write / auto_update confidence thresholds: the `_RELAXED` suffix marks the
/// relaxed values used when the user explicitly asked to remember (explicit_remember).
/// Both code decisions and the prompt must read from this one set of constants, so
/// prompt and implementation cannot drift; the 0.70 sanitization floor and
/// sensitive-content filtering are not part of this group and stay unchanged.
pub(super) const PROFILE_AUTO_WRITE_THRESHOLD: f32 = 0.92;
pub(super) const PROFILE_AUTO_WRITE_THRESHOLD_RELAXED: f32 = 0.85;
pub(super) const TIMED_AUTO_THRESHOLD: f32 = 0.86;
pub(super) const TIMED_AUTO_THRESHOLD_RELAXED: f32 = 0.80;
pub(super) const WORK_CONTEXT_AUTO_THRESHOLD: f32 = 0.94;
pub(super) const WORK_CONTEXT_AUTO_THRESHOLD_RELAXED: f32 = 0.90;

/// System prompt template for the per-turn review. Baseline and relaxed confidence
/// thresholds are both rendered from the same set of constants
/// ([`llm_review_prompt`] / [`explicit_signal_prompt`]): if the prompt still taught
/// stale thresholds (e.g. the baseline section was missed after a relaxation), a
/// rule-following model would emit pending_confirm inside the relaxed band, making
/// the code-side adjustment a no-op. Brace sentinels go through `replace` instead of
/// `format!` to avoid escaping the JSON examples.
pub(super) const LLM_REVIEW_PROMPT_TEMPLATE: &str = r#"你是 pinvou 的后台记忆整理器。你只做一件事：复盘刚刚这一轮对话，并对照已有记忆，输出是否需要保存、更新或跳过记忆。不要回答用户问题，不要解释你的判断。

你必须只输出 JSON，不要解释。格式：
{
  "items": [
    {
      "action": "skip | pending_confirm | auto_write | auto_update",
      "kind": "profile | preference | work_context | current_focus | recent_activity",
      "topic": "call_name | assistant_alias | answer_style | workflow_preference | document_preference | role_domain | project_context | task_pattern | tooling_context | output_expectation | current_work | completed_work",
      "content": "整理后的完整记忆内容",
      "confidence": 0.0,
      "ttl_days": null
    }
  ]
}

你会收到：
- trigger：触发原因，可能是 explicit_user_signal 或 delivery_complete。
- delivery_complete_hint：如果为 true，表示本轮可能完成了交付。你需要评估是否值得形成 recent_activity，但不要为了有交付就硬写记忆。
- current_user_message：本轮用户消息。
- assistant_response：本轮助手回复。
- delivery_summary：本轮交付物相关工具摘要，例如写入文件、修改文件、展示产物。只用于理解交付结果，不要保存工具过程。
- current_memory：当前注入给主模型的记忆摘要，仅作参考；结构化字段优先。
- existing_profile：已生效的用户资料。
- existing_preferences：已生效的长期偏好。
- existing_work_context：已生效的用户工作背景。
- active_current_focus：未过期的当前关注。
- active_recent_activity：未过期的近期动态。
- pending_memory：待用户确认的候选记忆；pending_memory_total 为 pending 总数，pending_memory_truncated=true 时表示只列出了最新的 {{LLM_REVIEW_CONTEXT_MAX}} 条，更早的候选未展示。
- never_memory：用户不希望再提示的记忆；never_memory_total 为 never 总数，never_memory_truncated=true 时表示只列出了最新的 {{LLM_REVIEW_CONTEXT_MAX}} 条，未展示的规则仍会在落库时被拦截。

记忆类别：
- profile：稳定、低敏的用户资料，例如用户希望被如何称呼、用户如何称呼助手。
- preference：长期使用习惯，例如回答风格、工作方式、文档偏好。
- work_context：用户长期工作背景，例如长期角色、领域、项目、任务类型、工具流、交付物期待。它描述用户，不描述 pinvou 的运行环境。
- current_focus：用户最近正在推进、后续短期内可能继续聊的事项，会过期。
- recent_activity：用户最近刚完成的交付、修复、报告、文档或调研，会过期。

topic 规则：
- profile 只使用 call_name 或 assistant_alias。
- preference 只使用 answer_style、workflow_preference、document_preference。
- work_context 只使用 role_domain、project_context、task_pattern、tooling_context、output_expectation。
- current_focus 使用 current_work。
- recent_activity 使用 completed_work。

判断原则：
1. 只记录以后仍然有用的信息。一次性问答、普通闲聊、临时情绪、问题本身、模型猜测都不要记。
2. 记忆必须以用户为中心。不要把 pinvou 当前模型、临时路径、调试状态、工具日志、文件原文当作用户记忆。
3. 不记录密码、手机号、证件号、token、API key、地址等敏感信息。
4. content 必须是清洗后的事实摘要，不要照抄整句，不要包含“请记住/以后你要”等命令口吻。
5. 同一主题已有记忆或 pending_memory 已覆盖（pending_memory_truncated=true 时也包括未展示的更早候选）时输出 skip。
6. 新信息修正或补充已有记忆时输出 auto_update 或 pending_confirm，并在 content 中给出合并后的完整版本，不要新增重复条目。
7. never_memory 中已有的内容不要再输出；即使 never_memory_truncated=true，未展示的 never 规则仍会阻止相同内容落库。
8. 不确定是否长期稳定时，优先 pending_confirm；不确定是否值得记时，输出 skip。

动作选择：
- skip：没有值得保存的信息，或已有记忆已经覆盖。
- pending_confirm：信息可能有用，但属于长期偏好、工作背景、敏感边界或判断不够确定，需要用户确认。
- auto_write：低敏、高置信、未来明显有用，且不会打扰用户确认也能安全保存。
- auto_update：低敏、高置信，且是对已有同主题记忆的合并或修正。

ttl_days 规则：
- profile / preference / work_context 使用 null。
- current_focus 默认使用 21。
- recent_activity 默认使用 14。

自动写入边界：
- profile 只有在用户非常明确表达，且 confidence >= {{PROFILE_AUTO_GATE}} 时才允许 auto_write。
- preference 默认 pending_confirm。
- work_context 默认 pending_confirm；只有用户明确要求记住、内容低敏且 confidence >= {{WORK_CONTEXT_AUTO_GATE}} 时，才允许 auto_write 或 auto_update。
- current_focus / recent_activity 内容清楚、低敏且 confidence >= {{TIMED_AUTO_GATE}} 时，默认使用 auto_write 或 auto_update；只有不确定、较敏感或用户可能不希望记录时才使用 pending_confirm。

近期记忆质量：
- current_focus 要写“用户正在推进什么，以及为什么后续还可能有用”。
- recent_activity 要写“完成了什么、交付物或结果是什么、后续继续该主题时有什么线索”。
- 不要只写“完成了某某某”，也不要记录普通工具过程。
- delivery_complete_hint=true 时要认真评估 recent_activity；如果交付结果清楚、低敏、对未来有用，优先 auto_write，不要仅因为它是近期动态就要求用户确认。

如果没有值得记的内容，输出 {"items":[]}。
"#;

/// Rendered review system prompt: baseline thresholds are filled in from constants
/// (see [`LLM_REVIEW_PROMPT_TEMPLATE`]).
pub(super) fn llm_review_prompt() -> String {
    LLM_REVIEW_PROMPT_TEMPLATE
        .replace(
            "{{PROFILE_AUTO_GATE}}",
            &PROFILE_AUTO_WRITE_THRESHOLD.to_string(),
        )
        .replace(
            "{{WORK_CONTEXT_AUTO_GATE}}",
            &WORK_CONTEXT_AUTO_THRESHOLD.to_string(),
        )
        .replace("{{TIMED_AUTO_GATE}}", &TIMED_AUTO_THRESHOLD.to_string())
        .replace(
            "{{LLM_REVIEW_CONTEXT_MAX}}",
            &LLM_REVIEW_CONTEXT_ITEMS_MAX.to_string(),
        )
}

/// Hard constraint appended to the system prompt when trigger is explicit_user_signal:
/// content the user explicitly asked to remember must not be skipped, and the
/// sensitive boundary stays unchanged; the relaxed confidence thresholds are also
/// restated. Relaxation is keyed on explicit_remember (see [`apply_llm_memory_review`]),
/// and the prompt must read from the same constants: if the prompt still taught the
/// baseline thresholds, a rule-following model would emit pending_confirm inside
/// the relaxed band, making the code-side relaxation a no-op.
pub(super) fn explicit_signal_prompt() -> String {
    format!(
        "\n\n本轮 trigger 为 explicit_user_signal：用户明确要求记住或表达了长期偏好。\
         用户明确要求记住的内容必须落在输出里（auto_write / auto_update / pending_confirm 之一），\
         不要输出 skip；仍不得记录敏感信息。\
         本轮置信度门槛已放宽：profile confidence >= {PROFILE_AUTO_WRITE_THRESHOLD_RELAXED} 即可 auto_write；\
         work_context confidence >= {WORK_CONTEXT_AUTO_THRESHOLD_RELAXED} 即可 auto_write / auto_update；\
         current_focus / recent_activity confidence >= {TIMED_AUTO_THRESHOLD_RELAXED}。"
    )
}

/// Output-language directive for the memory review prompt, appended to the
/// system prompt according to the UI locale.
///
/// Equivalent of the review-side `output_language_directive`
/// (features/review/mod.rs): the prompt body stays Chinese (tuned for
/// convergence; translating it line by line would introduce behavioral drift)
/// and only the **natural-language field value** (`content`) switches
/// to the target language — JSON keys and `kind` / `topic` / `action` enum
/// values stay ASCII. zh-Hans and unknown locales → None (no-op, prompt
/// unchanged).
///
/// Reachability: `enforce_memory_locale_policy` (platform/prefs/mod.rs) forces
/// `memory_enabled` back to false for non-zh-Hans UI on every load/save, so in
/// the normal flow en/ja users never run memory review. This directive is
/// defense-in-depth mirroring the review-side precedent, not a fix for a
/// reachable failure — the zh-Hans branch is the live per-review path (it
/// hard-forces Chinese `content` even in English conversations, the same
/// measured drift the review side hit); the en/ja branches only cover the
/// narrow window where the locale was switched to Chinese with "restart later",
/// memory was re-enabled, and a pre-switch engine snapshot still carries the
/// old locale.
pub(super) fn memory_output_language_directive(locale_tag: &str) -> Option<String> {
    // zh-Hans: force `content` to Simplified Chinese even when the conversation
    // is in English — the Chinese prompt body alone is not hard enough, and the
    // values drift to English in English contexts (same issue measured on the
    // review side).
    if locale_tag == "zh-Hans" {
        return Some(
            "\n\n## 输出语言(强制)\n\
             JSON 里所有自然语言字段值(content)必须用简体中文,即使本轮\
             对话是英文/日文也别跟着写。JSON 的 key、action / kind / topic 枚举值\
             保持原样 ASCII。"
                .to_string(),
        );
    }
    let lang = match locale_tag {
        "en" => "English",
        "ja" => "Japanese (日本語)",
        _ => return None, // unknown locale → keep the prompt as-is (Chinese)
    };
    Some(format!(
        "\n\n## Output Language (HARD override)\n\
         Write EVERY natural-language value in your JSON output in {lang}: `content`. \
         This OVERRIDES any wording above that asks for Chinese. Keep \
         all JSON keys and enum values (`action`, `kind`, `topic`) exactly as \
         specified — those stay ASCII/English."
    ))
}

fn memory_review_log_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 写入不含对话原文的记忆复盘诊断信息。日志达到 2 MiB 后从空文件重新开始，
/// 避免后台复盘长期运行无限占用磁盘。
pub(crate) fn append_memory_review_diagnostic(session_id: &str, stage: &str, detail: Value) {
    let _guard = memory_review_log_lock().lock();
    let path = paths::memory_review_log();
    if let Err(err) = append_memory_review_diagnostic_to(&path, session_id, stage, detail) {
        eprintln!(
            "[pinvou3-app] append memory review diagnostic failed ({}): {err}",
            path.display()
        );
    }
}

pub(super) fn append_memory_review_diagnostic_to(
    path: &Path,
    session_id: &str,
    stage: &str,
    detail: Value,
) -> stdio::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(path)
        .map(|metadata| metadata.len() >= super::types::MEMORY_REVIEW_LOG_MAX_BYTES)
        .unwrap_or(false)
    {
        fs::remove_file(path)?;
    }
    let mut line = json!({
        "ts": Utc::now().to_rfc3339(),
        "session_id": clean_id(session_id),
        "stage": clean_text(stage, 48),
        "detail": detail,
    })
    .to_string();
    line.push('\n');
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

/// Classify a review failure for the diagnostics ledger. Parse markers are
/// checked before request markers on purpose: a parse failure's chain still
/// contains "chat/completions" from the earlier request contexts, so the
/// order decides its stage. Side effect of status errors now embedding the
/// endpoint body (`error_for_status_with_body`): a 400 body that happened to
/// quote a parse marker would be filed as `parse_failed`. Diagnostics-only,
/// so the substring exposure is accepted rather than parsed around.
pub(super) fn memory_review_error_stage(error: &anyhow::Error) -> &'static str {
    let message = format!("{error:#}").to_ascii_lowercase();
    if message.contains("parse memory review")
        || message.contains("memory review response json")
        // 空响应与坏 JSON 同属响应内容异常（organize 侧同口径报错），归
        // parse_failed 而非落到 apply_failed。
        || message.contains("empty response")
    {
        "parse_failed"
    } else if message.contains("chat/completions")
        || message.contains("memory review client")
        || message.contains("error sending request")
    {
        "request_failed"
    } else {
        "apply_failed"
    }
}

pub async fn review_turn_candidates_with_llm(
    bridge: &(impl MemoryReviewModel + ?Sized),
    capture: &TurnMemoryCapture,
    session_id: &str,
) -> Result<MemoryReviewOutcome> {
    let user = clean_text(&capture.user, 4000);
    let assistant = clean_text(&capture.assistant, 4000);
    let delivery_summary = capture
        .tool_summaries
        .iter()
        .map(|s| clean_text(s, 600))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let explicit_signal = has_memory_review_signal(&user);
    // Write consequences (threshold relaxation + the no-skip hard constraint) are
    // driven by the narrow explicit remember request; the wide set only decides
    // whether a review is initiated (see the has_explicit_remember_signal docs).
    let explicit_remember = has_explicit_remember_signal(&user);
    let delivery_complete =
        capture.delivery_complete || assistant_suggests_delivery_complete(&user, &assistant);
    let skip_reason = if user.is_empty() {
        Some("empty_user_message")
    } else if looks_sensitive(&user) {
        Some("sensitive_content")
    } else if !explicit_signal && !delivery_complete {
        Some("no_review_signal")
    } else {
        None
    };
    if let Some(reason) = skip_reason {
        append_memory_review_diagnostic(
            session_id,
            "skipped",
            json!({
                "reason": reason,
                "user_chars": user.chars().count(),
                "assistant_chars": assistant.chars().count(),
                "tool_summary_count": delivery_summary.len(),
            }),
        );
        return Ok(MemoryReviewOutcome::default());
    }

    let trigger = if delivery_complete {
        "delivery_complete"
    } else {
        "explicit_user_signal"
    };
    append_memory_review_diagnostic(
        session_id,
        "triggered",
        json!({
            "trigger": trigger,
            "explicit_signal": explicit_signal,
            "explicit_remember": explicit_remember,
            "provider": bridge.memory_provider(),
            "model": bridge.memory_model(),
            "user_chars": user.chars().count(),
            "assistant_chars": assistant.chars().count(),
            "tool_summary_count": delivery_summary.len(),
        }),
    );
    let review = match request_llm_memory_review(
        bridge,
        &user,
        &assistant,
        trigger,
        explicit_remember,
        &delivery_summary,
    )
    .await
    {
        Ok(review) => review,
        Err(error) => {
            append_memory_review_diagnostic(
                session_id,
                memory_review_error_stage(&error),
                json!({ "error": clean_text(&format!("{error:#}"), 500) }),
            );
            return Err(error);
        }
    };
    let received_items = review.items.len();
    let mut action_counts = BTreeMap::<String, usize>::new();
    for item in &review.items {
        *action_counts
            .entry(clean_text(&item.action, 24))
            .or_default() += 1;
    }
    let outcome = match apply_llm_memory_review(review, explicit_remember) {
        Ok(outcome) => outcome,
        Err(error) => {
            append_memory_review_diagnostic(
                session_id,
                memory_review_error_stage(&error),
                json!({ "error": clean_text(&format!("{error:#}"), 500) }),
            );
            return Err(error);
        }
    };
    append_memory_review_diagnostic(
        session_id,
        "completed",
        json!({
            "received_items": received_items,
            "model_action_counts": action_counts,
            "auto_event_count": outcome.events.len(),
            "pending_candidate_count": outcome.pending.len(),
            "result": if outcome.pending.is_empty() && outcome.events.is_empty() {
                "no_memory_change"
            } else if outcome.pending.is_empty() {
                "auto_written"
            } else {
                "candidate_created"
            },
        }),
    );
    Ok(outcome)
}

/// CJK "user explicitly asked to remember" phrases (no case to fold). Kept as a
/// dedicated constant so the narrow write-consequence set and the wide
/// review-trigger set share one source and cannot drift apart.
const REMEMBER_REQUEST_PHRASES_CJK: [&str; 7] = [
    "记住",
    "记一下",
    "帮我记",
    "记录一下",
    "记着",
    "记好",
    "记牢",
];
/// ASCII "explicitly asked to remember" phrases; matched against lowercased text.
/// Apostrophe phrases list both the straight quote and U+2019 (the default on
/// many keyboards); `to_lowercase` does not fold the typographic one.
const REMEMBER_REQUEST_PHRASES_ASCII: [&str; 4] = [
    "keep in mind",
    "don't forget",
    "don’t forget",
    "do not forget",
];
/// Wider status/context words that only suggest the turn may contain memorable
/// content: they trigger a per-turn review but carry no relaxed write
/// consequences.
const REVIEW_STATUS_HINT_PHRASES_CJK: [&str; 27] = [
    "以后",
    "之后",
    "叫我",
    "称呼我",
    "我叫你",
    "你的名字",
    "我喜欢",
    "我不喜欢",
    "我偏好",
    "我的习惯",
    "默认",
    "优先",
    "尽量",
    "别太",
    "不要太",
    "长期",
    "经常",
    "负责",
    "参与",
    "最近",
    "这周",
    "本周",
    "目前在",
    "主要在",
    "正在",
    "后面还",
    "继续",
];

fn hits_any(needles: &[&str], haystack: &str) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

pub(super) fn has_memory_review_signal(user: &str) -> bool {
    has_explicit_remember_signal(user) || hits_any(&REVIEW_STATUS_HINT_PHRASES_CJK, user)
}

/// Narrow-scope "user explicitly asked to remember" detection: only when a
/// remember-request phrase itself hits do we append the "no skip" hard constraint
/// and relax the auto_write confidence thresholds. The wide set in
/// [`has_memory_review_signal`] (status words like "最近" (recently) / "正在"
/// (currently) / "继续" (continue) / "优先" (prefer)) still decides whether a
/// review is initiated — those words only mean this turn might contain memorable
/// content, not an explicit record request, so they carry no relaxed write
/// consequences.
pub(super) fn has_explicit_remember_signal(user: &str) -> bool {
    // CJK morphemes have no case, so match against the raw text; ASCII phrases match
    // after to_lowercase, covering case variants like "Remember" / "REMEMBER".
    let lower = user.to_lowercase();
    hits_any(&REMEMBER_REQUEST_PHRASES_CJK, user)
        || hits_any(&REMEMBER_REQUEST_PHRASES_ASCII, &lower)
        || contains_imperative_remember(&lower)
}

/// "remember" matches only in imperative position (word-initial at sentence start,
/// after punctuation, or after "please"): explicit_user_signal carries the actual
/// write consequence of relaxing auto_write thresholds in this module, while
/// remember inside statements and questions like "Do you remember...?" /
/// "I don't remember ..." is not a record request — err on the narrow side.
fn contains_imperative_remember(lower: &str) -> bool {
    const NEEDLE: &str = "remember";
    let mut from = 0;
    while let Some(pos) = lower[from..].find(NEEDLE) {
        let start = from + pos;
        let after = &lower[start + NEEDLE.len()..];
        let word_end = !after.starts_with(|c: char| c.is_ascii_alphabetic());
        let before = lower[..start].trim_end();
        let lead = before.is_empty()
            || before.ends_with(['.', ',', '!', '?', ';', ':'])
            || before.ends_with("please");
        if word_end && lead {
            return true;
        }
        from = start + NEEDLE.len();
    }
    false
}

pub(super) fn assistant_suggests_delivery_complete(user: &str, assistant: &str) -> bool {
    let user = user.trim();
    let assistant = assistant.trim();
    if user.is_empty() || assistant.is_empty() {
        return false;
    }
    if assistant.chars().count() < 8 || looks_sensitive(assistant) {
        return false;
    }
    let negative = [
        "无法完成",
        "不能完成",
        "没完成",
        "未完成",
        "还没完成",
        "没有完成",
        "无法生成",
        "不能生成",
        "没生成",
        "无法修复",
        "不能修复",
    ];
    if negative.iter().any(|needle| assistant.contains(needle)) {
        return false;
    }
    COMPLETED_WORK_STATUS_NEEDLES
        .iter()
        .any(|needle| assistant.contains(needle))
}

/// Shared transport for the two memory LLM calls (the per-turn review and the
/// organize pass): client build, served-name resolution (vLLM probing), the
/// native Anthropic Messages call for the official preset, otherwise an
/// OpenAI-style chat/completions POST with `json_object` and the shared
/// reasoning-dialect controls. Returns the assistant message content.
///
/// `label` ("review" / "organize") only feeds the error-context strings. A
/// `finish_reason: "length"` response is reported as truncation instead of
/// surfacing downstream as a confusing JSON parse error. The Anthropic branch
/// keeps its pre-fix behavior (a truncated response still fails as a parse
/// error) and only logs stop_reason, now that post_anthropic_messages exposes
/// it — making it an error here would change memory outcomes, out of scope.
pub(super) async fn send_memory_llm_request(
    bridge: &(impl MemoryReviewModel + ?Sized),
    label: &str,
    prompt: &str,
    user_content: &str,
    max_tokens: u32,
    timeout: StdDuration,
) -> Result<String> {
    let client = Client::builder()
        .timeout(timeout)
        .build()
        .with_context(|| format!("build memory {label} client"))?;
    let base_url = bridge.memory_base_url();
    let url = crate::core::model_endpoint::chat_completions_url(&base_url);
    let provider = bridge.memory_provider();
    let preset = bridge.memory_model_preset();
    let model_name = if provider == "vllm" || provider == "tachyon" {
        // The served-name probe uses an inference-same-origin key:
        // authenticated vLLM 401s on /v1/models. resolve_served_model keeps a
        // configured name the server lists (LM Studio/Ollama expose every
        // downloaded model; the first entry is unrelated to the user's pick)
        // and only follows the served name on single-model servers.
        crate::features::monitor::resolve_served_model(
            &base_url,
            Some(bridge.memory_api_key().as_str()),
            &bridge.memory_model(),
        )
        .await
        .0
    } else {
        bridge.memory_model()
    };
    // The official Anthropic endpoint uses a native Messages protocol direct
    // call (x-api-key auth, standalone system field, no response_format).
    if preset == ModelPreset::Anthropic {
        let completion = crate::core::model_endpoint::post_anthropic_messages(
            &client,
            &base_url,
            &bridge.memory_api_key(),
            &model_name,
            prompt,
            user_content,
            max_tokens,
            &bridge.aux_conversation_key("memory-review"),
        )
        .await?;
        if completion.stop_reason.as_deref() == Some("max_tokens") {
            log::debug!(
                "[memory {label}] anthropic response truncated (stop_reason=max_tokens); \
                 kept as-is, it will surface through the JSON parse path"
            );
        }
        return Ok(completion.text);
    }
    let wire_model = crate::core::model_wire::canonical_wire_model_for_provider_string(
        &provider,
        &base_url,
        &model_name,
    );
    let max_tokens_field = crate::core::model_wire::chat_token_limit_field_for_provider_string(
        &provider,
        &base_url,
        &wire_model,
    );
    let mut body = memory_review_request_body(
        &wire_model,
        prompt,
        user_content,
        max_tokens,
        max_tokens_field,
    );
    apply_memory_review_reasoning_controls(&mut body, preset, &provider, &base_url, &wire_model);
    crate::core::model_wire::apply_exact_kimi_low_effort_for_provider(
        &provider,
        &mut body,
        &base_url,
        &wire_model,
    );
    // A keyless-declared endpoint receives no Authorization header at all —
    // an empty `Bearer ` would contradict the toggle's "no credentials are
    // sent" contract (keyed records keep the bearer; undeclared empty-key
    // records keep the historical empty-bearer shape).
    let mut request = client.post(url);
    if !bridge.memory_declares_no_auth() {
        request = request.bearer_auth(bridge.memory_api_key());
    }
    let resp = crate::core::model_endpoint::with_opencode_session_header(
        request,
        &base_url,
        &bridge.aux_conversation_key("memory-review"),
    )
    .json(&body)
    .send()
    .await
    .with_context(|| format!("post memory {label} chat/completions"))?;
    let mut resp = crate::core::model_endpoint::error_for_status_with_body(
        resp,
        &format!("memory {label} chat/completions status"),
    )
    .await?;
    let value: Value = crate::core::endpoint_discovery::read_json_body_bounded(
        &mut resp,
        crate::core::model_endpoint::BOUNDED_JSON_BODY_CAP_BYTES,
    )
    .await
    .map_err(|fail| anyhow!("parse memory {label} response json: {}", fail.json_detail()))?;
    if value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        == Some("length")
    {
        return Err(anyhow!(
            "memory {label} response was truncated (finish_reason=length); the model hit \
             max_tokens before producing complete JSON"
        ));
    }
    Ok(value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

/// Bound the review prompt's pending/never context: the stores allow 200 rows
/// each with per-field caps that are still large in CJK text, so serializing
/// every row with its metadata made each background review scale with store
/// occupancy. Keep only the newest `LLM_REVIEW_CONTEXT_ITEMS_MAX` rows and the
/// fields the review decision actually needs; totals/truncation are disclosed
/// in the request payload and the apply path enforces never-memory blocking
/// against the full store.
fn review_pending_projection(
    items: impl IntoIterator<Item = super::types::PendingMemoryItem>,
) -> (Vec<Value>, usize) {
    let mut items: Vec<_> = items.into_iter().collect();
    let total = items.len();
    items.sort_by(newest_pending_memory_cmp);
    items.truncate(LLM_REVIEW_CONTEXT_ITEMS_MAX);
    let rows = items
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "kind": item.kind,
                "topic": item.topic,
                "content": item.content,
            })
        })
        .collect();
    (rows, total)
}

fn review_never_projection(
    items: impl IntoIterator<Item = super::types::NeverMemoryItem>,
) -> (Vec<Value>, usize) {
    let mut items: Vec<_> = items.into_iter().collect();
    let total = items.len();
    items.sort_by(newest_never_memory_cmp);
    items.truncate(LLM_REVIEW_CONTEXT_ITEMS_MAX);
    let rows = items
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "pattern": item.pattern,
                "reason": item.reason,
            })
        })
        .collect();
    (rows, total)
}

async fn request_llm_memory_review(
    bridge: &(impl MemoryReviewModel + ?Sized),
    user: &str,
    assistant: &str,
    trigger: &str,
    explicit_remember: bool,
    delivery_summary: &[String],
) -> Result<LlmMemoryReview> {
    let current_memory = super::render::render_memory_block()
        .map(|(block, _)| block)
        .unwrap_or_default();
    let existing_profile = io::load_profile().unwrap_or_default();
    let existing_preferences = io::list_preferences().unwrap_or_default();
    let existing_work_context = io::load_work_context().unwrap_or_default();
    let focus_items = io::load_current_focus().unwrap_or_default();
    let active_current_focus = io::active_timed_memory(&focus_items, Utc::now())
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let activity_items = io::load_recent_activity().unwrap_or_default();
    let active_recent_activity = io::active_timed_memory(&activity_items, Utc::now())
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let (pending, pending_total) = review_pending_projection(
        io::load_pending_memory()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| item.status == super::types::PENDING_STATUS_PENDING),
    );
    let (never, never_total) = review_never_projection(io::load_never_memory().unwrap_or_default());
    let pending_truncated = pending_total > pending.len();
    let never_truncated = never_total > never.len();
    let user_content = json!({
        "trigger": trigger,
        "delivery_complete_hint": trigger == "delivery_complete",
        "current_user_message": user,
        "assistant_response": assistant,
        "delivery_summary": delivery_summary,
        "current_memory": current_memory,
        "existing_profile": existing_profile,
        "existing_preferences": existing_preferences,
        "existing_work_context": existing_work_context,
        "active_current_focus": active_current_focus,
        "active_recent_activity": active_recent_activity,
        "pending_memory": pending,
        "pending_memory_total": pending_total,
        "pending_memory_truncated": pending_truncated,
        "never_memory": never,
        "never_memory_total": never_total,
        "never_memory_truncated": never_truncated,
    })
    .to_string();
    // Append the output-language directive per locale, mirroring the review-side
    // output_language_directive precedent (defense-in-depth: memory is disabled
    // for non-Chinese UIs by enforce_memory_locale_policy; see the
    // memory_output_language_directive docs for reachability).
    let mut prompt = llm_review_prompt();
    // Drive the hard constraint with explicit_remember (not trigger): relaxation is
    // keyed on explicit_remember, so the two must toggle together; otherwise a turn
    // could end up with "thresholds relaxed but the prompt not forbidding skip"
    // (e.g. when explicit_signal and delivery_complete coexist).
    if explicit_remember {
        prompt.push_str(&explicit_signal_prompt());
    }
    if let Some(suffix) = memory_output_language_directive(&bridge.memory_locale_tag()) {
        prompt.push_str(&suffix);
    }
    let content = send_memory_llm_request(
        bridge,
        "review",
        &prompt,
        &user_content,
        900,
        LLM_REVIEW_TIMEOUT,
    )
    .await?;
    parse_llm_memory_review(&content)
}

/// One-shot Chat Completions body for memory review/consolidation. Field set
/// mirrors the main-session engine wire (`model`/`messages`/token-limit field/
/// `stream`, and — pinned by foundation tests — **no `temperature`**): a
/// hard-coded 0 400s on gateways that pin sampling server-side (Kimi Coding
/// Plan, live-probed 2026-09-30: "invalid temperature: only 1 is allowed for
/// this model"). `response_format` is deliberate additive drift (guided JSON,
/// same rationale as the model-review body). Single source so the wire-drift
/// budget stays testable.
pub(super) fn memory_review_request_body(
    model: &str,
    prompt: &str,
    user_content: &str,
    max_tokens: u32,
    max_tokens_field: &str,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": prompt },
            { "role": "user", "content": user_content }
        ],
        "stream": false,
        "response_format": { "type": "json_object" }
    });
    body[max_tokens_field] = json!(max_tokens);
    body
}

/// Apply a parsed review result. `explicit_remember` means this turn hit an explicit
/// "remember" (记住) style record request (narrow scope, [`has_explicit_remember_signal`]):
/// the auto_write / auto_update confidence thresholds are relaxed per the module-top
/// constants (profile / timed / work_context); the 0.70 sanitization floor and
/// sensitive filtering are unchanged.
pub(super) fn apply_llm_memory_review(
    review: LlmMemoryReview,
    explicit_remember: bool,
) -> Result<MemoryReviewOutcome> {
    let timed_auto_threshold = if explicit_remember {
        TIMED_AUTO_THRESHOLD_RELAXED
    } else {
        TIMED_AUTO_THRESHOLD
    };
    let work_context_auto_threshold = if explicit_remember {
        WORK_CONTEXT_AUTO_THRESHOLD_RELAXED
    } else {
        WORK_CONTEXT_AUTO_THRESHOLD
    };
    let mut outcome = MemoryReviewOutcome::default();
    for raw in review.items {
        let Some(decision) = sanitize_llm_memory_item(raw, explicit_remember) else {
            continue;
        };
        let suggestion = decision.suggestion;
        // The prompt only carries the newest bounded context window; enforce
        // the user's never-memory boundary against the full store on every
        // apply path so an older blocked pattern cannot be resurrected.
        if io::blocked_by_never_memory(&suggestion.content).context("check never memory guard")? {
            continue;
        }
        if decision.action == "auto_write" && suggestion.kind == "profile" {
            if let Some(event) = auto_write_profile_suggestion(&suggestion)? {
                outcome.events.push(event);
            }
            continue;
        }
        if matches!(
            suggestion.kind.as_str(),
            "current_focus" | "recent_activity"
        ) && matches!(decision.action.as_str(), "auto_write" | "auto_update")
            && decision.confidence >= timed_auto_threshold
        {
            match io::upsert_timed_memory_locked(
                &suggestion.kind,
                &suggestion.topic,
                &suggestion.content,
                &suggestion.source,
                decision.ttl_days,
            ) {
                Ok(item) => outcome.events.push(MemoryWriteEvent {
                    kind: item.kind,
                    action: "remembered".to_string(),
                    id: item.id,
                    text: item.text,
                }),
                Err(err) if err.kind() == stdio::ErrorKind::InvalidInput => {}
                Err(err) => return Err(err).context("auto write timed memory"),
            }
            continue;
        }
        if suggestion.kind == "work_context"
            && matches!(decision.action.as_str(), "auto_write" | "auto_update")
            && decision.confidence >= work_context_auto_threshold
        {
            match io::upsert_work_context_locked(&suggestion, decision.confidence) {
                Ok(item) => outcome.events.push(MemoryWriteEvent {
                    kind: item.kind,
                    action: "remembered".to_string(),
                    id: item.id,
                    text: item.text,
                }),
                Err(err) if err.kind() == stdio::ErrorKind::InvalidInput => {}
                Err(err) => return Err(err).context("auto write work context"),
            }
            continue;
        }
        match io::enqueue_memory_candidate(suggestion) {
            Ok(item) => outcome.pending.push(item),
            Err(err) if err.kind() == stdio::ErrorKind::InvalidInput => {}
            Err(err) => return Err(err).context("enqueue llm memory candidate"),
        }
    }
    Ok(outcome)
}

pub(super) fn sanitize_llm_memory_item(
    raw: LlmMemoryItem,
    explicit_remember: bool,
) -> Option<SanitizedMemoryDecision> {
    let action = clean_text(&raw.action, 24);
    if action == "skip" || raw.confidence < 0.70 {
        return None;
    }
    if !matches!(
        action.as_str(),
        "pending_confirm" | "auto_write" | "auto_update"
    ) {
        return None;
    }
    let raw_kind = clean_text(&raw.kind, 24);
    let mut kind = match raw_kind.as_str() {
        "profile" => "profile".to_string(),
        "work_context" => "work_context".to_string(),
        "current_focus" => "current_focus".to_string(),
        "recent_activity" => "recent_activity".to_string(),
        "recent_work" => {
            if looks_completed_work_status(&raw.content) {
                "recent_activity".to_string()
            } else {
                "current_focus".to_string()
            }
        }
        _ => "preference".to_string(),
    };
    let mut topic = clean_text(&raw.topic, 40);
    // Per-store cap shared with the io write path (and the organize validator),
    // matched by the pre-normalization kind: a candidate that passes here is
    // stored verbatim instead of being silently truncated on write.
    let content_cap = match kind.as_str() {
        "preference" => io::PREFERENCE_TEXT_MAX_CHARS,
        "work_context" => io::WORK_CONTEXT_TEXT_MAX_CHARS,
        _ => io::TIMED_TEXT_MAX_CHARS,
    };
    let mut content = super::util::clean_candidate_sentence(&raw.content, content_cap);
    if content.is_empty() || looks_sensitive(&content) {
        return None;
    }
    // Memory-block markers are the render layer's structural boundary (the
    // <pinvou_user_memory> block in render.rs): content carrying one could forge
    // or prematurely close that boundary inside the runtime memory block — same
    // drop policy as the organize validator.
    if contains_memory_block_marker(&content) {
        return None;
    }
    if raw_kind == "recent_work" {
        topic = if kind == "recent_activity" {
            "completed_work".to_string()
        } else {
            "current_work".to_string()
        };
    }
    if topic == "call_name" || topic == "assistant_alias" {
        kind = "profile".to_string();
    }
    if kind == "current_focus" && topic == "completed_work" {
        kind = "recent_activity".to_string();
    }
    if kind == "recent_activity" && topic == "current_work" {
        kind = "current_focus".to_string();
    }

    if kind == "profile" {
        topic = match topic.as_str() {
            "assistant_alias" => "assistant_alias".to_string(),
            "call_name" => "call_name".to_string(),
            _ => return None,
        };
        content = super::util::clean_memory_label(&clean_profile_memory_content(&content, &topic))?;
        // Profile-memory threshold relaxed when the user explicitly asked to remember
        // (single source of truth: the module-top constants).
        let profile_auto_write_threshold = if explicit_remember {
            PROFILE_AUTO_WRITE_THRESHOLD_RELAXED
        } else {
            PROFILE_AUTO_WRITE_THRESHOLD
        };
        if action == "auto_write" && raw.confidence < profile_auto_write_threshold {
            return None;
        }
    } else if matches!(kind.as_str(), "current_focus" | "recent_activity") {
        if !validate_memory_content(&kind, &content) {
            return None;
        }
        topic = normalize_timed_memory_topic(&kind);
    } else if kind == "work_context" {
        if !validate_memory_content(&kind, &content) {
            return None;
        }
        topic = normalize_work_context_topic(&topic);
    } else {
        kind = "preference".to_string();
        if !validate_memory_content(&kind, &content) {
            return None;
        }
        topic = normalize_preference_topic(&topic);
    }

    Some(SanitizedMemoryDecision {
        action,
        suggestion: MemorySuggestion {
            kind,
            topic,
            content,
            source: "llm_review".to_string(),
        },
        confidence: raw.confidence,
        ttl_days: raw.ttl_days,
    })
}

fn auto_write_profile_suggestion(
    suggestion: &MemorySuggestion,
) -> Result<Option<MemoryWriteEvent>> {
    let mut patch = ProfilePatch::default();
    let current = io::load_profile().context("load profile for auto memory write")?;
    let (id, text) = match suggestion.topic.as_str() {
        "call_name" if suggestion.content != current.identity.call_name => {
            patch.call_name = Some(suggestion.content.clone());
            (
                "profile.call_name".to_string(),
                format!("称呼：{}", suggestion.content),
            )
        }
        "assistant_alias" if suggestion.content != current.identity.assistant_alias => {
            patch.assistant_alias = Some(suggestion.content.clone());
            (
                "profile.assistant_alias".to_string(),
                format!("助手昵称：{}", suggestion.content),
            )
        }
        _ => return Ok(None),
    };
    io::update_profile(patch).context("auto write profile memory")?;
    Ok(Some(MemoryWriteEvent {
        kind: "profile".to_string(),
        action: "remembered".to_string(),
        id,
        text,
    }))
}

pub(super) fn parse_llm_memory_review(content: &str) -> Result<LlmMemoryReview> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        // Empty content (missing choices / non-string content / refusal / content
        // filtering) is a transport- or model-side anomaly, not "no items": treat it
        // as a failure to avoid producing a fake successful no_change outcome. A
        // semantic no-op is emitting {"items":[]}.
        return Err(anyhow!("memory review returned an empty response"));
    }
    match serde_json::from_str::<LlmMemoryReview>(trimmed) {
        Ok(review) => Ok(review),
        Err(first_err) => {
            let Some(json_text) = extract_json_object(trimmed) else {
                return Err(first_err).context("parse memory review json");
            };
            serde_json::from_str::<LlmMemoryReview>(json_text)
                .context("parse extracted memory review json")
        }
    }
}

/// Extract the JSON object between the first `{` and the last `}` of a response
/// that wrapped its JSON in prose or code fences. Shared by both memory LLM
/// parsers (review / organize).
pub(super) fn extract_json_object(value: &str) -> Option<&str> {
    let start = value.find('{')?;
    let end = value.rfind('}')?;
    (start <= end).then(|| &value[start..=end])
}

pub(super) fn apply_memory_review_reasoning_controls(
    body: &mut Value,
    preset: ModelPreset,
    provider: &str,
    base_url: &str,
    model: &str,
) {
    crate::core::reasoning_dialect::apply_reasoning_dialect_controls(
        body,
        memory_review_reasoning_dialect(preset, provider, base_url, model),
    );
}

fn memory_review_reasoning_dialect(
    preset: ModelPreset,
    provider: &str,
    base_url: &str,
    model: &str,
) -> crate::core::reasoning_dialect::ReasoningDialect {
    use crate::core::reasoning_dialect::{
        ReasoningDialect, kimi_supports_disabled_thinking_on_route, reasoning_dialect_from_base_url,
    };
    if provider == "vllm" || provider == "tachyon" || preset == ModelPreset::LocalVllm {
        return ReasoningDialect::VllmChatTemplate;
    }
    if provider == "deepseek" || preset == ModelPreset::Deepseek {
        return ReasoningDialect::ThinkingDisabled;
    }
    match preset {
        ModelPreset::Qwen => ReasoningDialect::QwenEnableThinking,
        ModelPreset::Doubao | ModelPreset::Glm | ModelPreset::Mimo => {
            ReasoningDialect::ThinkingDisabled
        }
        ModelPreset::Minimax => ReasoningDialect::Minimax,
        ModelPreset::Kimi => {
            // Wave 3 统一：使用共享的 kimi_supports_disabled_thinking（memory/voice
            // 共用；review 自 2026-11-06 起改走永不关闭的
            // features/review::apply_review_thinking_controls，不再经本模块）。
            // 原 memory 用 model.contains("k2.6")||model.contains("kimi-k2") 门控更宽，
            // After unification, direct kimi-k2.5/k2.6 and the Kimi Code
            // membership aliases (kimi-for-coding / kimi-for-coding-highspeed)
            // are also recognized, while k2.7/thinking variants and the
            // always-thinking K3/K3.1 families are correctly excluded.
            if kimi_supports_disabled_thinking_on_route(base_url, model) {
                ReasoningDialect::ThinkingDisabled
            } else {
                ReasoningDialect::None
            }
        }
        // LocalVllm / Deepseek never reach this fallback (both presets are
        // intercepted by the preceding `provider`/`preset` ifs), so the
        // remaining presets share the URL-sniff fallback below.
        _ => {
            // 先取共享的 URL sniff 结果;若 URL 无法识别厂商,回退到 model 名匹配
            // (保留原 memory 的 model.contains 回退,覆盖自定义 OpenAI 兼容端点)。
            let d = reasoning_dialect_from_base_url(base_url, model);
            if matches!(d, ReasoningDialect::None) {
                let lower = model.to_ascii_lowercase();
                if lower.contains("qwen") {
                    return ReasoningDialect::QwenEnableThinking;
                }
                if lower.contains("deepseek") {
                    return ReasoningDialect::ThinkingDisabled;
                }
            }
            d
        }
    }
}
