// Single copy owner for the stable backend runtime markers (checkpoint busy
// and writer session-profile rejections). The zh/en/ja copy lives only here:
// shared/bridge-messages.js (a classic script that cannot import ESM) reaches
// this exact table through the window.PinvouRuntimeErrorMessages global
// published below, so a wording change or a new marker never needs a parallel
// table edit. The web lane's own BT_TABLE keeps its UI copy family per
// existing bridge ownership.
export const RUNTIME_ERROR_MESSAGES = {
  zh: {
    CHECKPOINT_BUSY: '检查点正在更新，请稍后再回退',
    pptx_session_profile_unavailable:
      '演示文稿写入器的会话隔离配置不可用，已拒绝运行未隔离的写入器。请检查本地工具运行环境后重试。',
    gongwen_session_profile_unavailable:
      '公文写入器的会话隔离配置不可用，已拒绝运行未隔离的写入器。请检查本地工具运行环境后重试。',
  },
  en: {
    CHECKPOINT_BUSY: 'Checkpoints are being updated. Try again shortly.',
    pptx_session_profile_unavailable:
      'The presentation writer session profile is unavailable, so the unscoped writer was not run. Check the local tool runtime and try again.',
    gongwen_session_profile_unavailable:
      'The official-document writer session profile is unavailable, so the unscoped writer was not run. Check the local tool runtime and try again.',
  },
  ja: {
    CHECKPOINT_BUSY:
      'チェックポイントを更新中です。しばらくしてから再度お試しください。',
    pptx_session_profile_unavailable:
      'プレゼンテーションツールのセッション分離設定が利用できないため、分離されていないライターの実行を拒否しました。ローカル実行環境を確認して再試行してください。',
    gongwen_session_profile_unavailable:
      '公文書ツールのセッション分離設定が利用できないため、分離されていないライターの実行を拒否しました。ローカル実行環境を確認して再試行してください。',
  },
};

const MARKERS = [
  'CHECKPOINT_BUSY',
  'pptx_session_profile_unavailable',
  'gongwen_session_profile_unavailable',
];

export function localizeRuntimeErrorMessage(error, language) {
  const raw =
    error && typeof error === 'object' && 'message' in error
      ? String(error.message)
      : String(error);
  const tag = String(language || 'zh-Hans').toLowerCase();
  const table = tag.startsWith('en')
    ? RUNTIME_ERROR_MESSAGES.en
    : tag.startsWith('ja')
      ? RUNTIME_ERROR_MESSAGES.ja
      : RUNTIME_ERROR_MESSAGES.zh;
  const marker = MARKERS.find((key) => raw.includes(key));
  return marker ? table[marker] : raw;
}

// Classic-script consumers must not import ESM, so publish the table under a
// stable window global when the app bundle executes. bridge-messages.js reads
// it lazily at call time, which also keeps classic-script load order
// irrelevant (this module is deferred and runs after the classic scripts).
if (typeof window !== 'undefined') {
  window.PinvouRuntimeErrorMessages = Object.freeze({
    messages: RUNTIME_ERROR_MESSAGES,
    localize: localizeRuntimeErrorMessage,
  });
}
