import DOMPurify from 'dompurify';
import { marked } from 'marked';
// 危险标签抹平、禁列表与 USE_PROFILES 复用主渲染器的单一来源(SANITIZE_OPTIONS):
// 自拼对象会静默漂成 DOMPurify 默认的 HTML+SVG+MathML 全量白名单,比主渲染器宽。
import { SANITIZE_OPTIONS, neutralizeRawDangerousTags } from '../../shared/markdown-renderer.js';

marked.setOptions({ gfm: true, breaks: true });

export function renderPetMarkdown(text) {
  const html = neutralizeRawDangerousTags(marked.parse(String(text || '')));
  return DOMPurify.sanitize(html, SANITIZE_OPTIONS);
}
