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
const { ConversationTimeline } = await vite.ssrLoadModule('/src/features/conversation/ConversationTimeline.jsx');
const { projectSubagentTranscript } = await vite.ssrLoadModule('/src/features/multiagent/subagent-conversation.mjs');
const { projectAcpTimeline } = await vite.ssrLoadModule('/src/features/codex/acp-state.js');
const { CompactToolRow } = await vite.ssrLoadModule('/src/features/multiagent/SubagentTranscriptPanel.jsx');

const acpEvent = (seq, type, data, turnId = 'turn-shell') => ({
  version: 1,
  sessionId: 'session-shell',
  turnId,
  seq,
  timestamp: `2026-12-18T00:00:0${seq % 10}Z`,
  event: { type, data },
});

function rawAcpShellTurn({
  title = 'Bash',
  input = {},
  output = { exit_code: 0 },
  status = 'completed',
} = {}) {
  return projectAcpTimeline([
    acpEvent(1, 'tool_call', {
      update: {
        toolCallId: 'raw-shell',
        title,
        status,
        rawInput: input,
        rawOutput: output,
      },
    }),
  ]).turns[0];
}

test('local shell records display a localized terminal label and preserve the tool ID', () => {
  for (const [dictionary, title] of [
    [dictZh, '终端命令'],
    [dictEn, 'Terminal command'],
    [dictJa, 'ターミナルコマンド'],
  ]) {
    for (const name of [
      'bash', 'Bash', 'exec_shell', 'shell', 'task_shell_wait',
      'exec_shell_interact', 'exec_interact',
    ]) {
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

test('timeline renders real ACP raw shell rows as localized terminal commands', () => {
  const turn = rawAcpShellTurn({ input: {} });
  const shell = turn.items.find(item => item.type === 'command_execution');
  assert.ok(shell, 'raw ACP shell call missing kind/name must normalize to command_execution');
  assert.equal(shell.tool.name, 'Bash', 'shell alias title normalizes to the tool name');
  assert.equal(shell.tool.kind, 'execute', 'missing kind normalizes to execute');
  // Bypass compact tool-group folding so the row itself renders under SSR.
  turn.presentation = [shell];
  for (const [dictionary, title] of [
    [dictZh, '终端命令'],
    [dictEn, 'Terminal command'],
    [dictJa, 'ターミナルコマンド'],
  ]) {
    const html = renderToStaticMarkup(React.createElement(ConversationTimeline, {
      turns: [turn],
      copy: dictionary.uiConversation,
    }));
    assert.ok(html.includes('>' + title + '</span>'), html);
    assert.ok(!html.includes('>Bash<'));
  }
});

test('CompactToolRow renders raw ACP shell rows with command extraction and localized label', () => {
  const turn = rawAcpShellTurn({
    input: { command: 'npm test' },
    output: { exit_code: 1 },
  });
  const item = turn.items.find(entry => entry.type === 'command_execution');
  assert.ok(item, 'raw ACP shell call projects as command_execution');
  assert.equal(commandExecutionDetails(item.tool).command, 'npm test');
  for (const [dictionary, label] of [
    [dictZh, '命令'],
    [dictEn, 'Command'],
    [dictJa, 'コマンド'],
  ]) {
    const html = renderToStaticMarkup(React.createElement(CompactToolRow, {
      item,
      conversationCopy: dictionary.uiConversation,
    }));
    assert.ok(html.includes('>npm test</span>'), html);
    assert.ok(html.includes(label + ' · '), html);
    assert.ok(!html.includes('>Bash<'));
  }
  const direct = {
    type: 'tool',
    status: 'completed',
    tool: { title: 'Bash', rawInput: { command: 'npm test' } },
  };
  const directHtml = renderToStaticMarkup(React.createElement(CompactToolRow, {
    item: direct,
    conversationCopy: dictEn.uiConversation,
  }));
  assert.ok(directHtml.includes('>npm test</span>'), directHtml);
  assert.ok(directHtml.includes('Command · '), directHtml);
  assert.ok(!directHtml.includes('>Bash<'));
  const missing = { type: 'tool', status: 'completed', tool: { title: 'Bash', rawInput: {} } };
  for (const [dictionary, title] of [
    [dictZh, '终端命令'],
    [dictEn, 'Terminal command'],
    [dictJa, 'ターミナルコマンド'],
  ]) {
    const html = renderToStaticMarkup(React.createElement(CompactToolRow, {
      item: missing,
      conversationCopy: dictionary.uiConversation,
    }));
    assert.ok(html.includes('>' + title + '</span>'), html);
    assert.ok(!html.includes('>Bash<'));
  }
});

test('retired interactive shell aliases still project as terminal rows', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: 'interactive shell' }] },
      {
        role: 'assistant',
        content: [
          { type: 'tool_use', id: 'legacy-interact', name: 'exec_shell_interact', input: {} },
          { type: 'tool_use', id: 'legacy-interact-alias', name: 'exec_interact', input: {} },
        ],
      },
    ],
    agent: { agentId: 'a-legacy-shell', role: 'builder', done: true, failed: false, error: null },
  });
  for (const name of ['exec_shell_interact', 'exec_interact']) {
    const item = turns[0].items.find(entry => entry.tool && entry.tool.name === name);
    assert.equal(item.type, 'command_execution', `${name} must stay a terminal row`);
    assert.equal(item.tool.kind, 'execute');
  }
});
