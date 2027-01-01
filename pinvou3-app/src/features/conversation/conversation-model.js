import { pathBasename } from '../../shared/path-utils.js';
import { isShellExecutionTool, isShellExecutionToolCall } from '../../shared/shell-tools.mjs';

const ESC = String.fromCodePoint(0x1b);
const BEL = String.fromCodePoint(0x07);
const C1_CSI = String.fromCodePoint(0x9b);
const OSC_SEQUENCE = new RegExp(String.raw`${ESC}\][\s\S]*?(?:${BEL}|${ESC}\\)`, 'g');
const CSI_SEQUENCE = new RegExp(String.raw`(?:${ESC}\[|${C1_CSI})[0-?]*[ -/]*[@-~]`, 'g');
const SINGLE_ESCAPE_SEQUENCE = new RegExp(`${ESC}[()][0-2A-Z]`, 'g');
/**
 * 底座 `agent` 工具的 spawn 判定（与协调操作区分）。
 *
 * schema：`action ∈ {start,status,peek,wait,cancel}`，缺省 start；spawn 必带
 * 任务正文（prompt/message/objective/items 之一，底座 parse_text_or_items
 * 同源）。status/wait/cancel 只是对既有子智能体的协调操作，不代表一次新
 * 委派——把它们也画成专家卡会虚增"派出人数"。
 * 定义在 conversation 层（自包含，无跨域 import）：折叠豁免与专家卡渲染
 * 都要用它，而本文件会被单独拷进 Codex ACP 时间线测试沙箱。
 */
export function isExpertDelegationCall(name, args) {
  if (name !== 'agent') return false;
  const input = args && typeof args === 'object' ? args : {};
  if (String(input.action || 'start') !== 'start') return false;
  return Boolean(expertDelegationText(input));
}

/**
 * `agent(action=wait)` is the persisted compatibility form; `agents/wait` is
 * the canonical coordination tool. They have identical presentation semantics.
 */
export function isAgentWaitCall(name, args) {
  const toolName = String(name || '').trim().toLowerCase();
  if (toolName === 'agents/wait') return true;
  if (toolName !== 'agent') return false;
  const input = args && typeof args === 'object' ? args : {};
  return String(input.action || '').trim().toLowerCase() === 'wait';
}

/**
 * 把底座 `parse_text_or_items` 接受的任务正文归一成专家卡可展示的文本。
 * 保持在 conversation 层，与 spawn 判定共用同一契约，避免出现“能派出、
 * 卡片却没有任务摘要”的两套解析规则。
 */
export function expertDelegationText(args) {
  const input = args && typeof args === 'object' ? args : {};
  for (const key of ['prompt', 'message', 'objective']) {
    if (typeof input[key] === 'string' && input[key].trim()) return input[key].trim();
  }
  if (!Array.isArray(input.items)) return '';
  return input.items.map((item) => {
    if (!item || typeof item !== 'object') return '';
    const type = String(item.type || 'text').trim();
    const text = typeof item.text === 'string' ? item.text.trim() : '';
    if (type === 'text') return text;
    if (type === 'mention' && item.name && item.path) return `[mention:${item.name}](${item.path})`;
    if (type === 'skill' && item.name && item.path) return `[skill:${item.name}](${item.path})`;
    if (type === 'local_image' && item.path) return `[local_image:${item.path}]`;
    if (type === 'image' && item.image_url) return `[image:${item.image_url}]`;
    return text || '[input]';
  }).filter(Boolean).join('\n');
}

const OPERATION_ITEM_TYPES = new Set(['command_execution', 'file_change', 'tool']);

/// Single source for the operation-item membership so every lane filters with
/// the same list (exported for the codex/ACP lane and the shared timeline).
export function isOperationItemType(type) {
  return OPERATION_ITEM_TYPES.has(type);
}

const SEARCH_TOOL_NAMES = new Set([
  'web_search',
  'mcp_iwencai_news_search',
  'search_web',
]);
const FETCH_TOOL_NAMES = new Set([
  'fetch_url',
  'web_fetch',
  'web.fetch',
]);

export function externalMarkdownUrl(value) {
  const url = String(value || '').trim();
  return /^https?:\/\/[^\s]+$/i.test(url) ? url : '';
}

export function workspaceMarkdownResource(value) {
  const path = String(value || '').trim();
  if (!path || path.startsWith('#') || /^(?:https?|mailto|tel|data|javascript):/i.test(path)) return '';
  return path;
}

export function toolWorkspaceResources(tool) {
  const resources = [];
  const seen = new Set();
  const add = (value, name = '') => {
    const path = String(value || '').trim();
    if (!path || seen.has(path)) return;
    seen.add(path);
    const basename = pathBasename(path, { fallback: path });
    const label = String(name || '').trim();
    resources.push({ path, name: !label || label === path ? basename : label });
  };
  for (const location of tool && tool.locations || []) {
    add(location && typeof location === 'object' ? location.path : location);
  }
  const visit = (value) => {
    if (!value || typeof value !== 'object') return;
    if (value.type === 'resource_link') add(value.uri, value.name);
    else if (value.type === 'diff') add(value.path);
    if (Array.isArray(value)) value.forEach(visit);
    else Object.values(value).forEach(visit);
  };
  visit(tool && tool.content);
  return resources;
}

export function collectToolWorkspaceResources(items) {
  const resources = [];
  const seen = new Set();
  for (const item of items || []) {
    for (const resource of toolWorkspaceResources(item.tool)) {
      if (seen.has(resource.path)) continue;
      seen.add(resource.path);
      resources.push(resource);
    }
  }
  return resources;
}

export function isNearConversationBottom(element, threshold = 96) {
  if (!element) return true;
  return (element.scrollHeight - element.scrollTop - element.clientHeight) < threshold;
}

/**
 * Detect a scroll jump caused by the browser clamping scrollTop after the content
 * shrank (e.g. content-visibility replacing its intrinsic-size estimate with a
 * smaller real height), as opposed to the user scrolling up. Scroll events fired
 * by such a clamp must not be treated as history browsing.
 */
export function isShrinkClampedToBottom(element, lastScrollHeight, epsilon = 1) {
  if (!element) return false;
  const shrink = (lastScrollHeight || 0) - element.scrollHeight;
  if (shrink <= epsilon) return false;
  return (element.scrollHeight - element.scrollTop - element.clientHeight) <= epsilon;
}

/**
 * 侧栏开合会改变聊天列宽并触发全文重排。保存距底部距离，布局完成后恢复，
 * 这样贴底的流式会话仍贴底，浏览历史时也不会因换行增多而跳到更早内容。
 */
export function captureConversationScrollPosition(element, stickToBottom = false) {
  if (!element) return null;
  return {
    stickToBottom: Boolean(stickToBottom),
    bottomGap: Math.max(0, element.scrollHeight - element.scrollTop - element.clientHeight),
  };
}

export function restoreConversationScrollPosition(element, snapshot) {
  if (!element || !snapshot) return null;
  const maxScrollTop = Math.max(0, element.scrollHeight - element.clientHeight);
  const bottomGap = Math.max(0, Number(snapshot.bottomGap) || 0);
  element.scrollTop = snapshot.stickToBottom
    ? maxScrollTop
    : Math.max(0, maxScrollTop - bottomGap);
  return element.scrollTop;
}

/**
 * 浏览器不是终端，展示命令和输出前清理 ANSI、OSC 超链接等控制序列。
 */
export function stripTerminalControlSequences(value) {
  return String(value ?? '')
    .replace(OSC_SEQUENCE, '')
    .replace(CSI_SEQUENCE, '')
    .replace(SINGLE_ESCAPE_SEQUENCE, '');
}

function searchToolName(tool) {
  return String(tool && (tool.name || tool.title) || '').trim().toLowerCase();
}

function canonicalToolAction(tool) {
  const input = tool && tool.rawInput && typeof tool.rawInput === 'object'
    ? tool.rawInput
    : tool && tool.args && typeof tool.args === 'object'
      ? tool.args
      : {};
  return String(input.action || '').trim().toLowerCase();
}

export function isSearchTool(tool) {
  const name = searchToolName(tool);
  return String(tool && tool.kind || '').toLowerCase() === 'search'
    || (name === 'web' && canonicalToolAction(tool) === 'search')
    || SEARCH_TOOL_NAMES.has(name);
}

export function isFetchTool(tool) {
  const name = searchToolName(tool);
  return String(tool && tool.kind || '').toLowerCase() === 'fetch'
    || (name === 'web' && canonicalToolAction(tool) === 'fetch')
    || FETCH_TOOL_NAMES.has(name);
}

function decodeSearchFragment(value) {
  return String(value || '')
    .replaceAll(String.raw`\r`, '')
    .replaceAll(String.raw`\n`, '\n')
    .replaceAll(String.raw`\"`, '"')
    .replaceAll('\\\\', '\\')
    .trim();
}

function searchSourceLabel(name, rawOutput) {
  const sourceMatch = String(rawOutput || '').match(/"source"\s*:\s*"([^"]+)"/i);
  const source = sourceMatch && sourceMatch[1] ? sourceMatch[1].trim() : '';
  if (source) return source.toLowerCase() === 'bing' ? 'Bing' : source;
  if (name === 'mcp_iwencai_news_search') return '同花顺新闻';
  if (name === 'web_search' || name === 'web') return '网页搜索';
  return '搜索';
}

function validSearchUrl(value) {
  return externalMarkdownUrl(decodeSearchFragment(value));
}

function collectSearchResults(rawOutput) {
  const text = decodeSearchFragment(rawOutput);
  const results = [];
  const seen = new Set();
  function add(titleValue, urlValue) {
    const title = decodeSearchFragment(titleValue).replaceAll(/\s+/g, ' ');
    const url = validSearchUrl(urlValue);
    if (!title || !url || seen.has(url)) return;
    seen.add(url);
    results.push({ title, url });
  }

  // web_search: title 紧邻 url；同花顺新闻 MCP: url 后夹带 id/uid 等字段再到 title。
  let match;
  const titleThenUrl = /"title"\s*:\s*"([^"\n]{1,500})"\s*,\s*"url"\s*:\s*"([^"\n]{1,2000})"/g;
  // biome-ignore lint/suspicious/noAssignInExpressions: assignment doubles as the loop condition; refactoring hurts readability
  while ((match = titleThenUrl.exec(text))) add(match[1], match[2]);
  const urlThenTitle = /"url"\s*:\s*"(https?:[^"\n]{1,2000})"[\s\S]{0,700}?"title"\s*:\s*"([^"\n]{1,500})"/g;
  // biome-ignore lint/suspicious/noAssignInExpressions: assignment doubles as the loop condition; refactoring hurts readability
  while ((match = urlThenTitle.exec(text))) add(match[2], match[1]);
  return results;
}

// search/fetch 工具卡片共用的原始输入/输出规整:rawInput 仅接受对象;
// rawOutput 优先取 rawOutput 字段,缺省回退 content,非字符串一律 JSON 化。
function toolRawIO(tool) {
  const rawInput = tool && tool.rawInput && typeof tool.rawInput === 'object'
    ? tool.rawInput
    : {};
  const rawOutputValue = tool && (tool.rawOutput == null ? tool.content : tool.rawOutput);
  const rawOutput = typeof rawOutputValue === 'string'
    ? rawOutputValue
    : rawOutputValue == null
      ? ''
      : JSON.stringify(rawOutputValue, null, 2);
  return { rawInput, rawOutput };
}

export function searchToolDetails(tool) {
  if (!isSearchTool(tool)) return null;
  const { rawInput, rawOutput } = toolRawIO(tool);
  const name = searchToolName(tool);
  const countMatch = rawOutput.match(/"count"\s*:\s*(\d+)/i);
  const query = String(rawInput.query || rawInput.q || rawInput.keyword || '').trim();
  const results = collectSearchResults(rawOutput);
  return {
    query,
    source: searchSourceLabel(name, rawOutput),
    count: countMatch ? Number(countMatch[1]) : null,
    results,
    rawOutput,
    compacted: /compacted to protect context|output truncated for context|\(Original:\s*\d+\s+chars/i.test(rawOutput),
  };
}

function fetchContentTypeLabel(contentType) {
  const normalized = String(contentType || '').toLowerCase();
  if (normalized.includes('html')) return 'HTML';
  if (normalized.includes('json')) return 'JSON';
  if (normalized.includes('markdown')) return 'Markdown';
  if (normalized.startsWith('text/')) return '文本';
  return normalized ? contentType : '网页内容';
}

export function fetchToolDetails(tool) {
  if (!isFetchTool(tool)) return null;
  const { rawInput, rawOutput } = toolRawIO(tool);
  // rawOutputValue 为对象时 rawOutput 即其 JSON 文本,这里统一走解析取回;
  // 非字符串对象的字段读取与直取原对象等价(payload 只读)。
  let payload = null;
  if (rawOutput) {
    try { payload = JSON.parse(rawOutput); } catch { /* non-JSON output is treated as text */ }
  }
  payload = payload && typeof payload === 'object' ? payload : {};
  const url = String(payload.url || rawInput.url || '').trim();
  let hostname = '';
  let target = url;
  try {
    const parsed = new URL(url);
    hostname = parsed.hostname.replace(/^www\./, '');
    const path = parsed.pathname === '/' ? '' : parsed.pathname;
    const displayPath = path.length > 36 ? `${path.slice(0, 36)}…` : path;
    target = `${hostname}${displayPath}`;
  } catch { /* no-op by design; see surrounding context */ }
  const statusValue = payload.status;
  const status = statusValue == null || statusValue === '' ? null : Number(statusValue);
  const content = typeof payload.content === 'string' ? payload.content : '';
  const preview = content.replaceAll(/\s+/g, ' ').trim().slice(0, 320);
  const contentType = String(payload.content_type
    || (payload.headers && (payload.headers['content-type'] || payload.headers['Content-Type']))
    || '');
  return {
    url,
    target: target || hostname || '网页',
    status: Number.isFinite(status) ? status : null,
    contentType,
    contentTypeLabel: fetchContentTypeLabel(contentType),
    contentLength: content.length,
    preview,
    truncated: payload.truncated === true,
    rawOutput,
  };
}

/**
 * Item 是事实语义，presentation 只控制视觉聚合。工具组不会改写、合并或丢弃
 * 任何 Item；展开后仍按原始时序逐项展示。
 */
export function presentConversationItems(items) {
  const result = [];
  for (const item of items || []) {
    if (OPERATION_ITEM_TYPES.has(item.type)) {
      // Spawn-type `agent` delegation calls stay out of the tool group: the
      // group defaults to collapsed on history load, which would hide the
      // whole delegation. status/wait coordination operations group as usual.
      // legacyItem 仅存在于聊天投影，Codex ACP 的同名外部工具不受影响。
      if (
        item.legacyItem && item.tool
        && isExpertDelegationCall(item.tool.name, item.legacyItem.args)
      ) {
        result.push(item);
        continue;
      }
      const previous = result[result.length - 1];
      if (previous && previous.type === 'tool_group') {
        previous.items.push(item);
        continue;
      }
      result.push({
        id: `tool-group-${item.id}`,
        type: 'tool_group',
        items: [item],
      });
      continue;
    }
    result.push(item);
  }
  return result;
}

export function commandExecutionDetails(tool) {
  // forDisplay=true never takes the exit-code-only branch, so the display
  // path always returns the details object (the union includes `number |
  // null` only because commandExecutionExitCode shares the reader).
  return /** @type {{ command: string, cwd: string, output: string, exitCode: number | null, summary: string, commandCount: number }} */ (readCommandExecution(tool, true));
}

export function commandExecutionExitCode(tool) {
  return readCommandExecution(tool, false);
}

function readCommandExecution(tool, forDisplay) {
  const rawInput = tool && tool.rawInput;
  const rawOutput = tool && tool.rawOutput;
  const hasInputCommand = rawInput && typeof rawInput === 'object' && rawInput.command != null;
  const titleFallback = hasInputCommand ? '' : (tool && tool.title);
  const titleIsCommandAlias = titleFallback === (tool && tool.name)
    || isShellExecutionTool(titleFallback);
  const command = hasInputCommand
    ? stripTerminalControlSequences(rawInput.command)
    : stripTerminalControlSequences(titleIsCommandAlias ? '' : titleFallback);
  const cwd = rawInput && typeof rawInput === 'object' && rawInput.cwd != null
    ? stripTerminalControlSequences(rawInput.cwd)
    : '';
  let output = '';
  let exitCode = null;
  if (typeof rawOutput === 'string') {
    output = rawOutput;
  } else if (rawOutput && typeof rawOutput === 'object') {
    output = String(
      rawOutput.formatted_output
        ?? rawOutput.output
        ?? rawOutput.text
        ?? '',
    );
    const code = rawOutput.exit_code ?? rawOutput.exitCode;
    // eslint-disable-next-line unicorn/prefer-includes-over-repeated-comparisons -- strict null/''-guard chain, not a membership test (see the contract comment below); an array literal would allocate per mapped message
    if (code !== undefined && code !== null && code !== '') exitCode = Number(code);
  }
  if (!output && tool && typeof tool.content === 'string') output = tool.content;
  // Statistics need no display output. Keep the original property reads and
  // coercions so malformed inputs still throw in the same order as display.
  output = forDisplay ? stripTerminalControlSequences(output) : String(output ?? '');
  const commandLines = command.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  const normalizedExitCode = Number.isNaN(exitCode) ? null : exitCode;
  const summary = commandLines[0] || String(tool && tool.title || '');
  if (!forDisplay) return normalizedExitCode;
  return {
    command,
    cwd,
    output,
    exitCode: normalizedExitCode,
    summary: commandLines.length === 0
      && (summary === tool?.name || isShellExecutionTool(summary))
      ? ''
      : summary,
    commandCount: commandLines.length,
  };
}

function timestampMs(value) {
  if (typeof value === 'number') return Number.isFinite(value) ? value : NaN;
  const parsed = Date.parse(value || '');
  return Number.isFinite(parsed) ? parsed : NaN;
}

export function elapsedMs(start, end, now = Date.now()) {
  const from = timestampMs(start);
  const parsedEnd = timestampMs(end);
  const to = Number.isFinite(parsedEnd) ? parsedEnd : now;
  if (!Number.isFinite(from) || !Number.isFinite(to)) return 0;
  return Math.max(0, to - from);
}

export function terminalStatus(status, exitCode = null) {
  const normalized = String(status || '').toLowerCase();
  if (normalized === 'failed' || (exitCode != null && exitCode !== 0)) return 'failed';
  if (['completed', 'done', 'cancelled', 'canceled'].includes(normalized)) return 'completed';
  return 'running';
}

/**
 * A wait call reports control-plane health, not the child task outcome. Keep
 * its raw status for diagnostics, but never roll it into the task failure badge.
 */
export function countsAsFailedOperation(item) {
  const tool = item && item.tool || {};
  const input = tool.rawInput ?? (item && item.legacyItem && item.legacyItem.args);
  if (isAgentWaitCall(tool.name, input)) return false;
  const shellOperation = !!item && (
    item.type === 'command_execution'
    || (item.type === 'tool' && isShellExecutionToolCall(tool))
  );
  const exitCode = shellOperation ? commandExecutionExitCode(tool) : null;
  return terminalStatus(item && item.status, exitCode) === 'failed';
}
