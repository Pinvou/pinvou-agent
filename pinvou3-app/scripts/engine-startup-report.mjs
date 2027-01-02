#!/usr/bin/env node

import { open, readdir, stat } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { percentile } from '../src/features/browser/browser-performance.mjs';

const KINDS = ['cold', 'rebuilt', 'reused'];
const STAGES = [
  'runtime_lock_ms',
  'prepare_model_ms',
  'reclaim_ms',
  'finalize_bridge_ms',
  'tool_setup_ms',
  'materialize_skills_ms',
  'spawn_engine_ms',
  'load_session_ms',
  'sync_session_ms',
];

// `invertedCount` is the number of samples whose raw delta was negative and
// was therefore clamped to 0 by collectEngineStartupSamples. All interval
// timestamps come from chrono::Utc::now() inside the same OS process (host
// timing.rs:now_ms and CodeWhale TurnStarted.created_at), so an inverted pair
// is never cross-clock skew; it indicates an ordering/attribution anomaly
// (rarely, a same-process wall-clock step backward such as an NTP correction
// can also invert a pair). Carrying the count through every interval
// distribution keeps a clamped 0 from being indistinguishable from a genuine
// instant start.
function distribution(values, invertedCount = 0) {
  const finite = values.filter(Number.isFinite);
  return {
    count: finite.length,
    inverted_count: invertedCount,
    p50_ms: percentile(finite, 0.5),
    p95_ms: percentile(finite, 0.95),
    max_ms: finite.length ? finite.reduce((maximum, value) => Math.max(maximum, value), -Infinity) : null,
  };
}

function optionalNumber(value) {
  // Strict: the sidecar is app-written i64 epoch milliseconds and u64
  // durations, so anything that is not a finite, non-negative JSON number is
  // corrupt input, not a coerceable value. `Number(true)`/`Number([])` used
  // to fabricate 1/0 ms samples (probed), and a negative value from a
  // hand-edited sidecar biased the verdict toward "no issue" (probed round
  // 10) — corrupt values now degrade to a null pair, which surfaces as a
  // legacy row (`-`, smaller n) — the same fail-visible direction as the
  // clamps.
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

// Rust's timeline reader rejects a sidecar larger than 32 MiB outright with
// ErrorKind::InvalidData (timing.rs:1159-1163). This diagnostic report still
// wants to inspect an append-only sidecar that long-lived installs never
// rotate, but keeps only the newest turns for incident triage: it reads the
// last maxBytes bytes plus one lookahead byte before them and drops only the
// line cut by the window's first byte, so a partial first line (and any
// UTF-8 sequence split at the window's first byte) never reaches JSON.parse.
// When the lookahead byte is itself an LF the window starts exactly on a
// line boundary and every complete line inside it is kept. Files at or
// below maxBytes are read whole and byte-identically.
const SIDECAR_READ_CAP = 32 * 1024 * 1024;
const SIDECAR_READ_CONCURRENCY = 8;

async function readSidecar(file, maxBytes = SIDECAR_READ_CAP) {
  const info = await stat(file);
  const length = Math.min(info.size, maxBytes);
  const position = info.size - length;
  // One lookahead byte before the window tells a window that starts mid-line
  // (drop its partial first line through the first LF) apart from one that
  // starts exactly on a line boundary (nothing to drop: dropping through the
  // first LF there would also discard a complete record inside the window).
  const lookahead = position > 0 ? 1 : 0;
  const buffer = Buffer.alloc(length + lookahead);
  const firstPosition = position - lookahead;
  const handle = await open(file, 'r');
  try {
    let bytesRead = 0;
    while (bytesRead < buffer.length) {
      const { bytesRead: readNow } = await handle.read(buffer, bytesRead, buffer.length - bytesRead, firstPosition + bytesRead);
      if (readNow === 0) break;
      bytesRead += readNow;
    }
    const content = buffer.subarray(0, bytesRead);
    if (info.size <= maxBytes) return content.toString('utf8');
    // The decoded tail always begins immediately after an LF (or is empty),
    // so no split UTF-8 sequence reaches JSON.parse. In the capped branch the
    // lookahead is always 1 (position > 0), so content[0] is that peeked
    // byte, not window data.
    let tail;
    if (content[0] === 0x0a) {
      tail = content.subarray(1);
    } else {
      const firstNewline = content.indexOf(0x0a);
      tail = firstNewline === -1 ? Buffer.alloc(0) : content.subarray(firstNewline + 1);
    }
    console.error(
      `engine startup report: ${file} is ${info.size} bytes, over the`
        + ` ${maxBytes}-byte sidecar window; only the last ${maxBytes} bytes are read`
        + ' (complete lines only: the line cut by the window start, if any, is dropped'
        + ' through the first newline; Rust rejects files over 32 MiB)',
    );
    return tail.toString('utf8');
  } finally {
    await handle.close();
  }
}

async function timingFiles(input) {
  const info = await stat(input);
  if (info.isFile()) return [input];
  const entries = await readdir(input, { withFileTypes: true });
  const direct = entries.find(entry => entry.isFile() && entry.name === 'timing_events.jsonl');
  if (direct) return [path.join(input, direct.name)];
  for (const entry of entries) {
    // A symlinked session directory would be silently dropped by the
    // isDirectory() filter below (both isFile and isDirectory are false for
    // a symlink), skewing the very sample counts the report prints. Say so.
    if (entry.isSymbolicLink()) {
      console.error(`engine startup report: skipping symlinked session directory ${entry.name}`);
    }
  }
  return entries
    .filter(entry => entry.isDirectory())
    .map(entry => path.join(input, entry.name, 'timing_events.jsonl'));
}

async function existingTimingFiles(input) {
  const candidates = await timingFiles(input);
  const checks = await Promise.all(candidates.map(async file => {
    try {
      return (await stat(file)).isFile() ? file : null;
    } catch {
      return null;
    }
  }));
  return checks.filter(Boolean);
}

function ingestFile(text, source, turns) {
  for (const line of text.split(/\r?\n/u)) {
    if (!line.trim()) continue;
    let event;
    try {
      event = JSON.parse(line);
    } catch {
      continue;
    }
    if (!event?.turn_id || !event?.event) continue;
    const key = `${source}\0${event.turn_id}`;
    const turn = turns.get(key) || {};
    if (event.event === 'user_start') {
      // Strict like the three engine stamps: a corrupt sidecar value
      // (`true` used to fabricate a 1 ms sample through Number-coercion)
      // degrades the acquisition pairs to legacy rows instead.
      turn.userStart = optionalNumber(event.timestamp);
    }
    if (event.event === 'assistant_done' && event.engine_startup?.engine_acquire) {
      turn.engineReady = optionalNumber(event.engine_startup.engine_ready_timestamp);
      turn.engineTurnStarted = optionalNumber(event.engine_startup.engine_turn_started_timestamp);
      turn.firstOutput = optionalNumber(event.engine_startup.first_output_timestamp);
      turn.acquire = event.engine_startup.engine_acquire;
    }
    turns.set(key, turn);
  }
}

export async function collectEngineStartupSamples(input, {
  maxBytes = SIDECAR_READ_CAP,
  concurrency = SIDECAR_READ_CONCURRENCY,
  readSidecar: readSidecarImpl = readSidecar,
} = {}) {
  if (!Number.isInteger(maxBytes) || maxBytes <= 0) {
    throw new Error(`maxBytes must be a positive integer, got ${maxBytes}`);
  }
  if (!Number.isInteger(concurrency) || concurrency <= 0) {
    throw new Error(`concurrency must be a positive integer, got ${concurrency}`);
  }
  const files = await existingTimingFiles(input);
  // Bounded worker pool: at most `concurrency` sidecar buffers exist at once,
  // and each worker drops its text/buffer reference before reading the next
  // file. Per-file maps are merged in file order afterwards so sample order
  // is deterministic and identical to a sequential read of small files.
  const perFileTurns = new Array(files.length);
  let nextIndex = 0;
  const worker = async () => {
    while (nextIndex < files.length) {
      const index = nextIndex;
      nextIndex += 1;
      const localTurns = new Map();
      const text = await readSidecarImpl(files[index], maxBytes);
      ingestFile(text, index, localTurns);
      perFileTurns[index] = localTurns;
    }
  };
  const workerCount = Math.min(concurrency, files.length);
  await Promise.all(Array.from({ length: workerCount }, () => worker()));
  const samples = [];
  for (const fileTurns of perFileTurns) {
    for (const turn of fileTurns.values()) {
      const kind = turn.acquire?.kind;
      // Strict like the stamps: total_ms is app-written i64 milliseconds, and
      // `Number(true)` used to fabricate a 1 ms sample while a numeric string
      // was silently coerced. A non-finite-number total_ms degrades the whole
      // sample (skip), the same fail-visible direction as the corrupt stamps
      // degrading to legacy rows.
      const totalMs = optionalNumber(turn.acquire?.total_ms);
      if (!KINDS.includes(kind) || totalMs === null) continue;
      samples.push({
        kind,
        total_ms: totalMs,
        send_to_ready_ms: Number.isFinite(turn.userStart) && Number.isFinite(turn.engineReady)
          ? Math.max(0, turn.engineReady - turn.userStart)
          : null,
        send_to_ready_inverted: Number.isFinite(turn.userStart)
          && Number.isFinite(turn.engineReady)
          && turn.engineReady < turn.userStart,
        ready_to_first_output_ms: Number.isFinite(turn.engineReady) && Number.isFinite(turn.firstOutput)
          ? Math.max(0, turn.firstOutput - turn.engineReady)
          : null,
        ready_to_first_output_inverted: Number.isFinite(turn.engineReady)
          && Number.isFinite(turn.firstOutput)
          && turn.firstOutput < turn.engineReady,
        ready_to_turn_started_ms: Number.isFinite(turn.engineReady) && Number.isFinite(turn.engineTurnStarted)
          ? Math.max(0, turn.engineTurnStarted - turn.engineReady)
          : null,
        // Inverted stamps most likely indicate a wall-clock step backward
        // between samples: timing.rs binds both turn_started and first_output
        // by submission_id for submitted turns (only unbound None falls back
        // to back_mut()). For ready -> turn_started, record_engine_ready's
        // queue-tail binding can also pair a ready stamp with an earlier
        // turn_started. The clamp keeps the reported duration non-negative;
        // the flag keeps the anomaly visible.
        ready_to_turn_started_inverted: Number.isFinite(turn.engineReady)
          && Number.isFinite(turn.engineTurnStarted)
          && turn.engineTurnStarted < turn.engineReady,
        turn_started_to_first_output_ms: Number.isFinite(turn.engineTurnStarted) && Number.isFinite(turn.firstOutput)
          ? Math.max(0, turn.firstOutput - turn.engineTurnStarted)
          : null,
        turn_started_to_first_output_inverted: Number.isFinite(turn.engineTurnStarted)
          && Number.isFinite(turn.firstOutput)
          && turn.firstOutput < turn.engineTurnStarted,
        send_to_first_output_ms: Number.isFinite(turn.userStart) && Number.isFinite(turn.firstOutput)
          ? Math.max(0, turn.firstOutput - turn.userStart)
          : null,
        send_to_first_output_inverted: Number.isFinite(turn.userStart)
          && Number.isFinite(turn.firstOutput)
          && turn.firstOutput < turn.userStart,
        // Strict like the stamps: `Number(turn.acquire[stage]) || 0` used to
        // coerce a corrupt stage value (a boolean, say) into 0, merging it
        // with genuine instant-stage zeros. A non-finite-number stage instead
        // omits the key: summarizeEngineStartup aggregates each stage through
        // distribution(), which filters non-finite entries, so an omitted key
        // shrinks that stage's own sample count (fail-visible, like the legacy
        // pairs) while the row keeps one entry per known stage and the other
        // stages stay intact. Omitting is the least-invasive degrade here —
        // the stages object is only ever read per known stage name, never
        // iterated, so no consumer sees a changed row shape.
        stages: Object.fromEntries(STAGES
          .filter(stage => optionalNumber(turn.acquire[stage]) !== null)
          .map(stage => [stage, turn.acquire[stage]])),
      });
    }
  }
  return samples;
}

export function summarizeEngineStartup(samples, {
  minSamples = 30,
  coldP95ThresholdMs = 300,
  minPotentialImprovementPercent = 20,
} = {}) {
  const groups = {};
  for (const kind of KINDS) {
    const selected = samples.filter(sample => sample.kind === kind);
    groups[kind] = {
      acquisition: distribution(selected.map(sample => sample.total_ms)),
      send_to_ready: distribution(
        selected.map(sample => sample.send_to_ready_ms),
        selected.filter(sample => sample.send_to_ready_inverted === true).length,
      ),
      ready_to_first_output: distribution(
        selected.map(sample => sample.ready_to_first_output_ms),
        selected.filter(sample => sample.ready_to_first_output_inverted === true).length,
      ),
      ready_to_turn_started: distribution(
        selected.map(sample => sample.ready_to_turn_started_ms),
        selected.filter(sample => sample.ready_to_turn_started_inverted === true).length,
      ),
      turn_started_to_first_output: distribution(
        selected.map(sample => sample.turn_started_to_first_output_ms),
        selected.filter(sample => sample.turn_started_to_first_output_inverted === true).length,
      ),
      send_to_first_output: distribution(
        selected.map(sample => sample.send_to_first_output_ms),
        selected.filter(sample => sample.send_to_first_output_inverted === true).length,
      ),
      stages: Object.fromEntries(STAGES.map(stage => [stage, distribution(selected.map(sample => sample.stages[stage]))])),
    };
  }
  const enoughSamples = groups.cold.acquisition.count >= minSamples
    && groups.reused.acquisition.count >= minSamples;
  const coldP95 = groups.cold.acquisition.p95_ms;
  const reusedP95 = groups.reused.acquisition.p95_ms;
  const potentialImprovementPercent = enoughSamples && coldP95 > 0
    ? ((coldP95 - reusedP95) / coldP95) * 100
    : null;
  return {
    criteria: {
      min_samples_per_group: minSamples,
      cold_p95_threshold_ms: coldP95ThresholdMs,
      min_potential_improvement_percent: minPotentialImprovementPercent,
    },
    groups,
    potential_improvement_percent: potentialImprovementPercent,
    verdict: !enoughSamples
      ? 'insufficient_samples'
      : coldP95 <= coldP95ThresholdMs
        ? 'cold_start_within_threshold'
        : potentialImprovementPercent < minPotentialImprovementPercent
          ? 'prewarm_ceiling_below_target'
          : 'cold_start_issue_confirmed',
  };
}

function cell(value) {
  return value == null ? '-' : String(value);
}

// Every P95 column can be backed by a different sample count than the
// row-level `samples` cell (legacy rows lack engine_turn_started_timestamp,
// so the two new columns drop out), and a clamped sample is a zero that is
// not a real zero. Print both alongside each column so a reader can tell a
// 4-sample P95 of clamped zeros from a 40-sample P95.
function metricCell(metric) {
  if (metric.p95_ms == null) return '-';
  const inverted = metric.inverted_count > 0 ? `, inverted=${metric.inverted_count}` : '';
  return `${metric.p95_ms} (n=${metric.count}${inverted})`;
}

export function formatEngineStartupReport(report) {
  const lines = [
    'Engine startup observation (ms)',
    'kind\tsamples\tacquire P50\tacquire P95\tsend→ready P95\tready→turn_started P95\tturn_started→first output P95\tsend→first output P95',
  ];
  for (const kind of KINDS) {
    const group = report.groups[kind];
    lines.push([
      kind,
      group.acquisition.count,
      cell(group.acquisition.p50_ms),
      metricCell(group.acquisition),
      metricCell(group.send_to_ready),
      metricCell(group.ready_to_turn_started),
      metricCell(group.turn_started_to_first_output),
      metricCell(group.send_to_first_output),
    ].join('\t'));
  }
  const verdicts = {
    insufficient_samples: `Insufficient evidence: cold and reused each need at least ${report.criteria.min_samples_per_group} samples.`,
    cold_start_issue_confirmed: `Issue confirmed: cold acquire P95 exceeds ${report.criteria.cold_p95_threshold_ms} ms and the theoretical improvement relative to reused reaches ${report.criteria.min_potential_improvement_percent}%.`,
    cold_start_within_threshold: `No change needed: cold acquire P95 does not exceed ${report.criteria.cold_p95_threshold_ms} ms.`,
    prewarm_ceiling_below_target: `Prewarming not recommended: even reaching reused P95 would improve by less than ${report.criteria.min_potential_improvement_percent}%.`,
  };
  lines.push(verdicts[report.verdict]);
  return lines.join('\n');
}

function requiredNumber(argv, index, flag, { integer = false, minimum = 0, maximum = Infinity } = {}) {
  const raw = argv[index + 1];
  const value = Number(raw);
  if (raw == null || !Number.isFinite(value) || value < minimum || value > maximum
    || (integer && !Number.isInteger(value))) {
    const range = Number.isFinite(maximum)
      ? `in the range ${minimum} to ${maximum}`
      : `not less than ${minimum}`;
    throw new Error(`${flag} requires ${integer ? 'an integer' : 'a number'} ${range}`);
  }
  return value;
}

export function parseArgs(argv) {
  const options = {
    input: path.join(process.env.PINVOU3_HOME || path.join(os.homedir(), '.pinvou3'), 'sessions'),
    minSamples: 30,
    coldP95ThresholdMs: 300,
    minPotentialImprovementPercent: 20,
    json: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--input') {
      if (argv[index + 1] == null || argv[index + 1].startsWith('--')) {
        throw new Error('--input requires a path');
      }
      options.input = argv[++index];
    } else if (arg === '--min-samples') {
      options.minSamples = requiredNumber(argv, index, arg, { integer: true, minimum: 1 });
      index += 1;
    } else if (arg === '--cold-p95-ms') {
      options.coldP95ThresholdMs = requiredNumber(argv, index, arg);
      index += 1;
    } else if (arg === '--min-improvement-percent') {
      options.minPotentialImprovementPercent = requiredNumber(argv, index, arg, { maximum: 100 });
      index += 1;
    }
    else if (arg === '--json') options.json = true;
    else throw new Error(`Unknown argument: ${arg}`);
  }
  return options;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const samples = await collectEngineStartupSamples(options.input);
  const report = summarizeEngineStartup(samples, options);
  process.stdout.write(`${options.json ? JSON.stringify(report, null, 2) : formatEngineStartupReport(report)}\n`);
}

// Same guard as audit-compat.mjs: under `node -e`/the REPL argv[1] is
// undefined and pathToFileURL would throw a bare TypeError, breaking every
// import of this module — skip the CLI main block instead.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    await main();
  } catch (error) {
    process.stderr.write(`Failed to generate the Engine startup report: ${error.message}\n`);
    process.exitCode = 1;
  }
}
