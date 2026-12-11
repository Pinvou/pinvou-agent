import assert from 'node:assert/strict';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import {
  collectEngineStartupSamples,
  formatEngineStartupReport,
  parseArgs,
  summarizeEngineStartup,
} from '../scripts/engine-startup-report.mjs';

function turnEvents(turn, kind, total, start = 1_000, { includeTurnStarted = true } = {}) {
  return [
    { event: 'user_start', turn_id: turn, timestamp: start },
    {
      event: 'assistant_done',
      turn_id: turn,
      timestamp: start + total + 100,
      engine_startup: {
        engine_ready_timestamp: start + total + 5,
        ...(includeTurnStarted ? { engine_turn_started_timestamp: start + total + 15 } : {}),
        first_output_timestamp: start + total + 45,
        engine_acquire: {
          kind,
          total_ms: total,
          runtime_lock_ms: 1,
          prepare_model_ms: 2,
          spawn_engine_ms: kind === 'reused' ? 0 : total - 3,
        },
      },
    },
  ].map(event => JSON.stringify(event)).join('\n');
}

test('collects fixed startup phases without exposing turn identifiers', async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-report-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), [
      turnEvents('secret-turn', 'cold', 420),
      '{broken json',
      turnEvents('warm-turn', 'reused', 20, 2_000),
      turnEvents('legacy-turn', 'reused', 30, 3_000, { includeTurnStarted: false }),
    ].join('\n'));

    const samples = await collectEngineStartupSamples(root);
    assert.deepEqual(samples.map(sample => sample.kind), ['cold', 'reused', 'reused']);
    assert.equal(samples[0].send_to_ready_ms, 425);
    assert.equal(samples[0].ready_to_first_output_ms, 40);
    assert.equal(samples[0].ready_to_turn_started_ms, 10);
    assert.equal(samples[0].turn_started_to_first_output_ms, 30);
    assert.equal(samples[2].ready_to_turn_started_ms, null);
    assert.equal(samples[2].turn_started_to_first_output_ms, null);
    assert.equal(JSON.stringify(samples).includes('secret-turn'), false);
    assert.equal(JSON.stringify(samples).includes('private-session-id'), false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

function startupTurn(turn, kind, total, { ready, turnStarted, firstOutput, start = 1_000 }) {
  return [
    JSON.stringify({ event: 'user_start', turn_id: turn, timestamp: start }),
    JSON.stringify({
      event: 'assistant_done',
      turn_id: turn,
      timestamp: firstOutput,
      engine_startup: {
        engine_ready_timestamp: ready,
        engine_turn_started_timestamp: turnStarted,
        first_output_timestamp: firstOutput,
        engine_acquire: { kind, total_ms: total, runtime_lock_ms: 1, prepare_model_ms: 2, spawn_engine_ms: total - 3 },
      },
    }),
  ].join('\n');
}

test('an inverted ready/turn_started pair clamps to zero and stays visible', async () => {
  // Both stamps come from chrono::Utc::now() inside the same OS process: the
  // host side is timing.rs:now_ms (engine_ready_timestamp /
  // first_output_timestamp) and the engine side is CodeWhale's
  // TurnStarted.created_at. There is no second clock, so an inverted pair is
  // NOT cross-clock skew — it indicates that engine_turn_started_timestamp
  // does not belong to this turn's post-ready window (the producer attributes
  // it to the last-registered turn; a same-process wall-clock step backward
  // is the rarer alternative). The clamp keeps reported durations
  // non-negative; the inverted flag keeps the anomaly from being hidden as a
  // plausible 0.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-turn-order-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), [
      JSON.stringify({ event: 'user_start', turn_id: 'oo-turn', timestamp: 1_000 }),
      JSON.stringify({
        event: 'assistant_done',
        turn_id: 'oo-turn',
        timestamp: 1_520,
        engine_startup: {
          engine_ready_timestamp: 1_505,
          engine_turn_started_timestamp: 1_495,
          first_output_timestamp: 1_545,
          engine_acquire: {
            kind: 'cold',
            total_ms: 420,
            runtime_lock_ms: 1,
            prepare_model_ms: 2,
            spawn_engine_ms: 417,
          },
        },
      }),
    ].join('\n'));
    const samples = await collectEngineStartupSamples(root);
    assert.equal(samples.length, 1);
    assert.equal(samples[0].ready_to_turn_started_ms, 0,
      'an inverted ready/turn_started pair must clamp, not go negative');
    assert.equal(samples[0].turn_started_to_first_output_ms, 50);
    assert.equal(samples[0].ready_to_turn_started_inverted, true,
      'the clamped sample must be flagged as inverted, not merged with a real 0');
    assert.equal(samples[0].turn_started_to_first_output_inverted, false);
    assert.equal(JSON.stringify(samples).includes('private-session-id'), false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('an inverted turn_started/first_output pair clamps to zero and stays visible', async () => {
  // The second new metric has its own clamp; removing it must turn this red.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-output-order-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), startupTurn('oo-output', 'cold', 420, {
      start: 1_000,
      ready: 1_505,
      turnStarted: 1_515,
      firstOutput: 1_500,
    }));
    const samples = await collectEngineStartupSamples(root);
    assert.equal(samples.length, 1);
    assert.equal(samples[0].ready_to_turn_started_ms, 10);
    assert.equal(samples[0].turn_started_to_first_output_ms, 0,
      'an inverted turn_started/first_output pair must clamp, not go negative');
    assert.equal(samples[0].turn_started_to_first_output_inverted, true);
    assert.equal(samples[0].ready_to_turn_started_inverted, false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('equal timestamps are a genuine zero, not an inversion', async () => {
  // The flags compare with strict `<`: a real `turn_started == ready` sample
  // (sub-ms truncation of the engine's nanosecond stamp can floor two events
  // onto the same millisecond) must report duration 0 with the inverted flag
  // FALSE — a `<=` mutation would mislabel it as an anomaly.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-turn-equal-'));
  try {
    const dir = path.join(root, 'private-session-id');
    await mkdir(dir);
    await writeFile(path.join(dir, 'timing_events.jsonl'), startupTurn('eq-turn', 'cold', 420, {
      start: 1_000,
      ready: 1_505,
      turnStarted: 1_505,
      firstOutput: 1_545,
    }));
    const samples = await collectEngineStartupSamples(root);
    assert.equal(samples.length, 1);
    assert.equal(samples[0].ready_to_turn_started_ms, 0);
    assert.equal(samples[0].ready_to_turn_started_inverted, false,
      'equal stamps are a genuine zero and must not be flagged inverted');
    assert.equal(samples[0].turn_started_to_first_output_ms, 40);
    assert.equal(samples[0].turn_started_to_first_output_inverted, false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('corrupt timestamp values degrade to legacy rows instead of fabricating samples', async () => {
  // The sidecar is app-written i64 epoch milliseconds; the strict reader
  // must treat anything that is not a finite JSON number as corrupt.
  // `Number(true)`/`Number([])` used to fabricate 1/0 ms samples (probed
  // round-5); a numeric string was silently accepted. All of them now
  // produce a null pair, which surfaces as a legacy row (smaller n) — the
  // same fail-visible direction as the clamps. A revert to bare Number()
  // turns this red: `true` would produce ready_to_turn_started_ms = 1.
  const corrupt = [
    ['boolean-true', true],
    ['empty-array', []],
    ['numeric-string', '1490'],
  ];
  for (const [label, value] of corrupt) {
    const root = await mkdtemp(path.join(os.tmpdir(), `pinvou-engine-corrupt-${label}-`));
    try {
      const session = path.join(root, 'private-session-id');
      await mkdir(session);
      const events = turnEvents(`corrupt-${label}`, 'cold', 420, 1_000).split('\n')
        .map((line) => {
          const event = JSON.parse(line);
          if (event.engine_startup) {
            event.engine_startup.engine_turn_started_timestamp = value;
          }
          return JSON.stringify(event);
        })
        .join('\n');
      await writeFile(path.join(session, 'timing_events.jsonl'), events);
      const samples = await collectEngineStartupSamples(root);
      assert.equal(samples.length, 1, `${label}: the turn must still collect`);
      assert.equal(samples[0].ready_to_turn_started_ms ?? null, null,
        `${label}: a corrupt stamp must yield a legacy pair, not a fabricated duration`);
      assert.equal(samples[0].ready_to_turn_started_inverted, false,
        `${label}: a legacy pair must not be flagged inverted`);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});

test('requires enough cold and reused samples before confirming an issue', () => {
  const sample = (kind, total_ms) => ({
    kind,
    total_ms,
    send_to_ready_ms: total_ms,
    ready_to_first_output_ms: 50,
    ready_to_turn_started_ms: 10,
    turn_started_to_first_output_ms: 40,
    send_to_first_output_ms: total_ms + 50,
    stages: {},
  });
  const insufficient = summarizeEngineStartup([
    sample('cold', 500),
    sample('reused', 20),
  ], { minSamples: 2 });
  assert.equal(insufficient.verdict, 'insufficient_samples');

  const confirmed = summarizeEngineStartup([
    sample('cold', 350),
    sample('cold', 500),
    sample('reused', 10),
    sample('reused', 20),
  ], { minSamples: 2, coldP95ThresholdMs: 300 });
  assert.equal(confirmed.verdict, 'cold_start_issue_confirmed');
  assert.equal(confirmed.groups.cold.acquisition.p50_ms, 350);
  assert.equal(confirmed.groups.cold.acquisition.p95_ms, 500);
  // The two new distributions must be aggregated, not just collected: deleting
  // either summarizeEngineStartup line must turn this red.
  assert.equal(confirmed.groups.cold.ready_to_turn_started.count, 2);
  assert.equal(confirmed.groups.cold.ready_to_turn_started.p95_ms, 10);
  assert.equal(confirmed.groups.cold.turn_started_to_first_output.count, 2);
  assert.equal(confirmed.groups.cold.turn_started_to_first_output.p95_ms, 40);
  assert.match(formatEngineStartupReport(confirmed), /Issue confirmed/u);

  const weakCeiling = summarizeEngineStartup([
    sample('cold', 400),
    sample('cold', 500),
    sample('reused', 390),
    sample('reused', 410),
  ], { minSamples: 2, coldP95ThresholdMs: 300, minPotentialImprovementPercent: 20 });
  assert.equal(weakCeiling.verdict, 'prewarm_ceiling_below_target');
  assert.match(formatEngineStartupReport(weakCeiling), /Prewarming not recommended/u);
});

test('the report prints both new columns with their own sample and inverted counts', () => {
  const sample = (kind, total_ms, overrides = {}) => ({
    kind,
    total_ms,
    send_to_ready_ms: total_ms,
    ready_to_first_output_ms: 50,
    ready_to_turn_started_ms: 10,
    turn_started_to_first_output_ms: 40,
    send_to_first_output_ms: total_ms + 50,
    stages: {},
    ...overrides,
  });
  // One legacy row (no engine_turn_started_timestamp -> both new metrics null)
  // and one clamped row, so the new columns are backed by fewer samples than
  // the row-level `samples` cell and carry a non-zero inverted count.
  const report = summarizeEngineStartup([
    sample('cold', 500, { ready_to_turn_started_ms: 0, ready_to_turn_started_inverted: true }),
    sample('cold', 400, { ready_to_turn_started_ms: null, turn_started_to_first_output_ms: null }),
    sample('reused', 10),
    sample('reused', 20),
  ], { minSamples: 2, coldP95ThresholdMs: 300 });

  assert.equal(report.groups.cold.acquisition.count, 2);
  assert.equal(report.groups.cold.ready_to_turn_started.count, 1);
  assert.equal(report.groups.cold.ready_to_turn_started.inverted_count, 1);
  assert.equal(report.groups.cold.turn_started_to_first_output.count, 1);
  assert.equal(report.groups.cold.turn_started_to_first_output.inverted_count, 0);

  const lines = formatEngineStartupReport(report).split('\n');
  const header = lines[1].split('\t');
  assert.equal(header.length, 8, 'the header must define every printed column');
  assert.ok(header.includes('ready→turn_started P95'), 'the ready→turn_started column must be printed');
  assert.ok(header.includes('turn_started→first output P95'), 'the turn_started→first output column must be printed');
  const cold = lines.find((line) => line.startsWith('cold\t')).split('\t');
  assert.equal(cold.length, header.length, 'every row must have one field per header column');
  const readyToTurnStarted = cold[header.indexOf('ready→turn_started P95')];
  assert.equal(readyToTurnStarted, '0 (n=1, inverted=1)',
    'a clamped P95 must print its own sample count and inverted count');
  const turnStartedToOutput = cold[header.indexOf('turn_started→first output P95')];
  assert.equal(turnStartedToOutput, '40 (n=1)',
    'a low-sample P95 must print its own sample count');
  const reused = lines.find((line) => line.startsWith('reused\t')).split('\t');
  assert.equal(reused[header.indexOf('ready→turn_started P95')], '10 (n=2)',
    'an unclamped column must still print its sample count');
  // Every P95 column goes through metricCell, not just the two new ones: a
  // pre-existing column reverting to a bare P95 used to keep the row-length
  // assertion green while dropping its sample count.
  const metricColumns = header.filter((label) => label.endsWith('P95'));
  assert.equal(metricColumns.length, 5, 'the report must print exactly five P95 columns');
  for (const label of metricColumns) {
    assert.match(
      cold[header.indexOf(label)],
      /\(n=\d+/u,
      `the ${label} column must print its sample count like the new columns`,
    );
  }
});

test('rejects missing and non-finite numeric CLI arguments', () => {
  // Round-8: the anchors pin the FULL message tails. The old substring
  // anchors (`/requires a number/`) admitted a mutant that added a
  // `maximum` to an unbounded flag — the tail changes from
  // "not less than 0" to "in the range 0 to <max>" and the anchor must go
  // red on that so a range addition is a conscious test change.
  assert.throws(
    () => parseArgs(['--cold-p95-ms', 'NaN']),
    /--cold-p95-ms requires a number not less than 0$/u,
  );
  assert.throws(() => parseArgs(['--cold-p95-ms']), /--cold-p95-ms requires a number not less than 0$/u);
  assert.throws(() => parseArgs(['--min-samples', '1.5']), /--min-samples requires an integer not less than 1$/u);
  assert.throws(() => parseArgs(['--min-samples', '0']), /--min-samples requires an integer not less than 1$/u);
  assert.throws(
    () => parseArgs(['--min-improvement-percent', '101']),
    /--min-improvement-percent requires a number in the range 0 to 100$/u,
  );
  assert.throws(() => parseArgs(['--input', '--json']), /--input requires a path/u);
  assert.equal(parseArgs(['--min-samples', '42']).minSamples, 42);
  // --cold-p95-ms has no upper bound today (any finite ms threshold is
  // accepted); pin that so adding one changes this row loudly.
  assert.equal(parseArgs(['--cold-p95-ms', String(Number.MAX_SAFE_INTEGER)]).coldP95ThresholdMs,
    Number.MAX_SAFE_INTEGER);
});

test('a corrupt user_start timestamp degrades to legacy rows (round-8)', async () => {
  // user_start is strict-parsed like the three engine stamps now: a
  // corrupt sidecar value used to fabricate a plausible sample through
  // Number-coercion (`true` became 1 ms). The acquisition pairs that read
  // user_start drop out (legacy `-` cells) while the engine-internal pairs
  // are unaffected, and the row itself still counts.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-user-start-corrupt-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), [
      JSON.stringify({ event: 'user_start', turn_id: 'c-turn', timestamp: true }),
      JSON.stringify({
        event: 'assistant_done',
        turn_id: 'c-turn',
        timestamp: 1_520,
        engine_startup: {
          engine_ready_timestamp: 1_505,
          engine_turn_started_timestamp: 1_510,
          first_output_timestamp: 1_545,
          engine_acquire: {
            kind: 'cold',
            total_ms: 420,
            runtime_lock_ms: 1,
            prepare_model_ms: 2,
            reclaim_ms: 3,
            finalize_bridge_ms: 4,
            tool_setup_ms: 5,
            materialize_skills_ms: 6,
            spawn_engine_ms: 7,
            load_session_ms: 8,
            sync_session_ms: 9,
          },
        },
      }),
    ].join('\n'));
    const samples = await collectEngineStartupSamples(root);
    assert.equal(samples.length, 1);
    assert.equal(samples[0].send_to_ready_ms, null,
      'a corrupt user_start must drop the send→ready pair, not fabricate a sample');
    assert.equal(samples[0].send_to_first_output_ms, null,
      'a corrupt user_start must drop the send→first-output pair too');
    assert.equal(samples[0].ready_to_turn_started_ms, 5,
      'engine-internal pairs are unaffected by the corrupt user_start');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('computes max without spreading an unbounded sample array', () => {
  const samples = Array.from({ length: 150_000 }, (_, index) => ({
    kind: 'cold',
    total_ms: index,
    send_to_ready_ms: index,
    ready_to_first_output_ms: 1,
    ready_to_turn_started_ms: 0,
    turn_started_to_first_output_ms: 1,
    send_to_first_output_ms: index + 1,
    stages: {},
  }));
  const report = summarizeEngineStartup(samples);
  assert.equal(report.groups.cold.acquisition.max_ms, 149_999);
});
