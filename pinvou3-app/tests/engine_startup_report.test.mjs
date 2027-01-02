import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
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
    // ready = 1505 and firstOutput = 1500 -> raw delta is -5 ms.
    assert.equal(samples[0].ready_to_first_output_ms, 0);
    assert.equal(samples[0].ready_to_first_output_inverted, true);
    const report = summarizeEngineStartup(samples, { minSamples: 1 });
    assert.equal(report.groups.cold.ready_to_first_output.p95_ms, 0);
    assert.equal(report.groups.cold.ready_to_first_output.inverted_count, 1);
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

test('genuine zero and negative deltas are distinguished across all five interval distributions and table send columns', async () => {
  const writeSession = async (root, name, lines) => {
    const session = path.join(root, name);
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), lines.join('\n'));
  };
  const coldRecord = (turn, total, stamps) => startupTurn(turn, 'cold', total, stamps);
  const reusedRecord = (turn, total, stamps) => startupTurn(turn, 'reused', total, stamps);
  const intervalNames = [
    'send_to_ready',
    'ready_to_first_output',
    'ready_to_turn_started',
    'turn_started_to_first_output',
    'send_to_first_output',
  ];
  const intervalFlags = [
    'send_to_ready_inverted',
    'ready_to_first_output_inverted',
    'ready_to_turn_started_inverted',
    'turn_started_to_first_output_inverted',
    'send_to_first_output_inverted',
  ];

  // 1. Genuine zeros: equal timestamps across every pair must report duration 0
  // with inverted_count = 0 in JSON and no `inverted=` suffix in formatted cells.
  const zeroRoot = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-all-zero-'));
  try {
    await writeSession(zeroRoot, 'session-zero', [
      coldRecord('zero-cold', 420, { start: 1_000, ready: 1_000, turnStarted: 1_000, firstOutput: 1_000 }),
      reusedRecord('zero-reused', 10, { start: 2_000, ready: 2_000, turnStarted: 2_000, firstOutput: 2_000 }),
    ]);
    const samples = await collectEngineStartupSamples(zeroRoot);
    assert.equal(samples.length, 2);
    for (const sample of samples) {
      for (const name of intervalNames) assert.equal(sample[`${name}_ms`], 0);
      for (const flag of intervalFlags) assert.equal(sample[flag], false);
    }
    const report = JSON.parse(JSON.stringify(summarizeEngineStartup(samples, { minSamples: 1 })));
    for (const name of intervalNames) {
      assert.equal(report.groups.cold[name].count, 1, `zero cold ${name} count`);
      assert.equal(report.groups.cold[name].p95_ms, 0, `zero cold ${name} p95`);
      assert.equal(report.groups.cold[name].inverted_count, 0, `zero cold ${name} inverted_count`);
      assert.equal(report.groups.reused[name].inverted_count, 0, `zero reused ${name} inverted_count`);
    }
    const zeroLines = formatEngineStartupReport(report).split('\n');
    const header = zeroLines[1].split('\t');
    const coldRow = zeroLines.find(line => line.startsWith('cold\t')).split('\t');
    const reusedRow = zeroLines.find(line => line.startsWith('reused\t')).split('\t');
    assert.equal(coldRow[header.indexOf('send→ready P95')], '0 (n=1)');
    assert.equal(coldRow[header.indexOf('ready→turn_started P95')], '0 (n=1)');
    assert.equal(coldRow[header.indexOf('turn_started→first output P95')], '0 (n=1)');
    assert.equal(coldRow[header.indexOf('send→first output P95')], '0 (n=1)');
    assert.equal(reusedRow[header.indexOf('send→ready P95')], '0 (n=1)');
    assert.equal(reusedRow[header.indexOf('send→first output P95')], '0 (n=1)');
  } finally {
    await rm(zeroRoot, { recursive: true, force: true });
  }

  // 2. Negative deltas across all five intervals (strictly decreasing stamps)
  // plus a genuine zero sample in the same group: every clamped negative sample
  // must increment inverted_count in JSON and print `, inverted=1` in both send
  // columns of the formatted table without changing the acquisition verdict.
  const negRoot = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-all-neg-'));
  try {
    await writeSession(negRoot, 'session-neg', [
      coldRecord('neg-cold', 420, { start: 2_000, ready: 1_990, turnStarted: 1_980, firstOutput: 1_970 }),
      coldRecord('zero-cold', 450, { start: 3_000, ready: 3_000, turnStarted: 3_000, firstOutput: 3_000 }),
      reusedRecord('reused-1', 10, { start: 4_000, ready: 4_010, turnStarted: 4_015, firstOutput: 4_030 }),
      reusedRecord('reused-2', 15, { start: 5_000, ready: 5_015, turnStarted: 5_020, firstOutput: 5_040 }),
    ]);
    const samples = await collectEngineStartupSamples(negRoot);
    assert.equal(samples.length, 4);
    for (const name of intervalNames) assert.equal(samples[0][`${name}_ms`], 0);
    for (const flag of intervalFlags) assert.equal(samples[0][flag], true);
    for (const name of intervalNames) assert.equal(samples[1][`${name}_ms`], 0);
    for (const flag of intervalFlags) assert.equal(samples[1][flag], false);

    const report = JSON.parse(JSON.stringify(summarizeEngineStartup(samples, {
      minSamples: 2,
      coldP95ThresholdMs: 300,
      minPotentialImprovementPercent: 20,
    })));
    assert.equal(report.verdict, 'cold_start_issue_confirmed',
      'interval inversion diagnostics must not affect the acquisition-based prewarm verdict');
    for (const name of intervalNames) {
      assert.equal(report.groups.cold[name].count, 2, `mixed cold ${name} count`);
      assert.equal(report.groups.cold[name].p50_ms, 0, `mixed cold ${name} p50`);
      assert.equal(report.groups.cold[name].p95_ms, 0, `mixed cold ${name} p95`);
      assert.equal(report.groups.cold[name].max_ms, 0, `mixed cold ${name} max`);
      assert.equal(report.groups.cold[name].inverted_count, 1, `mixed cold ${name} inverted_count`);
      assert.equal(report.groups.reused[name].inverted_count, 0, `reused ${name} inverted_count`);
    }

    const negLines = formatEngineStartupReport(report).split('\n');
    const header = negLines[1].split('\t');
    const coldRow = negLines.find(line => line.startsWith('cold\t')).split('\t');
    const reusedRow = negLines.find(line => line.startsWith('reused\t')).split('\t');
    assert.equal(coldRow[header.indexOf('send→ready P95')], '0 (n=2, inverted=1)');
    assert.equal(coldRow[header.indexOf('ready→turn_started P95')], '0 (n=2, inverted=1)');
    assert.equal(coldRow[header.indexOf('turn_started→first output P95')], '0 (n=2, inverted=1)');
    assert.equal(coldRow[header.indexOf('send→first output P95')], '0 (n=2, inverted=1)');
    assert.equal(reusedRow[header.indexOf('send→ready P95')], '15 (n=2)');
    assert.equal(reusedRow[header.indexOf('send→first output P95')], '40 (n=2)');
  } finally {
    await rm(negRoot, { recursive: true, force: true });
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

test('negative sidecar values are corrupt and must not become samples', async () => {
  // Round 10: the strict reader accepted any finite number, so a negative
  // `total_ms` or stamp from a hand-edited sidecar entered the
  // distributions and biased the verdict toward "no issue" (probed: a
  // negative cold P95 satisfies the threshold). The producer writes u64
  // durations and positive epoch millis, so negativity is corruption, and
  // the strict policy rejects it like the non-finite shapes: a negative
  // total_ms skips the sample, a negative stamp degrades its pair to a
  // legacy row, a negative stage omits its key.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-negative-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    const events = [
      turnEvents('neg-total', 'cold', -2, 1_000),
      turnEvents('neg-stage', 'cold', 420, 1_000),
    ].join('\n').split('\n').map((line) => {
      const event = JSON.parse(line);
      if (event.event === 'assistant_done' && event.engine_startup.engine_acquire.total_ms === 420) {
        event.engine_startup.engine_acquire.runtime_lock_ms = -7;
      }
      return JSON.stringify(event);
    }).join('\n');
    await writeFile(path.join(session, 'timing_events.jsonl'), events);
    const samples = await collectEngineStartupSamples(root);
    assert.deepEqual(samples.map(sample => sample.kind), ['cold'],
      'a negative total_ms must skip the sample, not fabricate a -2 ms acquisition');
    assert.equal(samples[0].stages.runtime_lock_ms, undefined,
      'a negative stage must omit its key, not fabricate a -7 ms sample');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a rebuilt acquisition collects like cold and reused', async () => {
  // Round 10: the rebuilt kind is producer-emitted (engine_pool.rs) and
  // every column applies to it, but no fixture reached it — a regression in
  // the rebuilt path itself would have stayed invisible. It shares the
  // cold/reused ingestion and aggregation code, so a representative row is
  // the net.
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-rebuilt-'));
  try {
    const session = path.join(root, 'private-session-id');
    await mkdir(session);
    await writeFile(path.join(session, 'timing_events.jsonl'), [
      turnEvents('rebuilt-turn', 'rebuilt', 500, 1_000),
      turnEvents('cold-turn', 'cold', 420),
    ].join('\n'));
    const samples = await collectEngineStartupSamples(root);
    assert.deepEqual(samples.map(sample => sample.kind), ['rebuilt', 'cold']);
    assert.equal(samples[0].total_ms, 500);
    assert.equal(samples[0].ready_to_turn_started_ms, 10);
    const report = summarizeEngineStartup(samples, { minSamples: 2 });
    assert.equal(report.groups.rebuilt.acquisition.count, 1,
      'the rebuilt group must collect like cold/reused, not fall out of the report');
  } finally {
    await rm(root, { recursive: true, force: true });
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
    assert.equal(samples[0].send_to_ready_inverted, false,
      'a corrupt user_start must not flag send→ready as inverted');
    assert.equal(samples[0].send_to_first_output_ms, null,
      'a corrupt user_start must drop the send→first-output pair too');
    assert.equal(samples[0].send_to_first_output_inverted, false,
      'a corrupt user_start must not flag send→first-output as inverted');
    assert.equal(samples[0].ready_to_turn_started_ms, 5,
      'engine-internal pairs are unaffected by the corrupt user_start');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a corrupt acquire total_ms must not produce a sample (round-9)', async () => {
  // total_ms is strict-parsed like the stamps: `Number(true)` used to
  // fabricate a plausible 1 ms sample and a numeric string was silently
  // coerced. A non-finite-number total_ms now degrades the WHOLE sample
  // (skip) — the same fail-visible direction as the corrupt stamps
  // degrading to legacy rows. Reverting to bare Number() turns this red:
  // `true` would produce a 1 ms cold sample.
  const corrupt = [
    ['boolean-true', true],
    ['numeric-string', '12000'],
  ];
  for (const [label, value] of corrupt) {
    const root = await mkdtemp(path.join(os.tmpdir(), `pinvou-total-corrupt-${label}-`));
    try {
      const session = path.join(root, 'private-session-id');
      await mkdir(session);
      const events = turnEvents(`corrupt-total-${label}`, 'cold', 420, 1_000).split('\n')
        .map((line) => {
          const event = JSON.parse(line);
          if (event.engine_startup) {
            event.engine_startup.engine_acquire.total_ms = value;
          }
          return JSON.stringify(event);
        })
        .join('\n');
      await writeFile(path.join(session, 'timing_events.jsonl'), events);
      const samples = await collectEngineStartupSamples(root);
      assert.equal(samples.length, 0,
        `${label}: a corrupt total_ms must skip the sample, not fabricate one`);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});

test('a corrupt stage value must omit the stage key instead of merging as a 0 ms bucket (round-9)', async () => {
  // `Number(turn.acquire[stage]) || 0` used to coerce a corrupt stage value
  // (a boolean became 1, an empty array became 0) into a bucket
  // indistinguishable from a genuine instant stage. A non-finite-number
  // stage now omits the key: summarizeEngineStartup aggregates each stage
  // through distribution(), which filters non-finite entries, so the
  // omitted stage shrinks its own sample count while the row keeps one
  // entry per known stage and a genuine zero control still counts. Dropping
  // the strict filter turns this red (the corrupt stage re-merges as a 0/1).
  const corrupt = [
    ['boolean-true', true],
    ['numeric-string', '7'],
  ];
  for (const [label, value] of corrupt) {
    const root = await mkdtemp(path.join(os.tmpdir(), `pinvou-stage-corrupt-${label}-`));
    try {
      const session = path.join(root, 'private-session-id');
      await mkdir(session);
      await writeFile(path.join(session, 'timing_events.jsonl'), [
        JSON.stringify({ event: 'user_start', turn_id: 'stage-turn', timestamp: 1_000 }),
        JSON.stringify({
          event: 'assistant_done',
          turn_id: 'stage-turn',
          timestamp: 1_520,
          engine_startup: {
            engine_ready_timestamp: 1_505,
            engine_turn_started_timestamp: 1_510,
            first_output_timestamp: 1_545,
            engine_acquire: {
              kind: 'cold',
              total_ms: 420,
              runtime_lock_ms: 0,
              prepare_model_ms: 2,
              spawn_engine_ms: value,
            },
          },
        }),
      ].join('\n'));
      const samples = await collectEngineStartupSamples(root);
      assert.equal(samples.length, 1, `${label}: the row itself must still collect`);
      assert.equal('spawn_engine_ms' in samples[0].stages, false,
        `${label}: the corrupt stage key must be omitted, not coerced`);
      assert.equal(samples[0].stages.runtime_lock_ms, 0,
        `${label}: genuine zero stages stay intact`);
      const report = summarizeEngineStartup(samples);
      assert.equal(report.groups.cold.stages.spawn_engine_ms.count, 0,
        `${label}: the corrupt stage must not merge into the distribution as a 0/1 ms bucket`);
      assert.equal(report.groups.cold.stages.runtime_lock_ms.count, 1,
        `${label}: the genuine zero control must still count`);
      assert.equal(report.groups.cold.stages.runtime_lock_ms.p50_ms, 0,
        `${label}: the genuine zero control must keep its value`);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});

test('importing the entry under node -e must not crash on the CLI main block', () => {
  // The main block used to evaluate pathToFileURL(process.argv[1]) even when
  // argv[1] is undefined (`node -e`, the REPL), throwing a bare TypeError
  // and breaking every import of the module. The audit-compat-style guard
  // skips the CLI block instead; a revert turns this red.
  const entryUrl = new URL('../scripts/engine-startup-report.mjs', import.meta.url);
  const result = spawnSync(process.execPath, [
    '-e',
    `import(${JSON.stringify(entryUrl.href)}).then(() => process.stdout.write('imported-clean'))`,
  ], { encoding: 'utf8', timeout: 60_000 });
  assert.equal(result.status, 0, `the module must import cleanly: ${result.stderr}`);
  assert.equal(result.stdout, 'imported-clean',
    'the CLI main block must not run when argv[1] is missing');
  assert.doesNotMatch(result.stderr, /TypeError/);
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

test('oversized sidecars read only the newest tail window and drop the partial first line', async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-tail-'));
  const errors = [];
  t.mock.method(console, 'error', (...args) => { errors.push(args.join(' ')); });
  try {
    const file = path.join(root, 'timing_events.jsonl');
    const lines = [];
    for (let index = 0; index < 60; index += 1) {
      lines.push(...turnEvents(`turn-${index}`, 'cold', 2_000 + index, 10_000 + index * 100)
        .split('\n')
        .map((line) => {
          const event = JSON.parse(line);
          event.pad = '汉😀'.repeat(30);
          return JSON.stringify(event);
        }));
    }
    const rawLines = lines;
    // Choose the window size so its first byte lands on the second byte of a
    // 4-byte emoji inside a known assistant_done line: both the partial line
    // and the split UTF-8 sequence must be discarded before decoding.
    const targetIndex = 111; // assistant_done of turn-55
    assert.equal(JSON.parse(rawLines[targetIndex]).event, 'assistant_done');
    const prefix = rawLines.slice(0, targetIndex).join('\n') + '\n';
    const targetLine = rawLines[targetIndex];
    const beforeEmoji = Buffer.byteLength(targetLine.slice(0, targetLine.indexOf('汉😀')));
    const cutOffset = Buffer.byteLength(prefix) + beforeEmoji + 4;
    const fullText = `${rawLines.join('\n')}\n`;
    const totalBytes = Buffer.byteLength(fullText);
    const maxBytes = totalBytes - cutOffset;
    assert.ok(maxBytes < totalBytes && cutOffset > 0);
    await writeFile(file, fullText);

    const samples = await collectEngineStartupSamples(file, { maxBytes });
    assert.ok(errors.some(line => line.includes(`last ${maxBytes} bytes`) && line.includes('Rust rejects files over 32 MiB')),
      `stderr must state tail-window behavior and Rust's limit: ${JSON.stringify(errors)}`);
    const expectedTotals = rawLines.slice(targetIndex + 1)
      .filter(Boolean)
      .map(line => JSON.parse(line))
      .filter(event => event.event === 'assistant_done')
      .map(event => event.engine_startup.engine_acquire.total_ms);
    assert.deepEqual(
      samples.map(sample => sample.total_ms),
      expectedTotals,
      'only complete JSON lines after the partial first line survive, in tail order',
    );
    assert.equal(samples.some(sample => sample.total_ms === 2_055), false,
      'the straddling turn-55 total_ms must not leak from a partial JSON fragment');

    const smallSamples = await collectEngineStartupSamples(file, { maxBytes: totalBytes });
    assert.equal(smallSamples.length, 60);
    assert.equal(errors.length, 1, 'non-oversized file emits no truncation notice');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a tail window starting exactly on a line boundary keeps its first complete record', async (t) => {
  // Dropping through the first LF exists only to remove a PARTIAL first
  // line. When the window's first byte lands exactly on a line boundary
  // (the previous byte is an LF), the blind drop used to discard the first
  // complete record inside the window too, silently shrinking the retained
  // samples. One lookahead byte before the window now tells the two cases
  // apart; a revert to the blind drop turns this red (turn-8 would lose its
  // assistant_done even though the window starts at its first byte).
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-boundary-'));
  const errors = [];
  t.mock.method(console, 'error', (...args) => { errors.push(args.join(' ')); });
  try {
    const file = path.join(root, 'timing_events.jsonl');
    const lines = [];
    for (let index = 0; index < 10; index += 1) {
      lines.push(...turnEvents(`turn-${index}`, 'cold', 3_000 + index, 10_000 + index * 100)
        .split('\n'));
    }
    const targetIndex = lines.findIndex((line) => {
      const event = JSON.parse(line);
      return event.turn_id === 'turn-8' && event.event === 'assistant_done';
    });
    assert.ok(targetIndex > 0);
    // Byte offset of the first byte of that line: the byte before the window
    // is the LF closing the previous line, so the window starts exactly on a
    // line boundary.
    const cutOffset = lines.slice(0, targetIndex)
      .reduce((offset, line) => offset + Buffer.byteLength(line) + 1, 0);
    const fullText = `${lines.join('\n')}\n`;
    const totalBytes = Buffer.byteLength(fullText);
    const maxBytes = totalBytes - cutOffset;
    assert.ok(maxBytes > 0 && maxBytes < totalBytes);
    await writeFile(file, fullText);

    const samples = await collectEngineStartupSamples(file, { maxBytes });
    assert.equal(samples[0].total_ms, 3_008,
      'the first complete record inside the window must be retained');
    assert.equal(samples[0].send_to_ready_ms, null,
      'retention still starts at the window: its user_start before it is not read');
    const expectedTotals = lines.slice(targetIndex)
      .map((line) => JSON.parse(line))
      .filter((event) => event.event === 'assistant_done')
      .map((event) => event.engine_startup.engine_acquire.total_ms);
    assert.deepEqual(
      samples.map((sample) => sample.total_ms),
      expectedTotals,
      'exactly the complete records from the boundary line on survive',
    );
    assert.ok(errors.some((line) => line.includes(`last ${maxBytes} bytes`)
      && line.includes('complete lines only')),
      `the over-cap notice must stay on stderr: ${JSON.stringify(errors)}`);

    const whole = await collectEngineStartupSamples(file, { maxBytes: totalBytes });
    assert.equal(whole.length, 10);
    assert.equal(errors.length, 1, 'non-oversized file emits no truncation notice');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('sidecar ingestion uses a bounded worker pool and bounded peak RSS', async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pinvou-engine-pool-'));
  try {
    const sessionCount = 200;
    const fileBuffers = [];
    for (let index = 0; index < sessionCount; index += 1) {
      const session = path.join(root, `session-${String(index).padStart(3, '0')}`);
      await mkdir(session);
      // ~1 MiB per file: newest event at the end of each file. Under an
      // unbounded Promise.all these materialize hundreds of MB of strings
      // simultaneously; under the default pool at most 8 are in flight.
      const padLine = `${'x'.repeat(1024)}\n`;
      const newest = JSON.stringify({ event: 'user_start', turn_id: `u-${index}`, timestamp: 5_000 })
        + '\n'
        + JSON.stringify({
          event: 'assistant_done',
          turn_id: `u-${index}`,
          timestamp: 5_420,
          engine_startup: {
            engine_ready_timestamp: 5_405,
            engine_turn_started_timestamp: 5_415,
            first_output_timestamp: 5_445,
            engine_acquire: { kind: 'cold', total_ms: 1000 + index },
          },
        });
      const head = `{"event":"user_start","turn_id":"old-${index}","timestamp":1000}\n`;
      const content = head + padLine.repeat(Math.floor((1024 * 1024 - head.length - newest.length - 1) / 1025)) + newest;
      fileBuffers.push(Buffer.byteLength(content));
      await writeFile(path.join(session, 'timing_events.jsonl'), content);
    }

    let active = 0;
    let maxActive = 0;
    const samples = await collectEngineStartupSamples(root, {
      concurrency: 8,
      readSidecar: async (file, cap) => {
        active += 1;
        maxActive = Math.max(maxActive, active);
        try {
          await new Promise((resolve) => { setTimeout(resolve, 5); });
          return await readFile(file, 'utf8').then(text => (text.length > cap ? text.slice(-cap) : text));
        } finally {
          active -= 1;
        }
      },
    });
    assert.equal(samples.length, sessionCount);
    assert.ok(maxActive > 1, `pool must overlap I/O (maxActive=${maxActive})`);
    assert.ok(maxActive <= 8, `pool must not exceed configured concurrency (maxActive=${maxActive})`);
    assert.deepEqual(samples.map(sample => sample.total_ms), Array.from({ length: sessionCount }, (_, i) => 1000 + i));

    // Real reader, default 32 MiB cap over 200 ~1 MiB sidecars: check the
    // process peak RSS does not jump by hundreds of MB.
    const realMaxRssBefore = process.resourceUsage().maxRSS;
    const realSamples = await collectEngineStartupSamples(root);
    const maxRssDeltaMiB = (process.resourceUsage().maxRSS - realMaxRssBefore) / 1024;
    assert.equal(realSamples.length, sessionCount);
    assert.ok(maxRssDeltaMiB < 150, `200 sidecars must not fan out unbounded in memory; peak RSS delta ${maxRssDeltaMiB.toFixed(1)} MiB`);

    await assert.rejects(collectEngineStartupSamples(root, { concurrency: 0 }), /concurrency must be a positive integer/);
    await assert.rejects(collectEngineStartupSamples(root, { maxBytes: 0 }), /maxBytes must be a positive integer/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
