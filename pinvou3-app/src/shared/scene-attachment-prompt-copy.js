// 「composer 无正文、仅附件」的场景发送补进模型载荷的本地化提示（ChatView
// 发送路径的 t.uiChatScenes.attachmentPrompt，2026-11-28 评审 P3）。
// 文案参照源：回放侧的题名指纹（features/chat/scene-payload.js）与旧转写
// 兜底直接引用本模块；i18n 三语词典（界面消费方）各自持有独立字面量，与
// 本模块的逐字节等值由 ui_language_coverage 的对照断言强制（round-7 审
// B-13 勘误：旧注释称词典「同引本模块」，实际词典不 import 这里——改文案
// 时须同时改词典三处，漏改任一语言会在该测试变红）。文案随版本漂移时，旧转写里逐字节对不上的旧提示不再被识别，
// 题名回退为解包文本（与该文案引入前的行为一致）。
export const SCENE_ATTACHMENT_PROMPT_COPY = {
  zh: '请根据附件内容继续处理。',
  en: 'Continue based on the attached content.',
  ja: '添付内容に基づいて処理を続けてください。',
};

// 来源标记（2026-11-28 评审 P3 后半）：整句等值指纹只对「无标记的旧转写」
// 兜底，无法区分「composer 空所以补了提示句」与「用户恰好手输了同一句」——
// 前者该取首附件名兜底，后者该以正文为题名。新转写由发送路径在载荷正文头部
// 写入机器标记（markSceneComposerBody 单一生产点），回放凭标记判来源，文案
// 漂移免疫：
// - SCENE_ATTACHMENT_PROMPT_MARK：composer 无正文，正文是界面自动补入的提示句。
// - SCENE_COMPOSER_MARK：composer 有手输正文（标记只保证「以下是用户正文」，
//   不改变正文本身）。标记随载荷进引擎与转写，展示侧由
//   scene-payload.js 的 stripSceneProvenanceMark 剥离，气泡与题名不露痕迹。
// 旧转写（无标记）继续走整句等值指纹；无标记且恰为提示句逐字的手输正文
// 与旧空正文转写字节相同，无从区分，维持指纹语义（按空原文）。
export const SCENE_ATTACHMENT_PROMPT_MARK = '⟦pinvu:auto-attachment-prompt⟧';
export const SCENE_COMPOSER_MARK = '⟦pinvu:composer⟧';

// 场景发送载荷正文的生产入口：composer 原文非空带 composer 标记，为空时补
// 本地化附件提示并带 auto-attachment-prompt 标记。只此一处写标记——旁路
// 组装载荷（手工拼接 meta builders）会退回无标记转写，由指纹兜底。
export function markSceneComposerBody(sceneBody, attachmentPrompt) {
  const body = String(sceneBody == null ? '' : sceneBody).trim();
  return body
    ? SCENE_COMPOSER_MARK + body
    : SCENE_ATTACHMENT_PROMPT_MARK + String(attachmentPrompt == null ? '' : attachmentPrompt);
}
