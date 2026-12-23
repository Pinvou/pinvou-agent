//! `strict_mode` 严格错误校验回归。
//!
//! 这三个测试原属 `l1_dialog_harness.rs`，是确定性纯函数校验：只依赖
//! `deepseek_tui` 的 `Event` / `ErrorEnvelope` / `TurnOutcomeStatus` / `Usage`，
//! 不触碰 `AppEngine` / `Pinvou3Bridge`。作为 `pinvou3_lib` 的单测模块随现有
//! `cargo test --lib` 一起链接和执行，避免再启动一个 integration test 目标，
//! 重复编译并链接 fastembed / tauri / aws-lc-sys 全树。
//!
//! 真 vLLM 端到端 scenario 仍留在 `l1_dialog_harness.rs`（`#[ignore]`，需 vLLM
//! 在线、按需手跑）；本模块只跑不依赖运行时与外部模型的确定性校验，CI 可常跑。
//!
//! The pure helpers below originate from same-named functions in
//! `l1_dialog_harness.rs` (that copy is also used by the real-model scenario
//! and cannot be moved out wholesale); this module's `TurnSummary` /
//! `summarize` keep only the fields these three tests read, so the two
//! same-named structures are no longer field-for-field identical — evaluate
//! both sides when changing either.

use deepseek_tui::core::events::{Event, TurnOutcomeStatus};
use deepseek_tui::error_taxonomy::ErrorEnvelope;

// 生产符号：引擎事件消费侧的权威终态跟踪器（engine_support.rs）。断言它而不是
// 本模块自建的 helper——自建 helper 只自证自话，任何生产漂移都不会让测试变红。
use super::engine_support::{EngineTurnSignal, TurnCompletionTracker};

/// Aggregate a finished scenario run (this copy keeps only the fields the
/// three tests in this module read).
struct TurnSummary {
    /// Engine 在 turn 内发出的错误；严格真模型验收中任意一条都必须失败。
    engine_errors: Vec<String>,
    /// TurnComplete 报告的权威终态；None 表示未收到完整终态。
    terminal_status: Option<TurnOutcomeStatus>,
    /// TurnComplete 携带的终态错误。
    terminal_error: Option<String>,
}

fn summarize(timeline: &[(f64, Event)]) -> TurnSummary {
    let mut engine_errors = Vec::new();
    let mut terminal_status = None;
    let mut terminal_error = None;
    for (_t, e) in timeline {
        match e {
            Event::Error { envelope, .. } => {
                engine_errors.push(format!("{}: {}", envelope.code, envelope.message));
            }
            Event::TurnComplete { status, error, .. } => {
                terminal_status = Some(*status);
                terminal_error = error.clone();
            }
            _ => {}
        }
    }
    TurnSummary {
        engine_errors,
        terminal_status,
        terminal_error,
    }
}

fn validate_engine_errors(engine_errors: &[String], strict: bool) -> Result<(), String> {
    if strict && !engine_errors.is_empty() {
        return Err(format!(
            "turn 收到 {} 个 Engine Error: {}",
            engine_errors.len(),
            engine_errors.join(" | ")
        ));
    }
    Ok(())
}

fn validate_terminal_outcome(summary: &TurnSummary, strict: bool) -> Result<(), String> {
    if !strict {
        return Ok(());
    }

    match summary.terminal_status {
        Some(TurnOutcomeStatus::Completed) if summary.terminal_error.is_none() => Ok(()),
        Some(status) => Err(format!(
            "turn 终态不是无错误的 Completed: status={status:?}, error={:?}",
            summary.terminal_error
        )),
        None => Err("turn 未收到 TurnComplete 权威终态".to_string()),
    }
}

#[test]
fn strict_mode_rejects_runtime_engine_error() {
    let timeline = vec![(
        0.1,
        Event::error(ErrorEnvelope::classify(
            "stream read error: response body decode failed".to_string(),
            true,
        )),
    )];
    let summary = summarize(&timeline);

    assert_eq!(summary.engine_errors.len(), 1);
    assert!(summary.engine_errors[0].contains("stream read error"));
    assert!(validate_engine_errors(&summary.engine_errors, true).is_err());
    assert!(validate_engine_errors(&summary.engine_errors, false).is_ok());
    assert!(validate_engine_errors(&[], true).is_ok());
}

#[test]
fn strict_mode_rejects_failed_turn_without_error_event() {
    use deepseek_tui::models::Usage;

    let timeline = vec![(
        0.1,
        Event::TurnComplete {
            usage: Usage::default(),
            status: TurnOutcomeStatus::Failed,
            error_source: None,
            error: Some("engine task panicked".to_string()),
            tool_catalog: None,
            turn_id: None,
            submission_id: None,
            compaction_id: None,
            base_url: None,
        },
    )];
    let summary = summarize(&timeline);

    assert!(summary.engine_errors.is_empty());
    assert_eq!(summary.terminal_status, Some(TurnOutcomeStatus::Failed));
    assert_eq!(
        summary.terminal_error.as_deref(),
        Some("engine task panicked")
    );
    assert!(validate_terminal_outcome(&summary, true).is_err());
    assert!(validate_terminal_outcome(&summary, false).is_ok());
}

#[test]
fn strict_mode_waits_for_turn_complete_after_error() {
    use deepseek_tui::models::Usage;

    let error = Event::error(ErrorEnvelope::classify(
        "temporary stream error".to_string(),
        true,
    ));
    let complete = Event::TurnComplete {
        usage: Usage::default(),
        status: TurnOutcomeStatus::Failed,
        error_source: None,
        error: Some("stream recovery failed".to_string()),
        tool_catalog: None,
        turn_id: None,
        submission_id: None,
        compaction_id: None,
        base_url: None,
    };

    // 生产契约（engine_support.rs 的 TurnCompletionTracker）：致命 Event::Error
    // 只是顾问性的——它不发布任何终态；权威终态只在 TurnComplete 到达时发布，
    // 且终态只发布一次。注意（round-7 审 T-9）：本用例的 TurnComplete 自带
    // error 字段，「缓存致命错误补齐缺失终态错误」那条腿并不在此执行——
    // 它由 engine.rs lifecycle_waits_for_authoritative_terminal_and_
    // deduplicates_it（on_terminal(Failed, None) → 补齐为 fatal）覆盖。
    // 变红条件：让 Error 事件直接收口、或让终态可重复发布——任一改动都会
    // 打破严格模式「必须等权威 TurnComplete」的前提。
    let mut tracker = TurnCompletionTracker::default();
    assert_eq!(
        tracker.on_started("turn-1".to_string()),
        EngineTurnSignal::Started {
            turn_id: "turn-1".to_string()
        }
    );

    assert!(
        matches!(&error, Event::Error { .. }),
        "the advisory event must be an engine Error, not a terminal"
    );
    if let Event::Error { envelope, .. } = &error {
        tracker.on_fatal_error(format!("{}: {}", envelope.code, envelope.message));
    }

    let (status, terminal_error) = match &complete {
        Event::TurnComplete { status, error, .. } => (*status, error.clone()),
        _ => panic!("the authoritative event must be a TurnComplete"),
    };
    assert_eq!(status, TurnOutcomeStatus::Failed);
    assert_eq!(
        tracker.on_terminal(status, terminal_error),
        Some(EngineTurnSignal::Terminal {
            turn_id: "turn-1".to_string(),
            status: TurnOutcomeStatus::Failed,
            error: Some("stream recovery failed".to_string()),
        }),
        "only the authoritative TurnComplete publishes the terminal signal"
    );
    assert_eq!(
        tracker.on_terminal(status, None),
        None,
        "a duplicate TurnComplete must not publish a second terminal"
    );
}
