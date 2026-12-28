import assert from 'node:assert/strict';
import test from 'node:test';

import { localizeRuntimeErrorMessage } from '../src/shared/runtime-error-messages.mjs';

test('localizes CHECKPOINT_BUSY and writer profile markers in zh, en and ja', () => {
  const cases = [
    ['CHECKPOINT_BUSY', 'zh-Hans', /检查点/],
    ['rewind: CHECKPOINT_BUSY', 'en', /Checkpoints are being updated/],
    [new Error('CHECKPOINT_BUSY'), 'ja', /チェックポイント/],
    ['pptx_session_profile_unavailable', 'en', /presentation writer session profile/],
    ['gongwen_session_profile_unavailable', 'ja', /公文書ツール/],
    ['Error: pptx_session_profile_unavailable', 'zh-Hans', /演示文稿写入器/],
  ];
  for (const [input, lang, expected] of cases) {
    assert.match(localizeRuntimeErrorMessage(input, lang), expected);
  }
});

test('returns the raw message unchanged when no known marker is present', () => {
  assert.equal(
    localizeRuntimeErrorMessage(new Error('disk full: /tmp/a'), 'en'),
    'disk full: /tmp/a',
  );
  assert.equal(localizeRuntimeErrorMessage('plain failure', 'ja'), 'plain failure');
});
