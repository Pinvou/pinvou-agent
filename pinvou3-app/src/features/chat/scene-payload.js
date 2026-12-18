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

// ── 持久题名源解析（重放自动命名专用，2026-11-27 评审 P2）──────────────
//
// 权威转写里的 user 消息是 chat.rs display_chat_message / 桥 formatAttachmentDisplayText
// 的生产格式：正文后追加「\n\n📎 <JSON 文件名数组>」一行（纯附件消息整条就是
// 「📎 <数组>」；JSON 之前的旧转写是「📎 a · b」）。重放命名直接拿它解包场景
// 载荷时，后缀式的逐字节互逆必然失败——载荷不再以路由尾巴结尾——分隔线与
// 路由指引残段会进侧栏标题。所以题名源解析先剥附件行（并取首附件名作空正文
// 的兜底语义，与 chat.rs auto_title_source 的 fallback 同源），再走两级解包。
//
// 附件行的读取按形态分新旧（2026-11-28 评审 P3）：当前生产格式对纯附件消息
// 只产出「📎 <JSON 数组>」，消息开头的 JSON 形式才认作附件记录；消息开头的
// 旧「 · 」形式与手打回形针正文同形（无附件的单行「📎 预算 · 草稿」），按
// 正文保留，题名与 chat.rs 直发同语义。正文后追加的尾部记录行新旧格式都兼容
// 读取，且无论正文以什么开头都找得到（逐字节互逆不再被附件行挡住）。
//
// 场景载荷解包出的「正文」还可能是界面补入的本地化提示：空 composer 发场景
// 附件时 ChatView 把 t.uiChatScenes.attachmentPrompt 拼进载荷。解包文本整句
// 等值于三语任一副本即按空原文处理，首附件名兜底成题名（与 chat.rs 直发的
// explicit-blank 腿同语义），提示句不进标题（2026-11-28 评审 P3）。
//
// 两级解包都失败但文本仍带着场景包装的锚（各场景路由正文首行 / 工作台请求
// 标记）时返回 null：旧版本文案没有场景 sidecar 提示就无法安全互逆，调用方
// 必须保留原标题（默认名/卡牌占位），宁可让会话继续用旧名，也不把解析残段
// 存成标题。锚的识别是启发式（与 splitStaleRoute 的标题锚定同级），但后果
// 更保守——只放弃命名，不剥任何用户内容。

// 标记行的 JSON 形式（当前生产格式）；跨行或非 JSON 数组返回 null。旧
// 「 · 」形式的兼容拆分只在尾部形式（正文后追加的记录行）里做——消息开头
// 的旧形式与手打回形针正文同形，见 splitAttachmentDisplayTail。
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
  // 与 Rust 侧 attachment_names_from_display_message 同判：标记行必须单行，
  // 跨行的「📎 」是正文内容而不是附件行（新旧两种格式同守此线）。
  if (tail.includes('\n')) return null;
  const jsonNames = parseAttachmentJsonTail(tail);
  if (jsonNames) return jsonNames;
  // JSON 行之前的旧转写格式（「📎 a · b」）；文件名里的「 · 」在旧格式里本就
  // 不可表达，与 Rust 侧兼容分支一致。
  return tail
    .trim()
    .split(' · ')
    .map(name => name.trim())
    .filter(Boolean);
}

function splitAttachmentDisplayTail(text) {
  // 消息开头的「📎 」只认 JSON 形式（当前生产格式的纯附件消息）。旧「 · 」
  // 形式出现在开头时与手打回形针正文同形——「有自动改名资格的会话发送无
  // 附件的单行『📎 预算 · 草稿』」按附件记录读会把「预算」当成标题，而
  // chat.rs 直发（title_text 非空走 first_send_title_source）记的是全文；
  // 按正文保留，题名与直发同语义（2026-11-28 评审 P3）。生产写入的开头
  // JSON 形式继续取首附件名（空正文兜底）；JSON 数组为空时生产格式不可能
  // 产出（两侧生产者都只在有附件时追加标记行），同样按正文保留。
  if (text.startsWith('📎 ')) {
    const jsonNames = parseAttachmentJsonTail(text.slice('📎 '.length));
    if (jsonNames && jsonNames.length) return { body: '', names: jsonNames };
  }
  // 开头不是纯附件 JSON 记录时继续找尾部记录行：正文以「📎 」开头（手打
  // 回形针正文、或场景 composer 原文以回形针开头）且确有附件时，逐字节
  // 互逆会因载荷带附件行而失败，不落到这里题名就永远停在占位名
  // （2026-11-28 评审 P3）。尾部形式新旧两种记录格式都兼容读取。
  const index = text.lastIndexOf('\n\n📎 ');
  if (index <= 0) return null;
  const names = parseAttachmentMarkerTail(text.slice(index + '\n\n📎 '.length));
  return names ? { body: text.slice(0, index), names } : null;
}

// 解包失败但仍认得出是场景包装：按当前文案的锚识别（路由正文首行带
// 分隔线前缀；工作台是提示词首句 + 请求标记）。文案随版本漂移的旧载荷
// 在这里被判定为「认得出但解不开」。
function looksLikeUnresolvedSceneWrapper(payload) {
  const separator = SCENE_PAYLOAD_SEPARATOR;
  for (const route of SUFFIX_ROUTES) {
    const anchor = `${separator}${route.context.split('\n')[0]}\n`;
    if (payload.indexOf(anchor) > 0) return true;
  }
  const head = `${DEFAULT_PERSONAL_WORKBENCH_PROMPT.split('。')[0]}。`;
  if (payload.startsWith(head)) {
    const index = payload.indexOf(PERSONAL_WORKBENCH_REQUEST_MARK);
    if (index >= head.length) return true;
  }
  return false;
}

// 空 composer 的场景发送（仅附件）补进载荷的界面提示文案（ChatView 的
// t.uiChatScenes.attachmentPrompt，三语同源于 shared/scene-attachment-prompt-copy.js）。
// 解包结果整句等值于任一语言副本即视为「composer 原文为空」的指纹。
function isSceneAttachmentPromptText(text) {
  return Object.values(SCENE_ATTACHMENT_PROMPT_COPY).includes(text);
}

// 展示还原：剥掉载荷里的来源标记（机器契约，见
// shared/scene-attachment-prompt-copy.js 的标记约定）。无标记原样返回。
// 桥侧共享投影（bridge-shared-helpers 的重放渲染）经 window 全局消费。
// 标记按首次出现剥离而非头部 startsWith：单一生产点把标记写在正文头部，
// 但桥侧的 scheduled-task 引导文案拼在场景包装之外（guide + wrapper），
// 标记因此可能落在载荷中段——头部剥离会让机器标记漏进重放气泡与题名
// （round-10 审 M-10）。producer 每次发送只写一个标记，其后同形字符串
// 只能是用户手打的相似文本，必须保留。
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
 * 把落盘 user 消息解析成重放命名的题名源。
 * @param {string} payload 落盘 user 消息的全文（含附件行）
 * @returns {{ text: string, attachmentNames: string[] } | null}
 *   text = composer 原文（或普通消息正文）；attachmentNames = 附件行里的文件名
 *   （供空正文时的首附件名兜底）。识别为场景包装但无法安全互逆（旧版本文案、
 *   无场景提示）时为 null——调用方必须保留原标题，不得把残段存成标题。
 */
export function sceneTitleSource(payload) {
  const raw = (payload || '');
  const stripped = splitAttachmentDisplayTail(raw);
  const body = stripped ? stripped.body : raw;
  const names = stripped ? stripped.names : [];
  const split = splitScenePayload(body, '');
  if (split) {
    // 规范提及块拼在场景包装之外的载荷最外层头部（ChatView 发送路径），解包
    // 结果因此可能带块前缀。块不是用户正文、永不进题名（与桥侧消费链和
    // chat.rs first_send_title_source 同链），题名源先剥块再判来源。
    const text = splitSessionMentionBlock(split.text.trim()).text.trim();
    // 新转写：来源标记是权威信号（markSceneComposerBody 单一生产点），
    // 文案漂移免疫——auto-attachment-prompt = composer 无正文（正文
    // 是界面补入的本地化提示）；composer = 用户手输正文（即使逐字等于提示句，
    // 2026-11-28 评审 P3 后半：判空会用首附件名顶掉真实输入）。判定与剥离
    // 按首次出现而非头部 startsWith：scheduled-task 引导文案拼在场景包装
    // 之外，标记可能落在载荷中段（round-10 审 M-10）——题名不得残留机器
    // 标记；引导前缀暂留在题名里（guide 感知的题名裁剪随其消费方落地）。
    const promptAt = text.indexOf(SCENE_ATTACHMENT_PROMPT_MARK);
    const composerAt = text.indexOf(SCENE_COMPOSER_MARK);
    if (promptAt >= 0 && (composerAt < 0 || promptAt < composerAt)) {
      return { text: '', attachmentNames: names };
    }
    if (composerAt >= 0) {
      return { text: stripSceneProvenanceMark(text).trim(), attachmentNames: names };
    }
    // 旧转写（无标记）：空 composer 的场景附件发送凭整句等值指纹识别——载荷
    // 里的「正文」是界面补入的本地化提示而非用户原文，按空原文处理，首附件
    // 名由调用方兜底成题名（与 chat.rs 直发的 explicit-blank 腿同语义，
    // 2026-11-28 评审 P3）。指纹须在剥提及块之后做：引用前缀曾让整句等值
    // 失配，提示句被当成用户原文存成标题（2026-11-28 评审 P3 前半）。无附件
    // 名可兜底时返回空文本让扫描顺延到下一条消息，提示句不得存成标题。
    // 手打的普通消息（非场景载荷）不走此识别，原文恰为一整句提示时按正文
    // 题名。
    if (isSceneAttachmentPromptText(text)) return { text: '', attachmentNames: names };
    return { text, attachmentNames: names };
  }
  if (looksLikeUnresolvedSceneWrapper(body)) return null;
  return { text: body.trim(), attachmentNames: names };
}

/**
 * 把落盘的场景载荷还原成用户原文。
 * @param {string} payload 落盘 user 消息的全文
 * @param {string} [sceneHint] 场景事件 sidecar 记在该消息位置的场景标签
 * @returns {{ scene: string, text: string } | null} 不是可识别的场景载荷时为 null
 */
export function splitScenePayload(payload, sceneHint = '') {
  if (!payload) return null;

  const exact = [];
  for (const route of SUFFIX_ROUTES) {
    const body = splitSuffixRoute(payload, route, false);
    if (body !== null) exact.push({ scene: pinvouSceneTag(route.key), text: body });
  }
  const workbench = splitWorkbenchRoute(payload, false);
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
  return workbenchHit || exact[0] || splitStaleRoute(payload, sceneHint);
}

if (typeof window !== 'undefined') {
  window.__PINVOU_SCENE_PAYLOAD__ = { splitScenePayload, sceneTitleSource, stripSceneProvenanceMark };
}
