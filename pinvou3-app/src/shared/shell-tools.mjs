// Single source of truth for the shell-execution tool-name set shared by the
// conversation projections and failure accounting (conversation-model.js,
// deepseek-conversation.js, subagent-conversation.mjs, codex/acp-state.js),
// the timeline/tool-card renderers (features/conversation, features/multiagent,
// features/tools), and the Rust host shell monitor
// (features/assistant/shell_output.rs, also linked by pinvou-cli through
// pinvou3-lib). The platform bridge layers (tauri terminal.js, web bridge.js)
// keep their own copies because both ship as verbatim classic <script src>
// bundles and cannot import an ESM module; keep this list in sync with them
// and with the Rust constant when adding a new shell tool name (pinned by
// tests/shell_task_projection.test.mjs).
export const SHELL_TOOL_NAMES = new Set([
  'bash',
  'exec_shell',
  'exec_shell_wait',
  'exec_wait',
  'task_shell_start',
  'task_shell_wait',
  'shell',
  'Bash',
]);

// Retired interactive shell aliases still present in persisted transcripts.
// They are not active runtime tools (the engine no longer emits them), but
// projecting them as terminal rows keeps old sessions readable instead of
// degrading them to generic tool cards.
export const LEGACY_SHELL_TOOL_NAMES = new Set([
  'exec_shell_interact',
  'exec_interact',
]);

export function normalizeShellToolName(name) {
  return typeof name === 'string' ? name.trim() : '';
}

export function isShellExecutionTool(name) {
  const normalized = normalizeShellToolName(name);
  return SHELL_TOOL_NAMES.has(normalized) || LEGACY_SHELL_TOOL_NAMES.has(normalized);
}

const NON_SHELL_TOOL_KINDS = new Set([
  'read',
  'edit',
  'delete',
  'move',
  'write',
  'search',
  'fetch',
  'think',
]);

/**
 * Identify a shell call from either a named tool record or the raw ACP tool
 * shape (title/kind/rawInput, no `name`). ACP tool objects classify by `kind`;
 * legacy/raw updates may omit `kind`, so infer shell execution from a shell
 * tool name/title or an explicit `rawInput.command` when `kind` is absent or
 * `other`.
 */
export function isShellExecutionToolCall(tool) {
  if (!tool || typeof tool !== 'object') return false;
  const kind = String(tool.kind || '').trim().toLowerCase();
  if (kind === 'execute') return true;
  if (NON_SHELL_TOOL_KINDS.has(kind)) return false;
  if (isShellExecutionTool(tool.name) || isShellExecutionTool(tool.title)) return true;
  if (kind && kind !== 'other') return false;
  const rawInput = tool.rawInput;
  return !!rawInput && typeof rawInput === 'object'
    && typeof rawInput.command === 'string' && rawInput.command.trim().length > 0;
}
