const COPY = {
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
    ? COPY.en
    : tag.startsWith('ja')
      ? COPY.ja
      : COPY.zh;
  const marker = MARKERS.find((key) => raw.includes(key));
  return marker ? table[marker] : raw;
}
