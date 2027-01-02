# Engine cold-start observation

Before the first send, Pinvou prepares the runtime model, materializes Skills, creates the Engine, and loads and syncs the session. Do not add prewarming based on one perceived delay; first collect cold and warm samples from the local timing sidecar, then decide where the bottleneck is and what to optimize.

## Collecting samples

Observations are written automatically during normal conversations to `~/.pinvou3/sessions/<session-id>/timing_events.jsonl` and are never uploaded. Records contain only phase durations and a `cold`, `rebuilt` or `reused` kind; they contain no messages, models, paths, credentials or raw errors.

- `cold`: the session had no usable Engine and one had to be created from scratch.
- `rebuilt`: an existing Engine was rebuilt because the model or MCP configuration changed.
- `reused`: the existing Engine was reused.

New sessions, the first send after an app restart, and scheduled tasks naturally produce cold samples; consecutive sends in the same session produce reused samples. Idle Engines may be reclaimed after 30 minutes, so the next send also produces a cold sample. There is no need to restart the app repeatedly to gather samples.

Sidecars written by older versions have no `engine_startup` field, and the report ignores those records. After upgrading to a version that includes this observation, collect at least 30 cold and 30 reused samples:

```bash
cd pinvou3-app
npm run perf:engine-startup
```

Use `--input <sessions directory or a single timing_events.jsonl>` to analyze specific data and `--json` for machine-readable output. `--min-samples`, `--cold-p95-ms` and `--min-improvement-percent` adjust the experiment thresholds; invalid or missing numeric values fail immediately instead of producing a verdict.

The sidecar is append-only and never rotated, so a report reads each file only through its newest 32 MiB tail window and ingests the complete lines inside it: the line cut by the window's first byte, if any, is dropped through the first newline (Rust's own timeline reader rejects a sidecar over 32 MiB outright), and every over-cap file is announced on stderr. A very long-lived session can therefore show fewer samples than it has turns.

## Interpretation

By default, cold start is only confirmed as worth a prewarming experiment when all of the following hold:

1. cold and reused each have at least 30 samples;
2. cold Engine acquisition P95 exceeds 300 ms;
3. the gap between cold and reused P95 is at least 20% of cold P95.

300 ms is the Engine-ready decision budget chosen for this experiment, not a historical baseline or a statement about user-perceived latency. The third criterion uses reused as an approximation of the theoretical ceiling prewarming could reach: if reused is equally slow, prewarming cannot fix the main bottleneck, and the model preparation, Skills materialization, Engine creation or history sync phase with the largest share in the report should be addressed first.

The table also reports two cross-metric decompositions of `ready_to_first_output`: `ready→turn_started P95` (from `engine_startup.engine_turn_started_timestamp` minus `engine_ready_timestamp`) and `turn_started→first output P95` (from `first_output_timestamp` minus `engine_turn_started_timestamp`). Per sample both are `null` for legacy rows that do not carry `engine_turn_started_timestamp`, and the second metric is additionally `null` for rows whose turn never produced a first output; the cell prints `-` when no row in the group carries the stamps it needs, and otherwise prints the P95 of the rows that do, so each column prints its own sample count as `P95 (n=<count>)` and an `n` smaller than the group's row count is itself a signal. They do not necessarily sum to `ready→first output` because each is clamped at 0 independently. Across all five timestamp-interval metrics (`send→ready`, `ready→first output`, `ready→turn_started`, `turn_started→first output`, and `send→first output`), a negative raw delta is clamped to 0 and counted while an equal-timestamp genuine zero stays uncounted: the cell then reads `P95 (n=<count>, inverted=<count>)` (including in both send columns). Both stamps come from `chrono::Utc::now()` in the same process, so `inverted > 0` most likely reflects a same-process wall-clock step backward (for example an NTP correction) between the two readings. For `ready→turn_started`, `record_engine_ready` also binds its stamp to the queue tail (`back_mut()`) rather than by `submission_id`, so readiness recorded after a newer turn has already queued can invert `ready→turn_started` even when `turn_started` binds to the right entry. Submitted turns bind `turn_started` by `submission_id` (`record_engine_turn_started_at` in `timing.rs` and its caller in `forwarder.rs`); only an unbound `None` submission id falls back to an unbound queue tail (`back_mut()`). Wrong-turn attribution is a secondary hypothesis to check against the raw sidecar, after ruling out wall-clock steps and queue-tail timing. Only the clamped value and the inverted flag are reported; the depth of an inversion is not retained on any output surface, so distinguishing an attribution anomaly from a large wall-clock step backward needs the raw timing sidecar. The `--json` payload carries the same `count` / `inverted_count` per distribution.

Independently of any clamping, percentiles do not add: every P50/P95 in the report is computed over its own metric's sample set, and order statistics do not combine. Even when every sample is complete, the sum of the phase percentiles (for example `send→ready` plus `ready→turn_started` plus `turn_started→first output`) can differ from the percentile of the overall duration they decompose (`send→first output`, and likewise `acquire` relative to the stage distributions in the `--json` payload), because the sample that ranks at a given percentile in one column is not the sample that ranks there in another. Use the phase cells to compare phases with one another, and read an overall-duration percentile as a measurement of that duration, not as the sum of the phase cells.

"Send to first output" in the report only counts the first non-empty `MessageDelta`; `ThinkingDelta` is not counted as visible text. Failed Engine acquisitions have no complete phase data and are excluded from the cold/warm distributions; the failure itself is still recorded by the existing turn terminal.

After collecting real-world data, keep a pre-optimization report for the same device and app version. Once an optimization is complete, resample with the same platform, sample size and command, and compare cold/reused P50 and P95, send-to-Engine-ready and send-to-first-output. Do not draw conclusions from a single best run.
