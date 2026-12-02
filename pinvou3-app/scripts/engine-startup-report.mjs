#!/usr/bin/env node

import { readFile, readdir, stat } from 'node:fs/promises';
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

function distribution(values) {
  const finite = values.filter(Number.isFinite);
  return {
    count: finite.length,
    p50_ms: percentile(finite, 0.5),
    p95_ms: percentile(finite, 0.95),
    max_ms: finite.length ? finite.reduce((maximum, value) => Math.max(maximum, value), -Infinity) : null,
  };
}

function optionalNumber(value) {
  return value == null ? null : Number(value);
}

async function timingFiles(input) {
  const info = await stat(input);
  if (info.isFile()) return [input];
  const entries = await readdir(input, { withFileTypes: true });
  const direct = entries.find(entry => entry.isFile() && entry.name === 'timing_events.jsonl');
  if (direct) return [path.join(input, direct.name)];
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
    if (event.event === 'user_start') turn.userStart = Number(event.timestamp);
    if (event.event === 'assistant_done' && event.engine_startup?.engine_acquire) {
      turn.engineReady = optionalNumber(event.engine_startup.engine_ready_timestamp);
      turn.engineTurnStarted = optionalNumber(event.engine_startup.engine_turn_started_timestamp);
      turn.firstOutput = optionalNumber(event.engine_startup.first_output_timestamp);
      turn.acquire = event.engine_startup.engine_acquire;
    }
    turns.set(key, turn);
  }
}

export async function collectEngineStartupSamples(input) {
  const files = await existingTimingFiles(input);
  const turns = new Map();
  await Promise.all(files.map(async (file, index) => {
    ingestFile(await readFile(file, 'utf8'), index, turns);
  }));
  const samples = [];
  for (const turn of turns.values()) {
    const kind = turn.acquire?.kind;
    if (!KINDS.includes(kind) || !Number.isFinite(Number(turn.acquire.total_ms))) continue;
    samples.push({
      kind,
      total_ms: Number(turn.acquire.total_ms),
      send_to_ready_ms: Number.isFinite(turn.userStart) && Number.isFinite(turn.engineReady)
        ? Math.max(0, turn.engineReady - turn.userStart)
        : null,
      ready_to_first_output_ms: Number.isFinite(turn.engineReady) && Number.isFinite(turn.firstOutput)
        ? Math.max(0, turn.firstOutput - turn.engineReady)
        : null,
      ready_to_turn_started_ms: Number.isFinite(turn.engineReady) && Number.isFinite(turn.engineTurnStarted)
        ? Math.max(0, turn.engineTurnStarted - turn.engineReady)
        : null,
      turn_started_to_first_output_ms: Number.isFinite(turn.engineTurnStarted) && Number.isFinite(turn.firstOutput)
        ? Math.max(0, turn.firstOutput - turn.engineTurnStarted)
        : null,
      send_to_first_output_ms: Number.isFinite(turn.userStart) && Number.isFinite(turn.firstOutput)
        ? Math.max(0, turn.firstOutput - turn.userStart)
        : null,
      stages: Object.fromEntries(STAGES.map(stage => [stage, Number(turn.acquire[stage]) || 0])),
    });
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
      send_to_ready: distribution(selected.map(sample => sample.send_to_ready_ms)),
      ready_to_first_output: distribution(selected.map(sample => sample.ready_to_first_output_ms)),
      ready_to_turn_started: distribution(selected.map(sample => sample.ready_to_turn_started_ms)),
      turn_started_to_first_output: distribution(selected.map(sample => sample.turn_started_to_first_output_ms)),
      send_to_first_output: distribution(selected.map(sample => sample.send_to_first_output_ms)),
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

export function formatEngineStartupReport(report) {
  const lines = [
    'Engine 启动观测（毫秒）',
    '类型\t样本\t获取 P50\t获取 P95\t发送→就绪 P95\t就绪→启动 P95\t启动→首输出 P95\t发送→首输出 P95',
  ];
  for (const kind of KINDS) {
    const group = report.groups[kind];
    lines.push([
      kind,
      group.acquisition.count,
      cell(group.acquisition.p50_ms),
      cell(group.acquisition.p95_ms),
      cell(group.send_to_ready.p95_ms),
      cell(group.ready_to_turn_started.p95_ms),
      cell(group.turn_started_to_first_output.p95_ms),
      cell(group.send_to_first_output.p95_ms),
    ].join('\t'));
  }
  const verdicts = {
    insufficient_samples: `证据不足：cold 与 reused 各需要至少 ${report.criteria.min_samples_per_group} 个样本。`,
    cold_start_issue_confirmed: `问题成立：cold 获取 P95 超过 ${report.criteria.cold_p95_threshold_ms} ms，且相对 reused 的理论改善空间达到 ${report.criteria.min_potential_improvement_percent}%。`,
    cold_start_within_threshold: `无需改动：cold 获取 P95 未超过 ${report.criteria.cold_p95_threshold_ms} ms。`,
    prewarm_ceiling_below_target: `不建议预热：即使达到 reused P95，理论改善也不足 ${report.criteria.min_potential_improvement_percent}%。`,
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
      ? `范围为 ${minimum} 到 ${maximum}`
      : `不得小于 ${minimum}`;
    throw new Error(`${flag} 需要${integer ? '整数' : '数字'}，且${range}`);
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
        throw new Error('--input 需要路径');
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
    else throw new Error(`未知参数: ${arg}`);
  }
  return options;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const samples = await collectEngineStartupSamples(options.input);
  const report = summarizeEngineStartup(samples, options);
  process.stdout.write(`${options.json ? JSON.stringify(report, null, 2) : formatEngineStartupReport(report)}\n`);
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  // eslint-disable-next-line unicorn/prefer-top-level-await -- 保持 main().catch 的定向错误文案与 exitCode 语义；改为顶层 await 会把失败变成未捕获的模块级异常
  main().catch(error => {
    process.stderr.write(`Engine 启动报告生成失败: ${error.message}\n`);
    process.exitCode = 1;
  });
}
