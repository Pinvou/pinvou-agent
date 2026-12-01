

// 文件类型图标:图形取自 material-icon-theme(PKief/vscode-material-icon-theme,
// MIT License,经 Iconify API 导出),全彩填充 SVG body 内联于此,零运行时依赖。
// 完整版权与许可声明保留在仓库根目录 THIRD_PARTY_NOTICES.md。
// glyph 为 <svg> 内部内容;viewBox 缺省 0 0 24 24,尺寸不同的图标单独标注。
const _ARTIFACT_FMT = {
      pptx: { label: 'PPTX', glyph: '<path fill="#e64a19" d="M6 2h8l6 6v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2m7 1.5V9h5.5zM8 11v2h1v6H8v1h4v-1h-1v-2h2a3 3 0 0 0 3-3a3 3 0 0 0-3-3zm5 2a1 1 0 0 1 1 1a1 1 0 0 1-1 1h-2v-2z"/>' },
      docx: { label: 'DOCX', glyph: '<path fill="#01579b" d="M6 2h8l6 6v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2m7 1.5V9h5.5zM7 13l1.5 7h2l1.5-3l1.5 3h2l1.5-7h1v-2h-4v2h1l-.9 4.2L13 15h-2l-1.1 2.2L9 13h1v-2H6v2z"/>' },
      xlsx: { label: 'XLSX', glyph: '<path fill="#8bc34a" d="M6 2h8l6 6v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2m7 1.5V9h5.5zm4 7.5h-4v2h1l-2 1.67L10 13h1v-2H7v2h1l3 2.5L8 18H7v2h4v-2h-1l2-1.67L14 18h-1v2h4v-2h-1l-3-2.5l3-2.5h1z"/>' },
      pdf: { label: 'PDF', glyph: '<path fill="#ef5350" d="M13 9h5.5L13 3.5zM6 2h8l6 6v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2m4.93 10.44c.41.9.93 1.64 1.53 2.15l.41.32c-.87.16-2.07.44-3.34.93l-.11.04l.5-1.04c.45-.87.78-1.66 1.01-2.4m6.48 3.81c.18-.18.27-.41.28-.66c.03-.2-.02-.39-.12-.55c-.29-.47-1.04-.69-2.28-.69l-1.29.07l-.87-.58c-.63-.52-1.2-1.43-1.6-2.56l.04-.14c.33-1.33.64-2.94-.02-3.6a.85.85 0 0 0-.61-.24h-.24c-.37 0-.7.39-.79.77c-.37 1.33-.15 2.06.22 3.27v.01c-.25.88-.57 1.9-1.08 2.93l-.96 1.8l-.89.49c-1.2.75-1.77 1.59-1.88 2.12c-.04.19-.02.36.05.54l.03.05l.48.31l.44.11c.81 0 1.73-.95 2.97-3.07l.18-.07c1.03-.33 2.31-.56 4.03-.75c1.03.51 2.24.74 3 .74c.44 0 .74-.11.91-.3m-.41-.71l.09.11c-.01.1-.04.11-.09.13h-.04l-.19.02c-.46 0-1.17-.19-1.9-.51c.09-.1.13-.1.23-.1c1.4 0 1.8.25 1.9.35M7.83 17c-.65 1.19-1.24 1.85-1.69 2c.05-.38.5-1.04 1.21-1.69zm3.02-6.91c-.23-.9-.24-1.63-.07-2.05l.07-.12l.15.05c.17.24.19.56.09 1.1l-.03.16l-.16.82z"/>' },
      image: { label: 'IMG', viewBox: '0 0 16 16', glyph: '<path fill="#26a69a" d="M8.5 6h4l-4-4zM3.875 1H9.5l4 4v8.6c0 .773-.616 1.4-1.375 1.4h-8.25c-.76 0-1.375-.627-1.375-1.4V2.4c0-.777.612-1.4 1.375-1.4M4 13.6h8V8l-2.625 2.8L8 9.4zm1.25-7.7c-.76 0-1.375.627-1.375 1.4s.616 1.4 1.375 1.4c.76 0 1.375-.627 1.375-1.4S6.009 5.9 5.25 5.9"/>' },
      html: { label: 'HTML', viewBox: '0 0 32 32', glyph: '<path fill="#e65100" d="m4 4l2 22l10 2l10-2l2-22Zm19.72 7H11.28l.29 3h11.86l-.802 9.335L15.99 25l-6.635-1.646L8.93 19h3.02l.19 2l3.86.77l3.84-.77l.29-4H8.84L8 8h16Z"/>' },
      markdown: { label: 'MD', viewBox: '0 0 32 32', glyph: '<path fill="#42a5f5" d="m14 10l-4 3.5L6 10H4v12h4v-6l2 2l2-2v6h4V10zm12 6v-6h-4v6h-4l6 8l6-8z"/>' },
      archive: { label: 'ZIP', glyph: '<path fill="#afb42b" d="M14 17h-2v-2h-2v-2h2v2h2m0-6h-2v2h2v2h-2v-2h-2V9h2V7h-2V5h2v2h2m5-4H5c-1.11 0-2 .89-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V5a2 2 0 0 0-2-2"/>' },
      audio: { label: 'AUDIO', viewBox: '0 0 32 32', glyph: '<path fill="#ef5350" d="M16 2a14 14 0 1 0 14 14A14 14 0 0 0 16 2m6 10h-4v8a4 4 0 1 1-4-4a3.96 3.96 0 0 1 2 .555V8h6Z"/>' },
      video: { label: 'VIDEO', viewBox: '0 0 32 32', glyph: '<path fill="#ff9800" d="m24 6l2 6h-4l-2-6h-3l2 6h-4l-2-6h-3l2 6H8L6 6H5a3 3 0 0 0-3 3v14a3 3 0 0 0 3 3h22a3 3 0 0 0 3-3V6Z"/>' },
      code: { label: 'CODE', viewBox: '0 0 16 16', glyph: '<path fill="#ff7043" d="M2 2a1 1 0 0 0-1 1v10c0 .554.446 1 1 1h12c.554 0 1-.446 1-1V3a1 1 0 0 0-1-1zm0 3h12v8H2zm1 2l2 2l-2 2l1 1l3-3l-3-3zm5 3.5V12h5v-1.5z"/>' },
      data: { label: 'DATA', viewBox: '0 -960 960 960', glyph: '<path fill="#f9a825" d="M560-160v-80h120q17 0 28.5-11.5T720-280v-80q0-38 22-69t58-44v-14q-36-13-58-44t-22-69v-80q0-17-11.5-28.5T680-720H560v-80h120q50 0 85 35t35 85v80q0 17 11.5 28.5T840-560h40v160h-40q-17 0-28.5 11.5T800-360v80q0 50-35 85t-85 35zm-280 0q-50 0-85-35t-35-85v-80q0-17-11.5-28.5T120-400H80v-160h40q17 0 28.5-11.5T160-600v-80q0-50 35-85t85-35h120v80H280q-17 0-28.5 11.5T240-680v80q0 38-22 69t-58 44v14q36 13 58 44t22 69v80q0 17 11.5 28.5T280-240h120v80z"/>' },
      other: { label: 'FILE', glyph: '<g fill="none"><path d="M0 0h24v24H0z"/><path fill="#42a5f5" d="M8 16h8v2H8zm0-4h8v2H8zm6-10H6c-1.1 0-2 .9-2 2v16c0 1.1.89 2 1.99 2H18c1.1 0 2-.9 2-2V8zm4 18H6V4h7v5h5z"/></g>' },
    };
    const _artifactKind = (p) => {
      const ext = (String(p || '').split('.').pop() || '').toLowerCase();
      if (['pptx', 'ppt'].includes(ext)) return 'pptx';
      if (['docx', 'doc'].includes(ext)) return 'docx';
      if (['xlsx', 'xls', 'csv'].includes(ext)) return 'xlsx';
      if (ext === 'pdf') return 'pdf';
      if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp'].includes(ext)) return 'image';
      if (ext === 'html' || ext === 'htm') return 'html';
      if (ext === 'md' || ext === 'markdown') return 'markdown';
      if (['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'xz'].includes(ext)) return 'archive';
      if (['mp3', 'wav', 'm4a', 'flac', 'ogg', 'aac'].includes(ext)) return 'audio';
      if (['mp4', 'mov', 'avi', 'mkv', 'webm'].includes(ext)) return 'video';
      if (['js', 'mjs', 'cjs', 'ts', 'jsx', 'tsx', 'py', 'rs', 'go', 'java', 'c', 'h', 'cpp', 'hpp', 'cs', 'sh', 'bat', 'ps1', 'rb', 'php', 'swift', 'kt', 'vue', 'css', 'scss'].includes(ext)) return 'code';
      if (['json', 'xml', 'yml', 'yaml', 'toml', 'sql', 'ini'].includes(ext)) return 'data';
      return 'other';
    };

// 注入到 office→HTML 预览 iframe 末尾:LibreOffice 导出的表格 border=0、字号 x-small,
// 这里补网格线/字号/单元格换行,让 xlsx 读起来像表格。放在文档后 → 同特异性下后定义胜出。
const OFFICE_HTML_STYLE = '<style>'
  + 'body{margin:14px;background:#fff;color:#1f1f1f;font-family:system-ui,-apple-system,"Segoe UI",sans-serif;}'
  + 'table{border-collapse:collapse;width:auto;max-width:100%;}'
  + 'td,th{border:1px solid #d4d7dc;padding:5px 9px;font-size:13px!important;vertical-align:top;max-width:460px;overflow-wrap:anywhere;}'
  + 'tr:first-child td{background:#eef2f8;font-weight:600;}'
  + 'img{max-width:100%;height:auto;}'
  + '</style>';

// Web(远程控制)产物 RPC 失败携带的稳定码 → 共享 i18n `artifactPreview.*`
// 键名。裸 String(error) 会把稳定码直显给用户;命中稳定码的消费方改用
// 本地化指引文案(带「请改为下载」),语义表对齐 platform/web/bridge.js
// 既有 artifact 错误码映射(web_artifact_* / web_session_read_artifact_chunk_failed
// / web_session_artifact_access_failed)。改稳定码或加映射须两处同步。
// 本表前半段(web_* 稳定码)与 platform/web/bridge.js 同步;后半段是桌面/IPC
// 形状,不属于 bridge.js 的稳定码表,勿回移。
const ARTIFACT_ERROR_CODE_KEYS = [
  ['web_artifact_too_large', 'artifactTooLarge'],
  ['web_artifact_preview_too_large', 'artifactPreviewTooLarge'],
  ['web_artifact_edit_too_large', 'artifactEditTooLarge'],
  ['web_artifact_read_failed', 'artifactReadFailed'],
  ['web_session_read_artifact_chunk_failed', 'artifactReadFailed'],
  ['web_session_artifact_access_failed', 'artifactReadFailed'],
  // 桌面/IPC 写命令(artifacts.rs write_artifact_text_impl)的大小拒绝是
  // 无稳定码的纯文本(10MiB 上限,先于远程控制 2MiB 码位存在的更早限制;
  // Tauri 对 Result<(), String> 以原串拒绝)。同一编辑器对同一「大小拒绝」
  // 语义应给出同一「已保存副本」指引(2026-11-27 评审),按文本前缀归类。
  ['markdown artifact is too large to save', 'artifactEditTooLargeSave'],
];

// Web RPC 把拒绝包装成 Error,桌面桥直接给纯文本——统一归一化取 message
// (对齐 platform/web/bridge.js displayTurnError),按前缀识别稳定码。
// 命中返回 i18n 键名,桌面原文与未知码返回 undefined(维持原有渲染)。
// round-14 评审：消费方此前先 `String(error)` 再查询——标准 Error 会带
// "Error: " 前缀,稳定码 startsWith 匹配失配,用户错过「改用下载」指引。
// 展示文本统一经 artifactErrorText 取得(保留错误分类),再查码。
const artifactErrorText = (error) => String(error && error.message ? error.message : error || '');
const artifactErrorCode = (error) => {
  const text = artifactErrorText(error);
  const hit = ARTIFACT_ERROR_CODE_KEYS.find(([code]) => text.startsWith(code));
  return hit ? hit[1] : undefined;
};

export { _ARTIFACT_FMT, _artifactKind, OFFICE_HTML_STYLE, artifactErrorCode, artifactErrorText };
