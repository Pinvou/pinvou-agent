// 场景路由载荷 → 用户原文的互逆解析。
//
// 发送路径把用户原文包进只给模型看的路由文案（meta.pinvouPayloadText），气泡显示
// 的是原文；落盘的 user 消息却是包装后的全文。历史重放和远程准入拿不到发送时的
// 原文，只能从载荷反解，否则气泡里带着整段场景提示词。
//
// 分两级，宁可少剥也不吞用户内容：
// - 精确互逆：载荷逐字节等于构造函数对某段原文的输出。除「用户自己把整段载荷
//   粘贴进来」外零误判，且那种情况剥掉的也只是最外层——不需要任何旁证。
// - 旧版本文案兜底：路由正文随版本改过，升级前保存的会话逐字节对不上。各场景
//   包装的首行标题自引入起未变，按标题锚定剥离。锚点取最后一次出现：真包装在
//   落盘文本的尾部，标题若同时出现在用户原文里，取首次会把锚点之后（含用户
//   后续输入）整段吞掉；锚点后还要求紧跟路由正文的「- 」bullet 行，sidecar
//   位置漂移到相邻手打消息上时，手敲正文几乎不会长这样。这仍是启发式，只在
//   场景事件 sidecar 确认该消息是本场景发送时启用。
//
// 另有一类复合形态：发送路径把规范提及块（session-mention.js 的机器契约）拼在
// 载荷头部。后缀式包装对任意前缀天然免疫；前缀式的工作台则先剥块再走同一两级
// 判定，块原样留在还原结果里交还气泡解析（与后缀式复合同一形状）。
//
// 沿用 session-mention.js 的 window 全局约定发布给 classic-script 桥：桥不能反向
// import features，解析的单一事实源留在这里。
import {
  PERSONAL_WORKBENCH_SCENE_KEY,
  POSTER_SCENE_KEY,
  pinvouSceneTag,
} from './scene-registry.js';
import {
  SCENE_PAYLOAD_SEPARATOR,
  SUFFIX_SCENE_ROUTES,
  scenePayloadSuffix,
} from './work-scene-routes.js';
import { VISUAL_POSTER_AUDIT, VISUAL_POSTER_CONTEXT } from './visual-poster-scene.js';
import {
  DEFAULT_PERSONAL_WORKBENCH_PROMPT,
  PERSONAL_WORKBENCH_REQUEST_MARK,
} from './personal-workbench-scene.js';
import { splitSessionMentionBlock } from './session-mention.js';
import {
  SCENE_ATTACHMENT_PROMPT_COPY,
  SCENE_ATTACHMENT_PROMPT_MARK,
  SCENE_COMPOSER_MARK,
} from '../../shared/scene-attachment-prompt-copy.js';

// 四个「原文 + 分隔线 + 路由正文 + 自检」的后缀式场景。
const SUFFIX_ROUTES = [
  ...SUFFIX_SCENE_ROUTES,
  { key: POSTER_SCENE_KEY, context: VISUAL_POSTER_CONTEXT, audit: VISUAL_POSTER_AUDIT },
];

// Kept byte-identical with the Rust `SCHEDULED_TASK_CHAT_PROMPT`
// (src-tauri/src/features/scheduled/tasks.rs); tasks.rs and the bridge send
// path tests cross-check each other. When a scheduled-task creation flow sends
// from its session, the bridge prepends `scheduledTaskPendingGuide + "\n\n"`
// to the outermost model payload (outside the mention block and scene
// wrappers); bubbles and titles can only show the user's own text, so the
// prefix is stripped uniformly here — exact full text plus "\n\n", only at the
// very start of the string.
export const SCHEDULED_TASK_CHAT_GUIDE = [
  "我想创建一个 Pinvou 定时任务。请通过提问帮我确定方案，回复保持简短，不要长篇解释。",
  "",
  "这是一个纯对话收集流程。不要调用任何工具，不要写文件，不要读写 ~/.pinvou3，也不要手动创建 automations JSON。信息完整后只输出给前端解析的任务参数，前端会通过 create_scheduled_task 创建并打开任务详情，不再要求用户二次确认。",
  "",
  "严禁使用 schtasks、Windows Task Scheduler、任务计划程序、cron、crontab、systemd timer 或任何系统级计划任务。错误做法：使用 schtasks 创建 Windows 任务。正确做法：返回 scheduled-task-draft JSON，由 Pinvou 前端调用 create_scheduled_task。",
  "",
  "请一次只问我一个问题，并依次确认这些信息：",
  "1. 任务要做什么。",
  "2. 什么时候运行。支持每 N 小时（可指定起始时间）、每天指定时间、每周指定星期和时间、每月指定日期和时间，以及一次性定时（在指定时刻运行一次后自动结束，适合“明天 9 点提醒我一次”这类需求）。一次性定时的 AT 只用本地时刻 YYYY-MM-DDTHH:MM，不要带 Z 或时区偏移后缀。如果用户指定的一次性时刻已经过去，必须先和用户确认改成未来的时刻，不要输出草稿。草稿不支持分钟级频率（不要输出分钟级草稿）；如果用户要求“每 5 分钟”等分钟级频率，必须询问用户改成每 N 小时、每天指定时间、每周指定时间或每月指定日期，不要输出草稿。",
  "",
  "每次运行创建独立对话；同一个定时任务的所有运行对话共享该任务的专属工作间，不同任务互不共享。产物仍归属各次运行对话。不需要询问工作目录或权限设置。",
  "",
  "整理草稿时，请把时间转换成 rrule：",
  "- 每 6 小时一次，从 08:30 起算：FREQ=HOURLY;INTERVAL=6;BYHOUR=8;BYMINUTE=30",
  "- 每天 08:30：FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30",
  "- 每周一、三 09:30：FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30",
  "- 每月 1 日 09:30：FREQ=CRON;EXPR=30 9 1 * *",
  "- 2027-06-01 09:30 运行一次：FREQ=ONCE;AT=2027-06-01T09:30",
  "",
  "每月固定日期等自定义计划用 CRON 表达：FREQ=CRON;EXPR=<标准 5 字段 cron 表达式>，五个字段依次是 分 时 日 月 周，用空格分隔；分钟字段必须是固定值（不支持分钟级频率），其余字段支持 *、列表、区间和步进；rrule 只允许 FREQ 和 EXPR 两个字段。",
  "",
  "当信息足够时，请直接给出最终任务参数，并使用下面这种完整代码块格式：",
  "```scheduled-task-draft",
  "{",
  "  \"name\": \"AI 招聘情报晨报\",",
  "  \"prompt\": \"检索并汇总...\",",
  "  \"rrule\": \"FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30\",",
  "  \"paused\": false",
  "}",
  "```",
  "输出代码块后不要继续提问，也不要假装自己调用了创建命令；前端会负责创建任务。"
].join('\n');

const SCHEDULED_TASK_CHAT_GUIDE_PREFIX = `${SCHEDULED_TASK_CHAT_GUIDE}\n\n`;

export function stripScheduledTaskGuidePrefix(text) {
  const raw = String(text || '');
  return raw.startsWith(SCHEDULED_TASK_CHAT_GUIDE_PREFIX)
    ? raw.slice(SCHEDULED_TASK_CHAT_GUIDE_PREFIX.length)
    : raw;
}

// `allowHeaderAnchor` 关闭时只认逐字节互逆；打开后才按首行标题锚定旧版本文案。
function withoutTrailingNewlines(value) {
  let end = value.length;
  while (end > 0 && (value[end - 1] === '\n' || value[end - 1] === '\r')) end -= 1;
  return end === value.length ? value : value.slice(0, end);
}

function splitSuffixRoute(payload, route, allowHeaderAnchor) {
  const suffix = scenePayloadSuffix(route.context, route.audit);
  if (payload.length > suffix.length && payload.endsWith(suffix)) {
    return payload.slice(0, -suffix.length);
  }
  // 引擎或持久化可能在载荷尾部追加换行：对去掉尾随换行的副本再比一次。能多剥
  // 的只有包装之外的空白，不是用户内容；正文为空的裸包装仍然不算载荷。
  const trimmed = withoutTrailingNewlines(payload);
  if (trimmed !== payload && trimmed.length > suffix.length && trimmed.endsWith(suffix)) {
    return trimmed.slice(0, -suffix.length);
  }
  if (!allowHeaderAnchor) return null;
  const anchor = `${SCENE_PAYLOAD_SEPARATOR}${route.context.split('\n')[0]}\n`;
  // 取最后一次出现：包装总在尾部，用户原文里若也出现锚点样式，取首次会把
  // 锚点之后的全部原文吞掉。锚点后要求紧跟「- 」bullet（各场景路由正文的首行
  // 约定），手敲同款标题的后续正文几乎不会长这样——sidecar 漂移到相邻手打
  // 消息上时不再误吞，宁可少剥。
  const index = payload.lastIndexOf(anchor);
  if (index <= 0) return null;
  if (!payload.startsWith('- ', index + anchor.length)) return null;
  return payload.slice(0, index);
}

function splitWorkbenchBody(payload, allowHeaderAnchor) {
  const prefix = `${DEFAULT_PERSONAL_WORKBENCH_PROMPT}${PERSONAL_WORKBENCH_REQUEST_MARK}`;
  if (payload.length > prefix.length && payload.startsWith(prefix)) {
    return payload.slice(prefix.length);
  }
  if (!allowHeaderAnchor) return null;
  // 首句自场景引入起未变；当前提示词逐字节命中时不依赖它。标记取第一次出现：
  // 提示词在前、用户原文在后，原文里再出现「用户需求：」不影响切分点。
  const head = `${DEFAULT_PERSONAL_WORKBENCH_PROMPT.split('。')[0]}。`;
  const index = payload.indexOf(PERSONAL_WORKBENCH_REQUEST_MARK);
  if (!payload.startsWith(head) || index < head.length) return null;
  return payload.slice(index + PERSONAL_WORKBENCH_REQUEST_MARK.length) || null;
}

function splitWorkbenchRoute(payload, allowHeaderAnchor) {
  const body = splitWorkbenchBody(payload, allowHeaderAnchor);
  if (body !== null) return body;
  // 复合形态：块 + 载荷。matched 只认头部结构规范的块（解析器的容错把手写
  // 仿品原样交还）；仅引用无正文的块（text 为空）与块后跟不出的载荷都不剥，
  // 消息永不为空。
  const mention = splitSessionMentionBlock(payload);
  if (!mention.matched || !mention.text) return null;
  const inner = splitWorkbenchBody(mention.text, allowHeaderAnchor);
  if (inner === null) return null;
  return payload.slice(0, payload.length - mention.text.length) + inner;
}

function splitStaleRoute(payload, sceneHint) {
  const suffixRoute = SUFFIX_ROUTES.find(route => pinvouSceneTag(route.key) === sceneHint);
  const workbenchScene = pinvouSceneTag(PERSONAL_WORKBENCH_SCENE_KEY);
  const body = suffixRoute
    ? splitSuffixRoute(payload, suffixRoute, true)
    : (sceneHint === workbenchScene ? splitWorkbenchRoute(payload, true) : null);
  return body === null ? null : { scene: sceneHint, text: body };
}

// ── Persistent title-source parsing (replay auto-naming only, review
// 2026-11-27 P2) ────────────────────────────────────────────────────────────
//
// User messages in the authoritative transcript use the production format of
// chat.rs display_chat_message / the bridge formatAttachmentDisplayText: the
// body is followed by a "\n\n📎 <JSON file-name array>" line (an
// attachment-only message is just "📎 <array>"; transcripts from before JSON
// records used "📎 a · b"). If replay naming unwrapped scene payloads from
// that text directly, the suffix-style byte-exact inverse would always fail —
// the payload no longer ends with the route tail — and the separator plus
// route-guide remnants would leak into the sidebar title. Strip the trailing
// attachment line before scene unwrapping (with the first attachment name as
// the empty-body fallback, same source as chat.rs auto_title_source's
// fallback), then run the two-tier unwrap; the non-scene fallback keeps the
// body verbatim (matching chat.rs first_send_title_source).
//
// Attachment lines are read by form and vintage (review 2026-11-28 P3): the
// current production format emits only "📎 <JSON array>" for attachment-only
// messages, and only a JSON form at the very start of the message counts as
// an attachment record; a legacy " · " form at the start is shaped exactly
// like hand-typed paperclip body text (an attachment-less single line
// "📎 预算 · 草稿"), so it stays in the body and the title keeps the same
// semantics as chat.rs direct sends. Trailing record lines appended after the
// body are read in both old and new formats (for stripping before the
// scene-payload inverse); non-scene messages never truncate user body text
// based on this.
//
// The "body" unwrapped from a scene payload may also be a localized prompt
// injected by the UI: when an empty composer sends scene attachments, ChatView
// concatenates t.uiChatScenes.attachmentPrompt into the payload. If the
// unwrapped text equals any of the three-language copies verbatim, treat it as
// empty original text with the first attachment name as the title fallback
// (same semantics as the explicit-blank leg of chat.rs direct sends); the
// prompt sentence never becomes the title (review 2026-11-28 P3).
//
// When both unwrapping tiers fail but the text still carries a scene wrapper
// anchor (each scene route's first body line / the workbench request mark),
// return null: copy from older versions cannot be inverted safely without a
// scene sidecar hint, so the caller must keep the original title (default
// name/card placeholder) — better to let the session keep its old name than
// store parsing remnants as a title. Anchor recognition is heuristic (same
// level as splitStaleRoute's title anchoring) but errs conservative — only
// naming is given up; no user content is stripped.

// JSON form of the marker line (current production format); returns null for
// multi-line input or non-JSON-array content. The legacy " · " form is parsed
// compatibly only in the trailing form (a record line appended after the
// body) — a legacy form at the start of a message is shaped like hand-typed
// paperclip body text; see splitAttachmentDisplayTail.
function parseAttachmentJsonTail(tail) {
  if (tail.includes('\n')) return null;
  const trimmed = tail.trim();
  if (!trimmed.startsWith('[')) return null;
  try {
    const names = JSON.parse(trimmed);
    if (Array.isArray(names)) {
      return names.map(name => String(name || '').trim()).filter(Boolean);
    }
  } catch { /* not a JSON record line */ }
  return null;
}

function parseAttachmentMarkerTail(tail) {
  // Same rule as the Rust side attachment_names_from_display_message: the
  // marker line must be single-line; a multi-line "📎 " is body content, not
  // an attachment line (both old and new formats hold this line).
  if (tail.includes('\n')) return null;
  const jsonNames = parseAttachmentJsonTail(tail);
  if (jsonNames) return jsonNames;
  // Legacy transcript format from before JSON records ("📎 a · b"); a " · "
  // inside a file name was not expressible in the old format anyway, matching
  // the Rust-side compatibility branch.
  return tail
    .trim()
    .split(' · ')
    .map(name => name.trim())
    .filter(Boolean);
}

function splitAttachmentDisplayTail(text) {
  // A "📎 " at the start of the message is only honored in JSON form (the
  // current production format for attachment-only messages). A legacy " · "
  // form at the start is shaped exactly like hand-typed paperclip body text —
  // reading "an auto-rename-eligible session sent an attachment-less single
  // line '📎 预算 · 草稿'" as an attachment record would turn "预算" into the
  // title, while chat.rs direct send (non-empty title_text goes through
  // first_send_title_source) records the full text; keep it in the body so
  // the title matches direct-send semantics (review 2026-11-28 P3). The
  // leading JSON form written by production still yields the first attachment
  // name (empty-body fallback); an empty JSON array is impossible from
  // production (producers on both sides append the marker line only when
  // attachments exist) and likewise stays in the body.
  if (text.startsWith('📎 ')) {
    const jsonNames = parseAttachmentJsonTail(text.slice('📎 '.length));
    if (jsonNames && jsonNames.length) return { body: '', names: jsonNames, leadingAttachment: true };
  }
  // When the start is not an attachment-only JSON record, keep looking for a
  // trailing record line: if the body starts with "📎 " (hand-typed paperclip
  // text, or scene composer text starting with a paperclip) and attachments do
  // exist, the byte-exact inverse fails because the payload carries the
  // attachment line, and without reaching this branch the title would stay
  // stuck on the placeholder name (review 2026-11-28 P3). The trailing form
  // reads both old and new record formats — but is used for title stripping
  // only when the scene wrapper unwraps successfully; non-scene messages keep
  // the full body including the paperclip field per Rust
  // first_send_title_source.
  const index = text.lastIndexOf('\n\n📎 ');
  if (index <= 0) return null;
  const names = parseAttachmentMarkerTail(text.slice(index + '\n\n📎 '.length));
  return names ? { body: text.slice(0, index), names, leadingAttachment: false } : null;
}

// Unwrap failed but the payload is still recognizable as a scene wrapper:
// recognized by the current copy's anchors (the route body's first line
// prefixed with the separator and followed by a "- " bullet, same rule as
// splitSuffixRoute's fallback anchor; the workbench uses the prompt's first
// sentence plus the request mark). Old payloads whose copy drifted across
// versions are judged here as "recognizable but not invertible".
function looksLikeUnresolvedSceneWrapper(payload) {
  const separator = SCENE_PAYLOAD_SEPARATOR;
  for (const route of SUFFIX_ROUTES) {
    const anchor = `${separator}${route.context.split('\n')[0]}\n`;
    const index = payload.lastIndexOf(anchor);
    if (index > 0 && payload.startsWith('- ', index + anchor.length)) return true;
  }
  const head = `${DEFAULT_PERSONAL_WORKBENCH_PROMPT.split('。')[0]}。`;
  if (payload.startsWith(head)) {
    const index = payload.indexOf(PERSONAL_WORKBENCH_REQUEST_MARK);
    if (index >= head.length) return true;
  }
  return false;
}

// Scene sends with an empty composer (attachments only) have the UI prompt
// copy injected into the payload (ChatView's t.uiChatScenes.attachmentPrompt;
// all three languages derive from shared/scene-attachment-prompt-copy.js).
// An unwrapped result equal to any language copy verbatim is the fingerprint
// for "the composer carried no hand-typed text".
function isSceneAttachmentPromptText(text) {
  return Object.values(SCENE_ATTACHMENT_PROMPT_COPY).includes(text);
}

// Display restoration: strip the provenance marks from the payload (machine
// contract; see the mark conventions in
// shared/scene-attachment-prompt-copy.js). Without a mark the text returns
// as-is. The bridge-side shared projection (bridge-shared-helpers replay
// rendering) consumes this via the window global.
// Marks are stripped by first occurrence rather than a head startsWith: the
// single producer writes the mark at the head of the body, but the canonical
// mention block (and wrapper prefixes that historical payloads never had
// stripped at the entry point) may be concatenated before the mark, placing
// it mid-string — head startsWith stripping would leak the machine mark into
// bubbles and titles (round-10 review M-10). The producer writes exactly one
// mark per send; any identical-looking string after it can only be similar
// text typed by the user and must be preserved.
export function stripSceneProvenanceMark(text) {
  const raw = String(text || '');
  const promptAt = raw.indexOf(SCENE_ATTACHMENT_PROMPT_MARK);
  const composerAt = raw.indexOf(SCENE_COMPOSER_MARK);
  if (promptAt >= 0 && (composerAt < 0 || promptAt < composerAt)) {
    return raw.slice(0, promptAt) + raw.slice(promptAt + SCENE_ATTACHMENT_PROMPT_MARK.length);
  }
  if (composerAt >= 0) {
    return raw.slice(0, composerAt) + raw.slice(composerAt + SCENE_COMPOSER_MARK.length);
  }
  return raw;
}

/**
 * Queued-edit automatic→typed switch (PR #940 round-6 review P2). An
 * attachment-only queued scene send stores the whole automatic prompt payload
 * with no composer body, so its rebuild envelope retains the payload verbatim
 * as the prefix; concatenating typed text after it keeps the
 * auto-attachment-prompt mark first, and replay (sceneDisplayBody) maps the
 * body to '' — the typed instruction never shows after the queued message
 * sends. Rebuild the payload as the typed send would have produced it: swap
 * the marked automatic prompt body for a composer-marked typed body inside
 * the same wrapper. Returns null when the payload is not a recognizable
 * marked auto-prompt shape (older copy, hand-forged payloads) — the caller
 * keeps its legacy rebuild.
 * @param {string} payload stored queued payload (message or metadata envelope)
 * @param {string} userText the typed replacement body (non-empty)
 * @returns {string | null} the rebuilt typed payload, or null when the payload
 *   is not a recognizable marked auto-prompt shape
 */
export function rebuildAutomaticPromptBody(payload, userText) {
  const raw = payload || '';
  const typed = userText || '';
  const markAt = raw.indexOf(SCENE_ATTACHMENT_PROMPT_MARK);
  if (markAt < 0 || !typed) return null;
  const rest = raw.slice(markAt + SCENE_ATTACHMENT_PROMPT_MARK.length);
  const copy = Object.values(SCENE_ATTACHMENT_PROMPT_COPY).find(value => rest.startsWith(value));
  if (!copy) return null;
  return raw.slice(0, markAt) + SCENE_COMPOSER_MARK + typed + rest.slice(copy.length);
}

/**
 * User bubble body restored from an unwrapped scene fragment (the caller has
 * already stripped the canonical mention block). Shares one body rule with
 * sceneTitleSource: the replay title maps the same unwrapped fragment through
 * this function, so a body rendered as '' here is empty in the title too.
 * @param {string} text fragment unwrapped by splitScenePayload with the
 *   mention block stripped
 * @returns {string} the user's original text ('' for empty-composer scene
 *   attachment sends)
 */
export function sceneDisplayBody(text) {
  const body = (text || '').trim();
  const promptAt = body.indexOf(SCENE_ATTACHMENT_PROMPT_MARK);
  const composerAt = body.indexOf(SCENE_COMPOSER_MARK);
  if (promptAt >= 0 && (composerAt < 0 || promptAt < composerAt)) return '';
  if (composerAt >= 0) return stripSceneProvenanceMark(body).trim();
  if (isSceneAttachmentPromptText(body)) return '';
  return body;
}

/**
 * Parse a persisted user message into the title source for replay naming.
 * @param {string} payload full text of the persisted user message (including
 *   attachment lines)
 * @returns {{ text: string, attachmentNames: string[] } | null}
 *   text = the composer text (or an ordinary message body);
 *   attachmentNames = file names from the attachment line (for the
 *   first-attachment fallback when the body is empty). Returns null when the
 *   payload is recognizable as a scene wrapper but cannot be inverted safely
 *   (older-version copy, no scene hint) — the caller must keep the original
 *   title and must not store parsing remnants as a title.
 */
export function sceneTitleSource(payload) {
  const raw = stripScheduledTaskGuidePrefix(payload || '');
  const stripped = splitAttachmentDisplayTail(raw);
  const body = stripped ? stripped.body : raw;
  const names = stripped ? stripped.names : [];
  const split = splitScenePayload(body, '');
  if (split) {
    // The canonical mention block is concatenated at the outermost head of
    // the payload, outside the scene wrapper (ChatView send path), so unwrap
    // results may carry the block prefix. The block is not user text and
    // never enters the title (same chain as the bridge consumption path and
    // chat.rs first_send_title_source); strip the block before judging the
    // title source. New transcripts tell the empty-composer prompt sentence
    // apart from hand-typed text via provenance marks (hand-typed text that
    // happens to equal the prompt is still kept); old transcripts without
    // marks use the verbatim-equality fingerprint to detect empty (the
    // unified sceneDisplayBody rule; the fingerprint is computed after the
    // mention block is stripped above; hand-typed ordinary messages never go
    // through this recognition).
    const text = splitSessionMentionBlock(split.text.trim()).text.trim();
    return { text: sceneDisplayBody(text), attachmentNames: names };
  }
  if (looksLikeUnresolvedSceneWrapper(body)) return null;
  // The non-scene fallback matches Rust first_send_title_source: non-empty
  // bodies are kept verbatim (including a hand-typed trailing "\n\n📎 ..."
  // paragraph, not truncated into attachment names). Only an attachment-only
  // JSON record at the very start of the message is stripped, so
  // attachment-only messages with an empty body can fall back to the first
  // attachment name.
  if (stripped && stripped.leadingAttachment) {
    return { text: body.trim(), attachmentNames: names };
  }
  return { text: raw.trim(), attachmentNames: [] };
}

/**
 * 把落盘的场景载荷还原成用户原文。
 * @param {string} payload 落盘 user 消息的全文
 * @param {string} [sceneHint] 场景事件 sidecar 记在该消息位置的场景标签
 * @returns {{ scene: string, text: string } | null} 不是可识别的场景载荷时为 null
 */
export function splitScenePayload(payload, sceneHint = '') {
  const unguided = stripScheduledTaskGuidePrefix(payload);
  if (!unguided) return null;

  const exact = [];
  for (const route of SUFFIX_ROUTES) {
    const body = splitSuffixRoute(unguided, route, false);
    if (body !== null) exact.push({ scene: pinvouSceneTag(route.key), text: body });
  }
  const workbench = splitWorkbenchRoute(unguided, false);
  if (workbench !== null) {
    exact.push({ scene: pinvouSceneTag(PERSONAL_WORKBENCH_SCENE_KEY), text: workbench });
  }
  // 用户把别的场景载荷整段粘贴进来时，头尾可能各挂一层包装：sidecar 记账的
  // 场景决定哪一层是最外层。没有记账而两级都命中时，优先工作台读法——把场景
  // 载荷粘进工作台输入框发送是最常见的复合形态，工作台（前缀式）读法逐字节
  // 还原原文；后缀式读法会把工作台提示词当成「原文」漏进气泡。
  const hinted = exact.find(match => match.scene === sceneHint);
  if (hinted) return hinted;
  const workbenchHit = exact.find(match => match.scene === pinvouSceneTag(PERSONAL_WORKBENCH_SCENE_KEY));
  return workbenchHit || exact[0] || splitStaleRoute(unguided, sceneHint);
}

if (typeof window !== 'undefined') {
  const publisher = { splitScenePayload, sceneTitleSource, stripSceneProvenanceMark };
  // Non-enumerable helper surface consumed by the classic bridge (the public
  // three-parser surface for `Object.keys` stays unchanged; property reads
  // still hit it): non-scene messages have no scene wrapper to unwrap, but
  // the bridge still needs to strip the scheduled-task internal guide copy
  // from the head precisely.
  Object.defineProperty(publisher, 'stripScheduledTaskGuidePrefix', {
    value: stripScheduledTaskGuidePrefix,
    enumerable: false,
  });
  Object.defineProperty(publisher, 'sceneDisplayBody', {
    value: sceneDisplayBody,
    enumerable: false,
  });
  // Queued-edit automatic→typed switch (PR #940 round-6 review P2): the
  // classic shared helper (rebuiltQueuedPayload) consumes this through the
  // window global; the mark/copy knowledge stays in this module beside the
  // single producer (markSceneComposerBody).
  Object.defineProperty(publisher, 'rebuildAutomaticPromptBody', {
    value: rebuildAutomaticPromptBody,
    enumerable: false,
  });
  window.__PINVOU_SCENE_PAYLOAD__ = publisher;
}
