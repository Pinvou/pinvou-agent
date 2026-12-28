import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { localizeCheckpointPreviewError } from '../src/features/codex/checkpoints.js';

for (const input of [
  new Error('CHECKPOINT_BUSY'),
  new Error('checkpoint_diff: CHECKPOINT_BUSY'),
  'CHECKPOINT_BUSY',
  'checkpoint_diff: CHECKPOINT_BUSY',
]) {
  assert.equal(
    localizeCheckpointPreviewError(input, 'en-US'),
    'Checkpoints are being updated. Try again shortly.',
  );
  assert.equal(
    localizeCheckpointPreviewError(input, 'zh-Hans'),
    '检查点正在更新，请稍后再回退',
  );
  assert.equal(
    localizeCheckpointPreviewError(input, 'ja-JP'),
    'チェックポイントを更新中です。しばらくしてから再度お試しください。',
  );
}

assert.equal(
  localizeCheckpointPreviewError(new Error('boom'), 'en-US'),
  'Error: boom',
);
assert.equal(
  localizeCheckpointPreviewError('读取检查点差异失败: boom', 'en-US'),
  '读取检查点差异失败: boom',
);
assert.equal(
  localizeCheckpointPreviewError(new Error('boom'), 'ja-JP'),
  'Error: boom',
);

const source = readFileSync(
  new URL('../src/features/codex/checkpoints.js', import.meta.url),
  'utf8',
);
assert.match(
  source,
  /error: localizeCheckpointPreviewError\(error, language\)/,
  'preview catch must route errors through localizeCheckpointPreviewError',
);
