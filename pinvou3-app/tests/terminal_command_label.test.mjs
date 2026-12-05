import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';
import { dictEn } from '../src/shared/i18n/en.js';
import { dictJa } from '../src/shared/i18n/ja.js';
import { dictZh } from '../src/shared/i18n/zh.js';
import { commandExecutionDetails } from '../src/features/conversation/conversation-model.js';

const hadWindow = Object.hasOwn(globalThis, 'window');
globalThis.window ||= {};

const vite = await createServer({
  configFile: false,
  root: fileURLToPath(new URL('..', import.meta.url)),
  logLevel: 'error',
  server: { middlewareMode: true, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(async () => {
  await vite.close();
  if (!hadWindow) delete globalThis.window;
});

const { ToolCard } = await vite.ssrLoadModule('/src/features/tools/tool-renderers.jsx');

test('local shell records display a localized terminal label and preserve the tool ID', () => {
  for (const [dictionary, title] of [
    [dictZh, '终端命令'],
    [dictEn, 'Terminal command'],
    [dictJa, 'ターミナルコマンド'],
  ]) {
    for (const name of ['bash', 'Bash', 'exec_shell']) {
      const html = renderToStaticMarkup(React.createElement(ToolCard, {
        item: { name, state: 'failed', args: { command: 'Get-Process' } },
        t: dictionary,
        variant: 'timeline',
      }));
      assert.ok(html.includes('>' + title + '</span>'), html);
      assert.match(html, /Get-Process/);
      assert.ok(html.includes('data-tool-name="' + name + '"'));
      assert.ok(!html.includes('>' + name + '</span>'));
    }
  }
});

test('unrelated tools retain their names', () => {
  const html = renderToStaticMarkup(React.createElement(ToolCard, {
    item: { name: 'file_search', state: 'done', args: { query: 'example' } },
    t: dictEn,
    variant: 'timeline',
  }));
  assert.match(html, />file_search<\/span>/);
  assert.doesNotMatch(html, />Terminal command<\/span>/);
});

test('a shell alias is not fabricated as the missing command', () => {
  const record = { name: 'bash', title: 'bash', rawInput: {} };
  const missing = commandExecutionDetails(record);
  assert.equal(missing.command, '');
  assert.equal(missing.summary, '');
  const explicit = commandExecutionDetails({ ...record, rawInput: { command: 'bash' } });
  assert.equal(explicit.command, 'bash');
  assert.equal(explicit.summary, 'bash');
});
